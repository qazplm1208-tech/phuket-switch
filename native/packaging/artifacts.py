#!/usr/bin/env python3
"""离线生成、复核及合并原生版发布清单；只依赖 Python 3.9 及以上版本的标准库。"""
import argparse
import base64
import gzip
import hashlib
import json
import os
import re
import shutil
import stat
import struct
import sys
import tempfile
import zipfile
import zlib
from pathlib import Path

NATIVE = Path(__file__).resolve().parent.parent
REPO = NATIVE.parent
MANIFEST = "native-latest.yml"
MAX_SIZE = 1_073_741_824
PLATFORMS = ("win-x64", "mac-arm64", "mac-x64")
PAYLOAD = ("phuket-switch.exe", "resources/bin/phuket-dl.exe",
           "resources/bin/ffmpeg.exe", "resources/bin/ffprobe.exe")
RUNTIME = ("vcruntime140.dll", "vcruntime140_1.dll")
WINDOWS_FILES = PAYLOAD + RUNTIME + tuple("resources/bin/"+name for name in RUNTIME)
MARKER = b'{"schema":1,"mode":"nsis","scope":"user","product":"Phuket Switch Native"}'
PLACEHOLDER = b"PHUKET-SWITCH-NATIVE-PACKAGE-SPEC-ONLY\r\n"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def version():
    # 只接受包本身的版本，绝不读取依赖或手动拼出正式版版本号。
    raw = (NATIVE / "Cargo.toml").read_text(encoding="utf-8-sig")
    package = re.search(r"(?ms)^\[package\]\s*(.*?)(?=^\[|\Z)", raw)
    require(package, "Cargo.toml 缺少 [package]。")
    rows = re.findall(r'(?m)^version\s*=\s*"([^"]+)"\s*(?:#.*)?$', package[1])
    require(len(rows) == 1, "Cargo.toml 必须明确指定单一软件版本。")
    value = rows[0]
    match = re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?", value)
    require(match and len(value) <= 64, "版本必须为不含构建元数据的合法语义版本。")
    require(2 <= int(match[1]) <= 65535 and max(int(match[2]), int(match[3])) <= 65535,
            "只支持 2.x 及其后续原生版本，版本各分量不得超过 65535。")
    if match[4]:
        require(not any(part.isdigit() and len(part) > 1 and part[0] == '0'
                        for part in match[4].split('.')), "预发布版本数字段不得有前导零。")
    return value


def reject_link(path):
    info = path.lstat()
    require(not stat.S_ISLNK(info.st_mode) and not (getattr(info, "st_file_attributes", 0) & 0x400),
            f"不接受符号链接、目录联接或重解析点：{path}")


def regular(path, minimum=1):
    require(path.is_file(), f"缺少文件：{path}")
    reject_link(path)
    size = path.stat().st_size
    require(minimum <= size <= MAX_SIZE, f"文件大小不符合打包或更新器限制：{path}")
    return size


def digest(path, algorithm="sha256"):
    h = hashlib.new(algorithm)
    with path.open("rb") as f:
        for part in iter(lambda: f.read(1024*1024), b""):
            h.update(part)
    return h.digest()


def sha512(path):
    return base64.b64encode(digest(path, "sha512")).decode("ascii")


def names(platform):
    prefix = "Phuket.Switch.Native."
    v = version()
    if platform == "win-x64":
        return [prefix+"Setup."+v+".exe", prefix+v+".exe", prefix+v+".zip"]
    return [prefix+v+"-"+platform.split("-")[1]+".dmg"]


def pe(path, machine=0x8664, dll=False):
    regular(path, 4096)
    with path.open("rb") as f:
        require(f.read(2) == b"MZ", f"不是 Windows 可执行文件：{path}")
        f.seek(60)
        pos = struct.unpack("<I", f.read(4))[0]
        f.seek(pos)
        header = f.read(26)
        require(len(header)==26 and header[:4]==b"PE\0\0", f"可执行文件头已损坏：{path}")
        require(struct.unpack_from("<H", header, 4)[0]==machine,
                f"Windows 二进制架构不符：{path}")
        flags, magic = struct.unpack_from("<HH", header, 22)
        require(flags & 2 and bool(flags & 0x2000) == dll and magic == (0x20b if machine==0x8664 else 0x10b),
                f"Windows 应用程序或动态库类型与目标不符：{path}")


