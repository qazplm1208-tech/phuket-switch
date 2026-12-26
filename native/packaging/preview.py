"""原生预发布只提升来自同仓库、同提交且已通过验收的附件；不创建或移动标签。"""
import argparse
import hashlib
import http.client
import json
import os
import re
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import artifacts as a

REPOSITORY = "qazplm1208-tech/phuket-switch"
BRANCH = "refactor/rust-native"
WORKFLOW = ".github/workflows/native-preview.yml"
SUMS = "SHA256SUMS.txt"
NOTES = a.NATIVE / "发行说明.md"


def validate_version():
    version = a.version()
    a.require(re.fullmatch(r"2\.\d+\.\d+-preview\.\d+", version), "只允许发布 2.x 原生预览版。")
    a.require(f"Phuket Switch {version} " in NOTES.read_text(encoding="utf-8").splitlines()[0],
              "发行说明与原生版本不一致。")
    return "v" + version


def check(directory):
    tag = validate_version()
    manifest = a.metadata(directory, a.PLATFORMS)
    names = [name for p in a.PLATFORMS for name in a.names(p)]
    names += [names[0] + ".blockmap", a.MANIFEST]
    a.require({p.name for p in directory.iterdir()} == set(names + [SUMS]), "附件存在缺失或未声明项。")
    for name in names + [SUMS]:
        a.regular(directory / name)
    a.require((directory / a.MANIFEST).read_bytes() == manifest, "清单与实际载荷不符。")
    a.verify_windows(directory)
    checksums = {name: a.digest(directory / name).hex() for name in names}
    rows = (directory / SUMS).read_text(encoding="ascii").splitlines()
    a.require(sorted(rows) == sorted(f"{value}  {name}" for name, value in checksums.items()),
              "附件的 SHA-256 清单不正确。")
    checksums[SUMS] = a.digest(directory / SUMS).hex()
    print(f"已核对 {tag} 的清单、差分块和 {len(checksums)} 份附件。", flush=True)
    return {name: ((directory / name).stat().st_size, "sha256:" + sha) for name, sha in checksums.items()}


def gh(*args):
    return subprocess.check_output(["gh", *args], text=True, encoding="utf-8", timeout=300)


def api(path, *args):
    return json.loads(gh("api", f"repos/{REPOSITORY}/{path}", *args))


def resuming():
    return os.environ.get("PREVIEW_RESUME") == "1"


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def context():
    tag = validate_version()
    env = os.environ
    resume = resuming()
    ref = "refs/heads/" + BRANCH if resume else "refs/tags/" + tag
    a.require(env.get("GITHUB_REPOSITORY") == REPOSITORY and env.get("GITHUB_EVENT_NAME") == "push"
              and env.get("GITHUB_REF") == ref, "仓库、事件或发布引用不符。")
    head = git("rev-parse", "HEAD")
    a.require(env.get("GITHUB_SHA") == head, "工作区提交不是触发发布的提交。")
    commit = api("commits/" + tag)["sha"]
    if resume:
        # 仅在发布脚本本身出错时续发。应用、包清单、说明、校验器和版本必须与标签完全一致。
        a.require(git("show", "-s", "--format=%s", head) == "续发原生预览 " + tag, "续发指令与版本不符。")
        a.require(git("rev-parse", "refs/tags/" + tag + "^{}") == commit, "本地及线上标签不一致。")
        git("merge-base", "--is-ancestor", commit, head)
        changed = set(git("diff", "--name-only", "--no-renames", commit, head).splitlines())
        a.require(changed <= {WORKFLOW, "native/packaging/preview.py"}, "续发只允许修改工作流和发布助手。")
    else:
        a.require(head == commit, "发布标签与当前提交不同。")
    return tag, commit


def select_source(runs, commit):
    for run in runs:
        if (run["head_sha"] == commit and run["head_branch"] == BRANCH and run["path"] == WORKFLOW
                and run["event"] == "push" and run["conclusion"] == "success"
                and run["repository"]["full_name"] == REPOSITORY
                and run["head_repository"]["full_name"] == REPOSITORY):
            return int(run["id"])
    raise ValueError("未找到同一提交成功的原生分支构建，不能借用其他版本的附件。")


def source():
    tag, commit = context()
    run = select_source(api(f"actions/runs?event=push&head_sha={commit}&status=success&per_page=100")["workflow_runs"], commit)
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as stream:
        print(f"run={run}", file=stream)
    print(f"{tag} 对应已验收的构建 {run}，提交 {commit}。")


def match_assets(release, expected):
    assets = release["assets"]
    return (len(assets) == len(expected)
            and all(asset["state"] == "uploaded" for asset in assets)
            and {item["name"]: (item["size"], item.get("digest")) for item in assets} == expected)


