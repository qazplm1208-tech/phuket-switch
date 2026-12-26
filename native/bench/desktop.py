"""Windows 本地双版基准，除已解包的原版桌面、原生版和 Node 外只用 Python 标准库。

每轮使用全新、内容相同的空白 1.x 工作区，禁用联网检查、更新及教程。
只修改临时副本中的基准入口；不读取实际用户资料、不连接常用端口、不操作已运行的窗口。
"""
import argparse
import ctypes as ct
import json
import os
import shutil
import socket
import sqlite3
import hashlib
import statistics
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes as w
from pathlib import Path

if sys.platform != "win32":
    raise SystemExit("此脚本使用 Windows 进程计数器。")

kernel = ct.WinDLL("kernel32", use_last_error=True)
psapi = ct.WinDLL("psapi", use_last_error=True)
user = ct.WinDLL("user32", use_last_error=True)
size = ct.c_size_t


class ProcessEntry(ct.Structure):
    _fields_ = [
        ("dwSize", w.DWORD), ("cntUsage", w.DWORD), ("pid", w.DWORD), ("heap", size),
        ("module", w.DWORD), ("threads", w.DWORD), ("parent", w.DWORD), ("priority", w.LONG),
        ("flags", w.DWORD), ("exe", w.WCHAR * 260)
    ]


class Memory(ct.Structure):
    _fields_ = [
        ("cb", w.DWORD), ("faults", w.DWORD), ("peak_ws", size), ("working_set", size),
        ("peak_paged", size), ("paged", size), ("peak_nonpaged", size), ("nonpaged", size),
        ("pagefile", size), ("peak_pagefile", size), ("private", size)
    ]


def bind(dll, name, result, *args):
    function = getattr(dll, name)
    function.restype = result
    function.argtypes = args
    return function