def spec_only(path):
    base = (REPO / ".desktop/native/package-spec").resolve()
    require(base in path.resolve().parents, "占位测试只允许输出到 .desktop/native/package-spec 的独立子目录。")


def windows_stage(args):
    stage = args.directory.resolve(strict=True)
    if args.test_only:
        spec_only(stage)
    dst = stage / "payload"
    (dst / "resources/bin").mkdir(parents=True, exist_ok=False)
    sources = [args.bin_dir/"phuket-switch.exe", args.bin_dir/"phuket-dl.exe",
               args.vendor/"ffmpeg.exe", args.vendor/"ffprobe.exe"]
    hashes = []
    for i, (name, source) in enumerate(zip(PAYLOAD, sources)):
        file = dst / name
        if args.test_only and i==1:
            require(not source.exists(), "已有下载器时不得启用占位测试。")
            file.write_bytes(PLACEHOLDER)
        else:
            pe(source)
            if i>=2:
                regular(source, 1024*1024)
            shutil.copyfile(source,file)
            require(digest(source)==digest(file),f"暂存文件校验不一致：{name}")
        hashes.append(digest(file).hex())
    require(len(set(hashes))==4, "主程序、下载器、FFmpeg 和 FFprobe 必须为四个不同的文件。")
    for name in RUNTIME:
        source=args.runtime/name
        pe(source,dll=True)
        expected=digest(source)
        for directory in (dst, dst/"resources/bin"):
            shutil.copyfile(source,directory/name)
            require(digest(directory/name)==expected,"本地运行库复制校验失败。")
        hashes.append(expected.hex())
    icon = NATIVE / "assets/icon.ico"
    regular(icon)
    shutil.copyfile(icon, stage/"icon.ico")
    (stage/"native-install.json").write_bytes(MARKER)
    definitions = [f'!define VERSION "{version()}"',
                   f'!define NUMERIC_VERSION "{version().split("-")[0]}.0"']
    for key, value in zip(("APP","DL","FFMPEG","FFPROBE","CRT","CRT1","MARKER"), hashes+[digest(stage/"native-install.json").hex()]):
        definitions.append(f'!define HASH_{key} "{value}"')
    if args.test_only:
        definitions.append("!define SPEC_ONLY")
    (stage/"package.nsh").write_text("\n".join(definitions)+"\n",encoding="ascii")
    with zipfile.ZipFile(stage/names("win-x64")[2],"x",compression=zipfile.ZIP_DEFLATED,compresslevel=6) as z:
        for name in WINDOWS_FILES:
            z.write(dst/name,name)


# 差分协议标识不变：每块仍以（SHA-256，长度）匹配，短块可出现在载荷交界处。
BLOCK = 64 * 1024
ANCHORS = Path(__file__).resolve().with_name("blockmap-anchors.json")
MARKER_BYTES = 32
NSIS_HEADER = struct.Struct("<I16sII")
NSIS_MAGIC = b"\xef\xbe\xad\xdeNullsoftInst"


