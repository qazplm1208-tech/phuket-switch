"""Windows 发布产物验收。无界面模式额外测试便携自解压；不运行安装版、不写卸载登记。"""
from pathlib import Path
import argparse
import gzip
import importlib.util
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import zipfile


def import_file(name, file):
    spec = importlib.util.spec_from_file_location(name, file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def require(ok, detail):
    if not ok:
        raise RuntimeError(detail)


def verify(artifacts, package, folder, stage, tool):
    destination=stage / package.stem
    destination.mkdir()
    subprocess.run([tool,"x","-bso0","-bsp0","-bse1","-o"+str(destination),"--",str(package)],
                   check=True, timeout=120, creationflags=subprocess.CREATE_NO_WINDOW)
    files=[p for p in destination.rglob("*") if p.is_file()]
    for name in artifacts.WINDOWS_FILES:
        source=folder/name
        suffix=tuple(Path(name).parts)
        candidates=[p for p in files if p.parts[-len(suffix):]==suffix]
        digest=artifacts.digest(source)
        require(any(artifacts.digest(p)==digest for p in candidates),f"{package.name} 中的 {name} 未与 ZIP 对齐")
    markers=[f for f in files if f.name=="native-install.json"]
    require(len(markers)==int(".Setup." in package.name),"安装标记与包类型不符。")
    if markers:
        require(markers[0].read_bytes()==artifacts.MARKER,"安装版标记内容不一致。")


def verify_fresh_path(artifacts, portable, stage, payload):
    # 安装与便携版共享 CheckRoot。必须让 NSIS 自己创建新路径；仅用 7-Zip 展开无法覆盖首次安装。
    parent=stage/"全新 目录"
    parent.mkdir()
    probe=parent/portable.name
    shutil.copyfile(portable,probe)
    target=parent/("Phuket Switch Native "+artifacts.version())
    require(not target.exists() and len(str(target))<=190,"首次解压验收需要较短的全新临时路径。")
    require(artifacts.digest(probe)==artifacts.digest(portable),"临时自解压程序与原件不一致。")
    # 默认目标位于副本旁边，不传 /D，不使用客户端目录，也不启动解压出的应用。
    result=subprocess.run([str(probe),"/S"],cwd=parent,timeout=120,creationflags=subprocess.CREATE_NO_WINDOW,
                          stdin=subprocess.DEVNULL)
    require(result.returncode==0 and target.is_dir(),"便携程序未能在全新路径创建目录，请检查 NSIS 路径判定。")
    actual={p.relative_to(target).as_posix() for p in target.rglob("*") if p.is_file()}
    require(actual==set(artifacts.WINDOWS_FILES),"首次解压时的程序或组件清单不正确。")
    for name in actual:
        require(artifacts.digest(target/name)==artifacts.digest(payload/name),"首次解压内容不正确："+name)
    print("NSIS 首次创建含空格和中文的新目录，载荷与 ZIP 一致。",flush=True)


def main():
    if os.name!="nt":
        raise SystemExit("请使用 Windows 机器进行包内组件启动校验。")
    parser=argparse.ArgumentParser(description="检查原生安装包、便携版、更新清单和打包资源")
    parser.add_argument("--packages",type=Path,required=True)
    parser.add_argument("--bin-dir",type=Path,required=True)
    parser.add_argument("--sevenzip",type=Path,default=Path("C:/Program Files/7-Zip/7z.exe"))
    parser.add_argument("--headless",action="store_true",help="无交互桌面：隔离检查便携解压和服务启动")
    args=parser.parse_args()
    base=Path(__file__).resolve().parent.parent
    artifacts=import_file("native_artifacts",base/"packaging/artifacts.py")
    root=args.packages.resolve(strict=True)
    names=artifacts.names("win-x64")
    require(not (root/"TEST-ONLY.txt").exists(),"不接受测试占位包。")
    require((root/artifacts.MANIFEST).read_bytes()==artifacts.metadata(root,["win-x64"]),"更新清单与包名、版本、大小或摘要不符。")
    artifacts.verify_windows(root)
    blockdata=json.loads(gzip.decompress((root/(names[0]+".blockmap")).read_bytes()))
    digests={name:artifacts.digest(root/name).hex() for name in [*names,names[0]+".blockmap",artifacts.MANIFEST]}
    with tempfile.TemporaryDirectory(prefix="phuket-package-check-") as temp:
        stage=Path(temp)
        payload=stage/"原生离线包"
        with zipfile.ZipFile(root/names[2]) as z:
            require(all(not stat.S_ISLNK(z.getinfo(n).external_attr>>16) for n in z.namelist()),"不应包含符号链接。")
            z.extractall(payload)
        for name in ["phuket-switch.exe","phuket-dl.exe"]:
            file=payload/name if name=="phuket-switch.exe" else payload/"resources/bin"/name
            require(artifacts.digest(file)==artifacts.digest(args.bin_dir/name),"主程序或下载器与编译产物不一致。")
            raw=file.read_bytes().lower()
            for value in [b"c:\\users\\",b"c:/users/",b"\\\\?\\c:\\users\\",b"c:\\documents and settings\\"]:
                # C 依赖的宽字符诊断也可能带有用户目录。绝不把被拦截的实际路径写入日志。
                if value in raw or value.decode("ascii").encode("utf-16le") in raw:
                    print(f"::error title=发行路径检查失败::{name} 含构建机用户目录，请检查长短路径重映射。",flush=True)
                    raise RuntimeError("程序含构建机绝对路径，请检查路径重映射。")
        for name in names[:2]:
            verify(artifacts,root/name,payload,stage,str(args.sevenzip))
        print("已验收：安装包、便携自解压包、ZIP、更新清单、差分块",len(blockdata["files"][0]["sizes"]),flush=True)
        preview=stage/"clean"
        preview.mkdir()
        env={k:v for k,v in os.environ.items() if k.upper() in {"WINDIR","COMSPEC","SYSTEMROOT","PROGRAMFILES","SYSTEMDRIVE","PATHEXT","OS"}}
        env.update({"TEMP":str(preview),"TMP":str(preview),"HOME":str(preview),"USERPROFILE":str(preview),
                    "PHUKET_SWITCH_USER_HOME":str(preview/"home"),"PHUKET_SWITCH_HOME":str(preview/"data"),
                    "CODEX_HOME":str(preview/"home"/".codex"),"APPDATA":str(preview),"LOCALAPPDATA":str(preview),
                    "PATH":str(Path(env["SystemRoot" if "SystemRoot" in env else "SYSTEMROOT"])/"System32"),
                    "PHUKET_QA_WIDTH":"1140","PHUKET_QA_HEIGHT":"760"})
        def run(exe,*flags):
            proc=subprocess.run([str(exe),*flags],cwd=preview,env=env,stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE,stderr=subprocess.PIPE,creationflags=subprocess.CREATE_NO_WINDOW,timeout=25)
            require(proc.returncode==0,exe.name+" 未能在独立环境正常启动。")
            return proc.stdout
        main_exe=payload/"phuket-switch.exe"
        info=run(main_exe,"--version").decode().strip()
        require(artifacts.version() in info,"版本号不匹配。")
        tools=payload/"resources/bin"
        check=json.loads(run(tools/"phuket-dl.exe","--self-check","--json"))
        require(check.get("ok") is True,"下载器自检未通过。")
        for name in ["ffmpeg","ffprobe"]:
            require(run(tools/(name+".exe"),"-version").startswith((name+" version").encode()),name+" 版本检查未通过。")
        if args.headless:
            verify_fresh_path(artifacts,root/names[1],stage,payload)
            ready=preview/"port.txt"
            run(main_exe,"--headless","--profile",str(preview/"isolated"),"--offline-start",
                "--port","0","--ready-file",str(ready),"--quit-after","1")
            require(ready.is_file() and 0<int(ready.read_text())<=65535,"独立服务未就绪。")
            print("无桌面环境：主程序隔离服务、下载器、FFmpeg 和 FFprobe 均已启动。",flush=True)
        else:
            for page in ["providers","settings:6","assistant","quota"]:
                image=preview/(page.replace(":","-")+".png")
                run(main_exe,"--demo","--capture",str(image),"--page",page)
                require(image.is_file() and image.stat().st_size>24000,"页面未正常绘制："+page)
            print("无 Node、Python 或 Cargo 搜索路径时，原生桌面、下载器及媒体组件均已启动。",flush=True)
            subprocess.run([sys.executable,"-B",str(base/"tests/desktop-smoke.py"),"--as-is","--native",str(main_exe)],check=True,timeout=45)
    print(json.dumps(digests,ensure_ascii=False),flush=True)


if __name__=="__main__":
    main()