def resolve_release(tag, commit, title):
    # 通过标签查询待发布草稿。刚创建的草稿可能尚未出现在 REST 列表，切勿重复创建。
    owner, project = REPOSITORY.split("/")
    query = """query($owner:String!,$project:String!,$tag:String!){
      repository(owner:$owner,name:$project){release(tagName:$tag){databaseId isDraft}}
    }"""
    result = json.loads(gh("api", "graphql", "-f", "query=" + query, "-f", "owner=" + owner,
                           "-f", "project=" + project, "-f", "tag=" + tag))
    target = result["data"]["repository"]["release"]
    if target:
        return api("releases/" + str(int(target["databaseId"])))
    # 列表仅用于恢复旧草稿，且必须能唯一识别；续发绝不偷偷创建第二份。
    matches = [r for r in api("releases?per_page=100") if r["tag_name"] == tag
               or (r["draft"] and r["name"] == title)]
    if matches:
        a.require(len(matches) == 1, "存在多个候选草稿，暂停上传。")
        return matches[0]
    a.require(not resuming(), "未找到可续发的草稿，未新建预发布。")
    # 直接使用创建响应的数据库编号，不再依赖刚被读取过的列表。
    return api("releases", "--method", "POST", "-f", "tag_name=" + tag, "-f", "target_commitish=" + commit,
               "-f", "name=" + title, "-F", "body=@" + str(NOTES), "-F", "draft=true",
               "-F", "prerelease=true", "-f", "make_latest=false")


def publish(directory):
    expected = check(directory)
    tag, commit = context()
    title = f"Phuket Switch {tag} · Rust 原生预览版"
    release = resolve_release(tag, commit, title)
    endpoint = "releases/" + str(int(release["id"]))
    a.require(release["tag_name"] == tag, "草稿标签不符，停止操作。")
    if release["draft"]:
        a.require(release["name"] == title and release["body"].replace("\r\n", "\n").strip()
                  == NOTES.read_text(encoding="utf-8").strip(), "草稿不属于本次构建。")
        if not release["prerelease"]:
            release = api(endpoint, "--method", "PATCH", "-F", "draft=true", "-F", "prerelease=true",
                          "-f", "make_latest=false")
        a.require(release["draft"] and release["prerelease"], "草稿未被标为预发布。")
        present = {item["name"]: item for item in release["assets"]}
        a.require(set(present) <= expected.keys(), "草稿存在不属于预览版的附件，未修改。")
        for name, pair in expected.items():
            if name in present:
                a.require((present[name]["size"], present[name].get("digest")) == pair,
                          f"草稿已有不同的 {name}，未覆盖。")
            else:
                gh("release", "upload", tag, str(directory / name), "--repo", REPOSITORY)
        for _ in range(8):
            release = api(endpoint)
            if match_assets(release, expected):
                break
            time.sleep(3)
        a.require(release["tag_name"] == tag and release["draft"] and release["prerelease"] and match_assets(release, expected),
                  "GitHub 附件大小或摘要与验收结果不符，保留草稿。")
        a.require(context() == (tag, commit), "上传期间标签发生了变化。")
        release = api(endpoint, "--method", "PATCH", "-F", "draft=false", "-F", "prerelease=true", "-f", "make_latest=false")
    result = release
    a.require(not result["draft"] and result["tag_name"] == tag and result["prerelease"] and match_assets(result, expected),
              "公开预发布状态或附件校验失败。")
    latest = api("releases/latest")
    a.require(latest["tag_name"] != tag, "预览版不应进入正式升级通道。")
    print(f'已核对预发布 {result["html_url"]}；当前正式版 {latest["tag_name"]}。')


def check_public(directory):
    # 不加载模型或用户配置，不发送发布凭据。仅在托管构建机流式核验公开附件，不落盘。
    expected = check(directory)
    tag = validate_version()
    base = f"https://github.com/{REPOSITORY}/releases/download/{tag}"
    for name, (size, digest) in expected.items():
        for attempt in range(5):
            try:
                with urllib.request.urlopen(f"{base}/{name}", timeout=45) as response:
                    a.require(response.status == 200 and response.geturl().startswith("https://"),
                              "公开下载未返回完整的 HTTPS 响应。")
                    total, checksum = 0, hashlib.sha256()
                    for part in iter(lambda: response.read(1024 * 1024), b""):
                        total += len(part)
                        a.require(total <= size, "公开附件超过声明大小。")
                        checksum.update(part)
                a.require(total == size and digest == "sha256:" + checksum.hexdigest(),
                          "公开附件内容与验收文件不符。")
                print(f"外部回读通过：{name}，{total} 字节。", flush=True)
                break
            except (OSError, ValueError, http.client.HTTPException) as error:
                # 日志不输出下载重定向中的限时签名。
                if attempt == 4:
                    raise ValueError(f"公开回读失败：{name}（{type(error).__name__}）") from None
                time.sleep(2 ** (attempt + 1))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("source", "check", "publish", "public"))
    parser.add_argument("directory", nargs="?", type=Path)
    args = parser.parse_args()
    if args.action == "source":
        source()
    else:
        a.require(args.directory is not None, "请指定构建附件目录。")
        {"publish": publish, "check": check, "public": check_public}[args.action](args.directory)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.SubprocessError, KeyError) as exc:
        if os.environ.get("GITHUB_ACTIONS") == "true":
            msg = str(exc).replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
            print(f"::error title=原生预发布失败::{msg}")
        sys.exit(f"原生预发布检查失败：{exc}")