def nsis_payloads(stream, size):
    """只认当前带 CRC 的非固实 NSIS 长度链。无法完整识别就沿用全文件等长切分。"""
    # 小窗口前探最多 1 MiB，重叠一个头长，兼容跨窗口的标记。
    for offset in range(0, min(size, 1024 * 1024), BLOCK):
        stream.seek(offset)
        stub = stream.read(BLOCK + NSIS_HEADER.size)
        if offset == 0 and not stub.startswith(b"MZ"):
            return []
        index = stub.find(NSIS_MAGIC, 4) - 4
        if 0 <= index < BLOCK and index + NSIS_HEADER.size <= len(stub):
            header = offset + index
            flags, _, unpacked, span = NSIS_HEADER.unpack_from(stub, index)
            break
    else:
        return []
    # 只处理 windows.nsi 的 CRCCheck force 布局，拒绝同时声明无 CRC 的头。
    if not flags & 8 or flags & 4 or not unpacked or header + span > size:
        return []
    pos, end = header + NSIS_HEADER.size, header + span - 4  # 末尾为 CRC
    starts = []
    for _ in range(1024):
        if pos == end:
            return starts
        if pos + 4 > end:
            break
        stream.seek(pos)
        length = struct.unpack("<I", stream.read(4))[0] & 0x7fffffff  # 高位表示压缩
        pos += 4
        if not length or length > end - pos:
            break
        if length >= 2 * BLOCK:  # 至少容得下一个完整的旧块，不必解压载荷
            starts.append(pos)
        pos += length
    return []


def read_anchors():
    require(regular(ANCHORS) <= 64 * 1024, "差分定位指纹文件过大。")
    try:
        anchors = json.loads(ANCHORS.read_bytes())
    except (ValueError, RecursionError):
        raise ValueError("差分定位指纹不是有效 JSON。") from None
    require(isinstance(anchors, dict) and 0 < len(anchors) <= 256 and all(
        re.fullmatch("[0-9a-f]{64}", key) and isinstance(item, dict)
        and set(item) == {"crc32", "sha256"}
        and isinstance(item["crc32"], str) and re.fullmatch("[0-9a-f]{8}", item["crc32"])
        and isinstance(item["sha256"], str) and re.fullmatch("[0-9a-f]{64}", item["sha256"])
        for key, item in anchors.items()), "差分定位指纹格式错误。")
    return anchors


def aligned_start(stream, start, anchors, previous):
    # 先按载荷内容筛选；CRC32 只加速查找，必须再匹配完整旧块 SHA-256。
    stream.seek(start)
    head = stream.read(BLOCK)
    anchor = anchors.get(hashlib.sha256(head).hexdigest())
    if anchor:
        marker = int(anchor["crc32"], 16)
        data = head + stream.read(BLOCK)
        # 连续未变载荷通常整体平移。先试上个网格的下一块，首次则试原等长网格。
        candidate = (previous - start) % BLOCK
        if hashlib.sha256(data[candidate:candidate+BLOCK]).hexdigest() == anchor["sha256"]:
            return start + candidate
        for i in range(BLOCK):
            if zlib.crc32(data[i:i+MARKER_BYTES]) == marker:
                if hashlib.sha256(data[i:i+BLOCK]).hexdigest() == anchor["sha256"]:
                    return start + i
                break  # 标记碰撞或载荷已变，避免在重复数据上反复计算整块摘要
    return start


def encode_blocks(stream, size, cuts):
    sizes, checksums = [], []
    stream.seek(0)
    pos = 0
    for end in [*cuts, size]:
        while pos < end:
            count = min(BLOCK, end - pos)
            data = stream.read(count)
            require(len(data) == count, "生成差分块表时安装包被截断。")
            sizes.append(count)
            checksums.append(base64.b64encode(hashlib.sha256(data).digest()).decode("ascii"))
            pos += count
    require(pos == size and not stream.read(1), "生成差分块表时安装包大小已改变。")
    table = {"version":"native-sha256-64k-v1","files":[{"name":"file","offset":0,
             "sizes":sizes,"checksums":checksums}]}
    return json.dumps(table,separators=(",",":")).encode("ascii")


def blockmap(setup, *, anchors=None):
    size = regular(setup)
    if anchors is None:
        anchors = read_anchors()
    with setup.open("rb") as stream:
        cuts = []
        for start in nsis_payloads(stream, size):
            cuts.append(aligned_start(stream, start, anchors, cuts[-1] if cuts else 0))
        return encode_blocks(stream, size, cuts)


