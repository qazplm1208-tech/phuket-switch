"""Windows 桌面启动、隐藏和二次启动唤醒测试。只操作本脚本创建的隔离窗口。"""
import argparse
import ctypes
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "bench"))
from desktop import isolated, shown, visible, callback, owner, enum, rect, w, user, bind

post = bind(user, "PostMessageW", w.BOOL, w.HWND, w.UINT, w.WPARAM, w.LPARAM)


def wait_until(predicate, limit, message):
    deadline = time.monotonic()+limit
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.04)
    raise RuntimeError(message)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--native", type=Path, required=True, help="原生程序的完整路径")
    parser.add_argument("--as-is", action="store_true", help="直接运行刚解包的验收目录，不复制主程序")
    args = parser.parse_args()
    source = args.native.resolve(strict=True)
    if source.name != "phuket-switch.exe":
        parser.error("仅用于 phuket-switch.exe 本地开发程序。")
    with tempfile.TemporaryDirectory(prefix="phuket-smoke-", ignore_cleanup_errors=True) as tmp:
        folder = Path(tmp)
        exe = source if args.as_is else folder / source.name
        if not args.as_is:
            shutil.copyfile(source, exe)
        env = isolated(folder, 0, 12)
        ready = Path(env["PK_BENCH_READY"])
        profile = folder / "profile"
        params = [str(exe), "--profile", str(profile), "--offline-start"]
        flags = dict(env=env, cwd=folder, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                     stderr=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW)
        proc = subprocess.Popen(params+["--quit-after", "12", "--ready-file", str(ready)], **flags)
        try:
            wait_until(lambda: ready.is_file() and shown(proc.pid), 18, "未能打开原生窗口。")
            windows = []
            @callback
            def window_by_pid(handle, _):
                pid = w.DWORD()
                owner(handle, ctypes.byref(pid))
                if pid.value == proc.pid and visible(handle):
                    bounds = w.RECT()
                    if rect(handle, ctypes.byref(bounds)) and bounds.right - bounds.left > 600 and bounds.bottom-bounds.top > 400:
                        windows.append(handle)
                return True
            enum(window_by_pid, 0)
            assert len(windows)==1, f'当前测试进程出现 {len(windows)} 个可见主窗口'
            # 只向刚创建且 PID 复核成功的临时窗口发送 WM_CLOSE。
            pid = w.DWORD()
            owner(windows[0], ctypes.byref(pid))
            assert pid.value == proc.pid and proc.poll() is None
            if not post(windows[0], 0x0010, 0, 0):
                raise RuntimeError("无法向隔离窗口发送关闭消息。")
            wait_until(lambda: not shown(proc.pid), 3, "关闭后未收起。")
            assert proc.poll() is None, "托盘收起不应结束进程"
            mark = folder/"second"
            second = subprocess.run(params + ["--quit-after","3","--ready-file",str(mark)], timeout=7, **flags)
            assert second.returncode==0 and not mark.exists(), "二次启动没有转交给原进程"
            wait_until(lambda: shown(proc.pid), 5, "未恢复原生窗口。")
            assert proc.wait(timeout=18)==0
            assert not (profile/"home"/".codex"/"config.toml").exists()
            print(json.dumps({"启动":True,"托盘收起":True,"重复启动唤醒":True,"保持原进程":True,
                              "未写客户端配置":True,"正常退出":True}, ensure_ascii=False))
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=8)


if __name__ == "__main__":
    main()
