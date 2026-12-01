import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { PythonRuntimeInfo } from '../shared/types.js';

// Python helpers must not inherit credentials or app proxy variables from the desktop.
export function pythonChildEnv(windowsKeys: string[], platform = process.platform): NodeJS.ProcessEnv {
  const keys = platform === 'win32' ? ['PATH', ...windowsKeys] : ['PATH', 'HOME', 'USER', 'TMPDIR', 'LANG', 'LC_ALL'];
  const env = Object.fromEntries(keys.filter(k => process.env[k] !== undefined).map(k => [k, process.env[k]]));
  if (platform !== 'win32') {
    const system = ['/usr/sbin', '/sbin', '/usr/bin', '/bin', '/usr/local/bin', ...(platform === 'darwin' ? ['/opt/homebrew/bin'] : [])];
    env.PATH = [...new Set([...system, ...(env.PATH ?? '').split(':').filter(p => p.startsWith('/'))])].join(':');
  }
  return env;
}

const stub = (p: string) => /(?:^|[\\/])WindowsApps(?:[\\/]|$)/i.test(p);
function interpreter(name: string) {
  if (!/^(?:python(?:3(?:\.\d+)?)?|py)(?:\.exe)?$/i.test(path.basename(name)) || stub(name)) return null;
  if (path.isAbsolute(name)) return name;
  if (path.basename(name) !== name) return null;
  const file = process.platform === 'win32' && !name.endsWith('.exe') ? name + '.exe' : name;
  return (process.env.PATH ?? '').split(path.delimiter).filter(p => path.isAbsolute(p) && !stub(p)).map(p => path.join(p, file)).find(p => fs.existsSync(p)) ?? null;
}
function pythonCandidates() {
  if (process.platform !== 'darwin') return ['py', 'python', 'python3'];
  // Finder does not load shell profiles; its python3 may be Apple's older interpreter.
  const versions = ['3.14', '3.13', '3.12', '3.11', '3.10'];
  return ['/opt/homebrew/bin/python3', ...versions.map(v => `/opt/homebrew/bin/python${v}`), '/usr/local/bin/python3',
    ...['Current', ...versions].map(v => `/Library/Frameworks/Python.framework/Versions/${v}/bin/python3`),
    path.join(os.homedir(), '.pyenv', 'shims', 'python3'), path.join(os.homedir(), '.local', 'bin', 'python3'), 'python3', 'python'];
}
const query = 'import json,sys;print(json.dumps([sys.executable,*sys.version_info[:3]]))';
let cached: { override?: string; at: number; info: PythonRuntimeInfo } | undefined;
export function detectPython(): PythonRuntimeInfo {
  const override = process.env.PHUKET_SWITCH_PYTHON;
  if (cached && cached.override === override && Date.now() - cached.at < 30_000) return cached.info;
  let info: PythonRuntimeInfo = { available: false, executable: null, version: null, meetsMinimum: false, error: 'Python 3.10 or later was not found.' };
  for (const candidate of override ? [override] : pythonCandidates()) {
    const exe = interpreter(candidate); if (!exe) continue;
    try {
      const args = /^py(?:\.exe)?$/i.test(path.basename(exe)) ? ['-3'] : [];
      const [executable, major, minor, patch] = JSON.parse(execFileSync(exe, [...args, '-I', '-S', '-B', '-c', query], { encoding: 'utf8', timeout: 2500, maxBuffer: 8192, windowsHide: true, stdio: ['ignore','pipe','pipe'] }));
      if (typeof executable !== 'string' || !path.isAbsolute(executable) || stub(executable) || ![major, minor, patch].every(Number.isInteger)) continue;
      const meetsMinimum = major > 3 || (major === 3 && minor >= 10);
      info = { available: true, executable, version: `${major}.${minor}.${patch}`, meetsMinimum, ...(meetsMinimum ? {} : { error: 'Python 3.10 or later is required.' }) };
      if (meetsMinimum) break;
    } catch { /* Unavailable launcher or unsupported interpreter; do not return stderr. */ }
  }
  cached = { override, at: Date.now(), info }; return info;
}