def legacy_anchors(setup, table):
    """离线提取固定网格向分段网格过渡的内容指纹，不保存旧包、路径、版本号或偏移。"""
    size = regular(setup)
    require(regular(table) <= 4 * 1024 * 1024, "原始差分块表过大。")
    anchors = {}
    with setup.open("rb") as stream, gzip.open(table, "rb") as source:
        require(source.read(8 * 1024 * 1024 + 1) == encode_blocks(stream, size, []),
                "旧包与原始等长差分块表不一致。")
        for start in nsis_payloads(stream, size):
            stream.seek(start)
            head = hashlib.sha256(stream.read(BLOCK)).hexdigest()
            stream.seek(start + (-start % BLOCK))
            data = stream.read(BLOCK)
            anchors.setdefault(head, {"crc32": f"{zlib.crc32(data[:MARKER_BYTES]):08x}",
                                      "sha256": hashlib.sha256(data).hexdigest()})
    require(0 < len(anchors) <= 256, "未找到适合提取定位指纹的原生安装包载荷。")
    return anchors


def metadata(directory,platforms,test=False):
    v = version()
    data = [f'version: "{v}"',f'prerelease: {"true" if "-" in v else "false"}',
            f'draft: {"true" if test else "false"}']
    for platform in platforms:
        for name in names(platform):
            file=directory/name
            size=regular(file)
            checksum=sha512(file)
            if name==names("win-x64")[0]:
                data.extend([f'path: "{name}"',f'sha512: "{checksum}"'])
            if 'files:' not in data:
                data.append('files:')
            data.extend([f'  - url: "{name}"',f'    size: {size}',f'    sha512: "{checksum}"'])
    return ("\n".join(data)+"\n").encode("ascii")


def verify_windows(root,test=False,stage=None):
    setup,portable,archive=[root/name for name in names("win-x64")]
    pe(setup,0x14c)
    pe(portable,0x14c)
    require(digest(setup)!=digest(portable),"安装版和自解压便携版内容不应相同。")
    with zipfile.ZipFile(archive) as z:
        require(sorted(z.namelist())==sorted(WINDOWS_FILES),"便携 ZIP 文件清单不正确。")
        for name in WINDOWS_FILES:
            info=z.getinfo(name)
            require(0<info.file_size<=MAX_SIZE and not stat.S_ISLNK(info.external_attr>>16),
                    f"无效的便携 ZIP 条目：{name}")
            h=hashlib.sha256()
            with z.open(name) as f:
                for chunk in iter(lambda:f.read(1024*1024),b""):
                    h.update(chunk)
            if stage:
                require(h.digest()==digest(stage/"payload"/name),f"便携 ZIP 内容不一致：{name}")
            if name.endswith("phuket-dl.exe"):
                require((h.digest()==hashlib.sha256(PLACEHOLDER).digest())==test,
                        "下载器测试标记与打包模式不符。")
    table=root/(setup.name+".blockmap")
    if stage:
        with table.open("xb") as out, gzip.GzipFile(filename="",mode="wb",fileobj=out,mtime=0) as compressed:
            compressed.write(blockmap(setup))
    require(regular(table)<=4*1024*1024, "差分块表过大。")
    with gzip.open(table,"rb") as f:
        require(f.read(8*1024*1024+1)==blockmap(setup),"安装包和差分块表不一致。")


