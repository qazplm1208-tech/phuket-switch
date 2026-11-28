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
