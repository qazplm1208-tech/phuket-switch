"""离线验证正式与预览发行线，所有仓库读取、上传及发布动作均使用内存替身。"""
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main, mock
import json
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "packaging"))
import preview as release
from blockmap import BlockmapTests  # 由下方 unittest.main 一并收集，失败即阻断发行校验。


class ReleaseTests(TestCase):
    def test_channels(self):
        with TemporaryDirectory() as root:
            notes = Path(root) / "发行说明.md"
            for version in ("2.0.0", "2.0.1-preview.4", "2.1.10", "1.5.15", "2.0.1-test.1", "2.0.0-preview"):
                with self.subTest(version=version), mock.patch.object(release, "NOTES", notes), \
                        mock.patch.object(release.a, "version", return_value=version):
                    notes.write_text(f"## Phuket Switch {version} · 发行说明", encoding="utf-8")
                    if version in ("2.0.0", "2.0.1-preview.4", "2.1.10"):
                        self.assertEqual(release.validate_version(), "v" + version)
                    else:
                        self.assertRaises(ValueError, release.validate_version)
                    notes.write_text("其他版本", encoding="utf-8")
                    self.assertRaises(ValueError, release.validate_version)

    def test_source_requires_same_repo_commit_workflow_and_successful_push(self):
        repo = {"full_name": release.REPOSITORY}
        run = dict(id=23, head_sha="abc", head_branch=release.BRANCH, path=release.WORKFLOW,
                   event="push", conclusion="success", repository=repo, head_repository=repo)
        for key, other in dict(head_sha="def", head_branch="main", path="other.yml", event="workflow_dispatch",
                               conclusion="cancelled", repository={"full_name": "其他"},
                               head_repository={"full_name": "其他"}).items():
            wrong = dict(run, **{key: other})
            self.assertRaises(ValueError, release.select_source, [wrong], "abc")
            self.assertEqual(release.select_source([wrong, run], "abc"), 23)

    def test_release_matches_tag_head(self):
        env = dict(GITHUB_REPOSITORY=release.REPOSITORY, GITHUB_EVENT_NAME="push",
                   GITHUB_REF="refs/tags/v2.0.0", GITHUB_SHA="abc", NATIVE_RESUME="0")
        with mock.patch.dict(release.os.environ, env), mock.patch.object(release, "git", return_value="abc"), \
                mock.patch.object(release, "validate_version", return_value="v2.0.0"), \
                mock.patch.object(release, "api", return_value={"sha": "abc"}) as api:
            self.assertEqual(release.context(), ("v2.0.0", "abc"))
            api.return_value = {"sha": "def"}
            self.assertRaises(ValueError, release.context)
            api.return_value = {"sha": "abc"}
            for key in env.keys() - {"NATIVE_RESUME"}:
                with mock.patch.dict(release.os.environ, {key: "不符"}):
                    self.assertRaises(ValueError, release.context)

    def test_first_upload_remains_a_draft(self):
        missing = json.dumps({"data": {"repository": {"release": None}}})
        with mock.patch.object(release, "gh", return_value=missing), \
                mock.patch.object(release, "resuming", return_value=False), \
                mock.patch.object(release, "api", side_effect=[[], {"id": 5}]) as api:
            self.assertEqual(release.resolve_release("v2.0.0", "abc", "正式版", False)["id"], 5)
            fields = api.call_args.args
            for field in ("draft=true", "make_latest=false", "prerelease=false", "target_commitish=abc"):
                self.assertIn(field, fields)

    def publish(self, preview=False, current="v1.5.14", broken=False, public=False, mismatch=False):
        tag = "v2.0.0-preview.4" if preview else "v2.0.0"
        channel = "预览版" if preview else "正式版"
        assets = [{"name": "包", "size": 12, "digest": "错误摘要" if broken else "校验值", "state": "uploaded"}]
        draft = dict(id=9, name=f"Phuket Switch {tag} · Rust 原生{channel}", tag_name=tag, draft=not public,
                     prerelease=not preview if mismatch else preview, assets=assets, html_url="本机模拟",
                     body=release.NOTES.read_text(encoding="utf-8"))
        self.patches = []

        def api(path, *fields):
            if path == "releases/latest":
                return {"tag_name": current if draft["draft"] or preview else tag}
            self.assertEqual(path, "releases/9")
            if fields:
                self.patches.append(fields)
                self.assertIn("PATCH", fields)
                self.assertIn("draft=false", fields)
                self.assertIn(f"make_latest={str(not preview).lower()}", fields)
                self.assertIn(f"prerelease={str(preview).lower()}", fields)
                draft["draft"] = False
            return draft.copy()

        with mock.patch.object(release, "check", return_value={"包": (12, "校验值")}), \
                mock.patch.object(release, "context", return_value=(tag, "abc")), \
                mock.patch.object(release, "resolve_release", return_value=draft.copy()), \
                mock.patch.object(release, "api", side_effect=api), \
                mock.patch.object(release, "gh", side_effect=AssertionError("不应覆盖任何附件")):
            release.publish(Path("."))

    def test_release_channels_and_idempotence(self):
        for preview in (True, False):
            self.publish(preview=preview)
            self.assertEqual(len(self.patches), 1)
            self.publish(preview=preview, public=True)
            self.assertFalse(self.patches)

    def test_bad_asset_or_channel_or_downgrade_never_published(self):
        for case in ({"broken": True}, {"mismatch": True}, {"current": "v2.0.0"}, {"current": "v2.0.10"}):
            with self.subTest(**case):
                self.assertRaises(ValueError, self.publish, **case)
                self.assertFalse(self.patches)


if __name__ == "__main__":
    main()