def publish_local(stage,output,platforms,test=False):
    # 只交付白名单文件；同名文件存在时拒绝覆盖。最后落盘更新清单。
    files=[n for p in platforms for n in names(p)]
    if "win-x64" in platforms:
        files.append(names("win-x64")[0]+".blockmap")
    for p in platforms:
        if p.startswith("mac-"):
            # 单架构交付时同时保留已签名的 .app。合并目录只收录发布附件。
            if len(platforms)==1:
                files.append(p.split("-")[1])
    if test:
        spec_only(output)
        files.append("TEST-ONLY.txt")
        (stage/files[-1]).write_text("仅供静态解包验收，下载器是不可执行的占位文本。禁止安装或发布。\n",encoding="utf-8")
    files.append(MANIFEST)
    (stage/MANIFEST).write_bytes(metadata(stage,platforms,test))
    for name in files:
        target=output/name
        require(not target.exists() and not target.is_symlink(),f"输出已存在，请改用新的输出目录：{target}")
    for name in files:
        source=stage/name
        target=output/name
        if source.is_dir():
            require((source/"Phuket Switch Native.app").is_dir(),"缺少已签名的 .app。")
            source.rename(target)
        else:
            # 使用排他创建，避免覆盖并发打包产生的同名文件。
            with source.open("rb") as inp,target.open("xb") as out:
                shutil.copyfileobj(inp,out,1024*1024)
            require(digest(source)==digest(target),f"输出校验失败：{name}")
    print(f"已生成原生版 {version()}，共 {len(files)} 个交付项：{output}")


def merge(args):
    output=args.output.resolve()
    output.mkdir(parents=True,exist_ok=True)
    require(not any(output.iterdir()),"合并清单必须使用空目录。")
    with tempfile.TemporaryDirectory(prefix=".native-merge-",dir=output) as tmp:
        stage=Path(tmp)
        for platform,src in zip(PLATFORMS,(args.windows,args.arm64,args.x64)):
            src=src.resolve(strict=True)
            require(not (src/"TEST-ONLY.txt").exists(),"禁止合并使用占位下载器的验收产物。")
            manifest=src/MANIFEST
            require(regular(manifest)<=1024*1024,"单平台清单过大。")
            require(manifest.read_bytes()==metadata(src,[platform]),f"{platform} 清单、版本或 SHA-512 不一致。")
            files=names(platform)
            if platform=="win-x64":
                verify_windows(src)
                files.append(files[0]+".blockmap")
            for name in files:
                shutil.copyfile(src/name,stage/name)
                require(digest(src/name)==digest(stage/name),f"合并时附件发生变化：{name}")
        publish_local(stage,output,PLATFORMS)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    subs=parser.add_subparsers(dest="action",required=True)
    subs.add_parser("version")
    extract=subs.add_parser("legacy-anchors",help="从已核验的旧等长块表和安装包提取过渡指纹")
    extract.add_argument("--setup",type=Path,required=True)
    extract.add_argument("--table",type=Path,required=True)
    prep=subs.add_parser("stage-windows")
    prep.add_argument("--directory",type=Path,required=True)
    prep.add_argument("--bin-dir",type=Path,required=True)
    prep.add_argument("--vendor",type=Path,required=True)
    prep.add_argument("--runtime",type=Path,required=True)
    prep.add_argument("--test-only",action="store_true")
    emit=subs.add_parser("finish")
    emit.add_argument("--platform",choices=PLATFORMS,required=True)
    emit.add_argument("--directory",type=Path,required=True)
    emit.add_argument("--output",type=Path,required=True)
    emit.add_argument("--test-only",action="store_true")
    collect=subs.add_parser("merge")
    for key in ("windows","arm64","x64","output"):
        collect.add_argument("--"+key,type=Path,required=True)
    args=parser.parse_args()
    if args.action=="version":
        print(version())
    elif args.action=="legacy-anchors":
        print(json.dumps(legacy_anchors(args.setup,args.table),indent=2,sort_keys=True))
    elif args.action=="stage-windows":
        windows_stage(args)
    elif args.action=="merge":
        merge(args)
    else:
        root=args.directory.resolve(strict=True)
        output=args.output.resolve(strict=True)
        require(root.parent==output,"临时目录必须是本次输出目录的直接子目录。")
        if args.platform=="win-x64":
            verify_windows(root,args.test_only,root)
        publish_local(root,output,[args.platform],args.test_only)


if __name__=="__main__":
    try:
        main()
    except (OSError,EOFError,ValueError,struct.error,zlib.error,zipfile.BadZipFile) as exc:
        print(f"打包失败：{exc}",file=sys.stderr)
        sys.exit(1)