snapshot = bind(kernel, "CreateToolhelp32Snapshot", w.HANDLE, w.DWORD, w.DWORD)
first = bind(kernel, "Process32FirstW", w.BOOL, w.HANDLE, ct.POINTER(ProcessEntry))
next_item = bind(kernel, "Process32NextW", w.BOOL, w.HANDLE, ct.POINTER(ProcessEntry))
close = bind(kernel, "CloseHandle", w.BOOL, w.HANDLE)
open_process = bind(kernel, "OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
memory = bind(psapi, "GetProcessMemoryInfo", w.BOOL, w.HANDLE, ct.POINTER(Memory), w.DWORD)
times = bind(kernel, "GetProcessTimes", w.BOOL, w.HANDLE, *([ct.POINTER(ct.c_uint64)] * 4))
visible = bind(user, "IsWindowVisible", w.BOOL, w.HWND)
rect = bind(user, "GetWindowRect", w.BOOL, w.HWND, ct.POINTER(w.RECT))
owner = bind(user, "GetWindowThreadProcessId", w.DWORD, w.HWND, ct.POINTER(w.DWORD))
callback = ct.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
enum = bind(user, "EnumWindows", w.BOOL, callback, w.LPARAM)


def shown(pid):
    found = []

    @callback
    def inspect(hwnd, _):
        current = w.DWORD()
        owner(hwnd, ct.byref(current))
        if current.value == pid and visible(hwnd):
            bounds = w.RECT()
            if rect(hwnd, ct.byref(bounds)) and bounds.right - bounds.left > 600 and bounds.bottom - bounds.top > 450:
                found.append(True)
                return False
        return True

    enum(inspect, 0)
    return bool(found)


def tree(pid):
    snap = snapshot(2, 0)
    if snap == w.HANDLE(-1).value:
        raise ct.WinError(ct.get_last_error())
    item = ProcessEntry()
    item.dwSize = ct.sizeof(item)
    children = {}
    try:
        valid = first(snap, ct.byref(item))
        while valid:
            children.setdefault(item.parent, []).append(item.pid)
            valid = next_item(snap, ct.byref(item))
    finally:
        close(snap)
    ids = [pid]
    for p in ids:
        ids.extend(i for i in children.get(p, ()) if i not in ids)
    return ids


def sample(pid):
    values = {"commit": 0, "working": 0, "cpu": {}, "processes": 0}
    for current in tree(pid):
        handle = open_process(0x410, False, current)
        if not handle:
            continue
        try:
            mem = Memory()
            mem.cb = ct.sizeof(mem)
            tags = [ct.c_uint64() for _ in range(4)]
            if memory(handle, ct.byref(mem), mem.cb) and times(handle, *(ct.byref(x) for x in tags)):
                values["commit"] += mem.private / 1048576
                values["working"] += mem.working_set / 1048576
                values["cpu"][current] = (tags[2].value + tags[3].value) / 10_000_000
                values["processes"] += 1
        finally:
            close(handle)
    if pid not in values["cpu"]:
        raise RuntimeError("未读取到本轮临时程序的内存计数器。")
    return values


def isolated(temp, port, seconds):
    profile = temp / "profile"
    for path in (profile / "home", profile / "data", temp / "roaming", temp / "local", temp / "temp"):
        path.mkdir(parents=True, exist_ok=True)
    # 不继承 API 变量、代理、调试参数和其他应用账户路径。
    allowed = {"path", "windir", "systemroot", "comspec", "programfiles", "programfiles(x86)", "programdata",
               "pathext", "systemdrive", "processor_architecture", "os", "number_of_processors", "username"}
    env = {k: v for k, v in os.environ.items() if k.lower() in allowed}
    env.update({
        "PHUKET_SWITCH_PORT": str(port), "PHUKET_SWITCH_HOME": str(profile / "data"),
        "PHUKET_SWITCH_USER_HOME": str(profile / "home"), "HOME": str(profile / "home"),
        "USERPROFILE": str(profile / "home"), "APPDATA": str(temp / "roaming"),
        "LOCALAPPDATA": str(temp / "local"), "CODEX_HOME": str(profile / "home" / ".codex"),
        "TEMP": str(temp / "temp"), "TMP": str(temp / "temp"), "PK_BENCH_READY": str(temp / "ready"),
        "PK_BENCH_SECONDS": str(seconds), "PHUKET_QA_TRAY": "1",
        "PHUKET_QA_WIDTH": "1140", "PHUKET_QA_HEIGHT": "760", "NO_PROXY": "localhost,127.0.0.1,::1"
    })
    return env


def instrument(source, temporary):
    package = source.parent / "resources" / "app"
    if not (package / "package.json").is_file() or source.name != "Phuket Switch.exe":
        raise RuntimeError("请指定已解包的 1.5.13 Phuket Switch.exe。")
    if json.loads((package / "package.json").read_text("utf-8"))["version"] != "1.5.13":
        raise RuntimeError("此基准的桌面入口仅适用于 1.5.13。")
    if temporary.resolve().is_relative_to(source.parent.resolve()):
        raise RuntimeError("基准目录不能位于旧版发布目录内。")
    target = temporary / "legacy"
    # 普通复制，绝不通过硬链接或对源目录写入埋点。
    shutil.copytree(source.parent, target)
    app = target / "resources" / "app"
    index = app / "dist" / "server" / "index.js"
    main = app / "electron" / "main.mjs"
    for file in [main, index]:
        if not file.resolve().is_relative_to(target.resolve()):
            raise RuntimeError("检测到指向测试目录外的链接。")
    original = index.read_text("utf-8")
    if original.count("void runtime.startupNetworkCheck.runOnStartup();") != 1:
        raise RuntimeError("旧版启动入口与基准版本不一致。")
    index.write_text(original.replace("void runtime.startupNetworkCheck.runOnStartup();", ""), "utf-8")
    m = main.read_text("utf-8")
    if m.count("await win.loadURL(ui.href);") != 1 or m.count("await resolvePhuketProxy()") != 1:
        raise RuntimeError("旧版 UI 入口与基准版本不一致。")
    # 页面两次绘制并完成客户端卡片填充后写文件；不读取任何真实界面内容。
    hook = """
    await win.webContents.executeJavaScript(
        'new Promise(ok => { const step=()=>{ const cards=document.querySelectorAll(".client-tile"); ' +
        'if(cards.length===6 && ![...cards].some(c=>c.textContent.includes("正在读取"))) requestAnimationFrame(()=>ok(true)); ' +
        'else requestAnimationFrame(step); };requestAnimationFrame(step) })'
    );
    benchFs.writeFileSync(process.env.PK_BENCH_READY, "1");
    setTimeout(quit, Number(process.env.PK_BENCH_SECONDS)*1000);
    """
    prefix = """import benchFs from 'node:fs';
    app.setPath('userData', process.env.LOCALAPPDATA);
    app.setPath('sessionData', process.env.LOCALAPPDATA);
    """
    main.write_text(prefix + m.replace("com.phuketcore.switch'", "com.phuketcore.switch.isolatedbench'")
                    .replace("await resolvePhuketProxy()", "undefined")
                    .replace("await win.loadURL(ui.href);", "await win.loadURL(ui.href);" + hook), "utf-8")
    return target / source.name


def prepare_db(legacy, temp):
    env = isolated(temp, 0, 0)
    script = """
        import {pathToFileURL} from 'node:url';
        const {SwitchDb}=await import(pathToFileURL(process.argv[1]));
        const db=new SwitchDb();
        db.setState("settings",{...db.state("settings"),autoSilentUpdate:false,
            autoCheckUpdates:false,seenTutorialVersion:"1.5.13",theme:"light"});
        db.close();
    """
    module = legacy.parent / "resources" / "app" / "dist" / "server" / "db.js"
    subprocess.run(["node", "--input-type=module", "-e", script, str(module)], cwd=temp, env=env, check=True,
                   stdout=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW, timeout=12)
    base = Path(env["PHUKET_SWITCH_HOME"]) / "phuket-switch.db"
    db = sqlite3.connect(base)
    assert db.execute("SELECT count(*) FROM providers").fetchone() == (0,)
    assert not json.loads(db.execute("SELECT value FROM kv_state WHERE key='phuketSession'").fetchone()[0])
    db.close()
    return base


def once(legacy, native, which, workspace, base, seconds):
    with tempfile.TemporaryDirectory(dir=workspace, prefix="run-", ignore_cleanup_errors=True) as location:
        temp = Path(location)
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        env = isolated(temp, port, seconds + 4)
        shutil.copyfile(base, Path(env["PHUKET_SWITCH_HOME"]) / base.name)
        ready = Path(env["PK_BENCH_READY"])
        if which == "v1":
            args = [str(legacy), "--user-data-dir=" + env["LOCALAPPDATA"], "--disable-background-networking",
                    "--disable-component-update", "--disable-sync"]
        else:
            args = [str(native), "--profile", str(temp / "profile"), "--port", str(port), "--offline-start",
                    "--ready-file", str(ready), "--quit-after", str(seconds + 6)]
        start = time.perf_counter()
        proc = subprocess.Popen(args, cwd=temp, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                stdin=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            visible_at = None
            while not ready.exists() or not visible_at:
                if proc.poll() is not None or time.perf_counter()-start > 18:
                    raise RuntimeError(f"{which} 未能在时限内显示并初始化工作台，退出码 {proc.poll()}。")
                if not visible_at and shown(proc.pid):
                    visible_at = (time.perf_counter() - start) * 1000
                time.sleep(0.01)
            ready_at = (time.perf_counter()-start) * 1000
            time.sleep(1.6)
            start_idle = time.perf_counter()
            stats = [sample(proc.pid)]
            for i in range(1, seconds+1):
                time.sleep(max(0, start_idle+i-time.perf_counter()))
                stats.append(sample(proc.pid))
            common = set(stats[0]["cpu"]).intersection(stats[-1]["cpu"])
            used = sum(stats[-1]["cpu"][pid]-stats[0]["cpu"][pid] for pid in common)
            elapsed = time.perf_counter()-start_idle
            def middle(key):
                return round(statistics.median(row[key] for row in stats), 2)
            record = {"window_ms": round(visible_at, 1), "ready_ms": round(ready_at, 1),
                      "processes": middle("processes"), "private_MiB": middle("commit"), "working_MiB": middle("working"),
                      "idle_cpu_seconds": round(used, 4), "idle_one_core_pct": round(used / elapsed * 100, 3)}
            if which == "v1" and record["processes"] < 3:
                raise RuntimeError("未统计到完整的旧版进程树。")
            proc.wait(timeout=10)
            if proc.returncode:
                raise RuntimeError(f"{which} 未正常退出：{proc.returncode}")
            return record
        finally:
            # 只清理这次创建的进程对象。正常情况下均由各自应用自行退出。
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=8)


def main():
    parser = argparse.ArgumentParser(description="两版桌面程序的启动和进程树内存对照")
    parser.add_argument("--legacy", type=Path, required=True, help="已解包的 1.5.13 程序")
    parser.add_argument("--native", type=Path, required=True, help="已构建的原生 release 程序")
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--seconds", type=int, default=8)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not 1 <= args.rounds <= 15 or not 2 <= args.seconds <= 120:
        parser.error("轮数须为 1 至 15，空闲采样秒数须为 2 至 120。")
    if args.output.exists():
        parser.error("请使用新的结果文件名。")
    result = {"v1": [], "rust": []}
    with tempfile.TemporaryDirectory(prefix="phuket-desktop-bench-", ignore_cleanup_errors=True) as workspace:
        root = Path(workspace)
        legacy = instrument(args.legacy.resolve(strict=True), root)
        native = root / "rust" / "phuket-switch.exe"
        native.parent.mkdir()
        shutil.copyfile(args.native.resolve(strict=True), native)
        base = prepare_db(legacy, root / "base")
        for round_id in range(args.rounds):
            for name in (("v1", "rust") if round_id % 2 == 0 else ("rust", "v1")):
                record = once(legacy, native, name, root, base, args.seconds)
                result[name].append(record)
                print(name, round_id+1, record, flush=True)
    def checksum(path):
        with path.open("rb") as file:
            return hashlib.file_digest(file,"sha256").hexdigest()
    report = {"legacy_sha256":checksum(args.legacy),"native_sha256":checksum(args.native),"seconds": args.seconds, "rounds": args.rounds, "samples": result, "median": {
        name: {k: round(statistics.median(x[k] for x in values), 3) for k in values[0]}
        for name, values in result.items()
    }}
    args.output.write_text(json.dumps(report, indent=2, ensure_ascii=False), "utf-8")
    print(json.dumps(report["median"], ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
