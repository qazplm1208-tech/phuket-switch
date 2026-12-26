use crate::{Core, Error, Result};
use serde_json::Value;

const VARIABLES: [&str; 2] = ["GOOGLE_GEMINI_BASE_URL", "GEMINI_API_KEY"];

pub(super) fn note() -> &'static str {
    if cfg!(windows) {
        "请重新打开终端运行 agy；新终端会读取用户环境变量 GEMINI_API_KEY 和 GOOGLE_GEMINI_BASE_URL。"
    } else {
        "agy 不读取 .env。请在启动 agy 的终端配置 GEMINI_API_KEY 和 GOOGLE_GEMINI_BASE_URL，并重新打开终端。"
    }
}

pub(super) fn valid(v: &Value) -> bool {
    v.as_object().is_some_and(|o| o.len() == 2)
        && VARIABLES.iter().all(|name| {
            v.get(*name).is_some_and(|v| {
                v.is_null()
                    || v.as_str()
                        .is_some_and(|s| !s.contains('\0') && s.encode_utf16().count() < 32767)
            })
        })
}

pub(super) fn read(core: &Core) -> Result<Option<Value>> {
    #[cfg(windows)]
    if super::files::native_home(core) {
        return user::read().map(Some);
    }
    let _ = core;
    Ok(None)
}

pub(super) fn write(core: &Core, values: &Value) -> Result<()> {
    if !valid(values) {
        return Err(Error::conflict("Antigravity 环境变量内容无效。"));
    }
    #[cfg(windows)]
    if super::files::native_home(core) {
        user::write(values)?;
    }
    let _ = core;
    Ok(())
}

// 直接调用用户注册表 API，不派生脚本进程，凭据不进入命令行或子进程环境。
#[cfg(windows)]
mod user {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
            System::Registry::{
                HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
                RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW,
                RegSetValueExW,
            },
            UI::WindowsAndMessaging::{
                HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
            },
        },
        core::w,
    };

    fn error() -> Error {
        Error::conflict("无法读取或更新 Windows 用户环境变量，请检查权限。")
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    pub fn read() -> Result<Value> {
        let mut values = serde_json::json!({});
        for name in VARIABLES {
            let mut data = vec![0u16; 32768];
            let mut bytes = (data.len() * 2) as u32;
            // 限定只读取两个字符串值，不展开注册表中的环境变量引用。
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!("Environment"),
                    wide(name).as_ptr(),
                    RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
                    null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            values[name] = match status {
                ERROR_FILE_NOT_FOUND => Value::Null,
                ERROR_SUCCESS
                    if bytes >= 2
                        && bytes.is_multiple_of(2)
                        && bytes as usize <= data.len() * 2 =>
                {
                    Value::String(
                        String::from_utf16(&data[..bytes as usize / 2 - 1]).map_err(|_| error())?,
                    )
                }
                _ => return Err(error()),
            };
        }
        if !valid(&values) {
            return Err(error());
        }
        Ok(values)
    }
    pub fn write(values: &Value) -> Result<()> {
        let mut key = null_mut();
        // 句柄只在本函数内有效；写入失败也必须关闭句柄，由外层事务恢复原始值。
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w!("Environment"),
                0,
                null(),
                0,
                KEY_SET_VALUE,
                null(),
                &mut key,
                null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(error());
        }
        let result = VARIABLES.iter().try_for_each(|&name| {
            let field = wide(name);
            let status = if let Some(s) = values[name].as_str() {
                let data = wide(s);
                unsafe {
                    RegSetValueExW(
                        key,
                        field.as_ptr(),
                        0,
                        REG_SZ,
                        data.as_ptr().cast(),
                        (data.len() * 2) as u32,
                    )
                }
            } else {
                unsafe { RegDeleteValueW(key, field.as_ptr()) }
            };
            if status == ERROR_SUCCESS || (values[name].is_null() && status == ERROR_FILE_NOT_FOUND)
            {
                Ok(())
            } else {
                Err(error())
            }
        });
        unsafe {
            RegCloseKey(key);
        }
        result?;
        // 通知不占用写入锁；静态 UTF-16 字符串在广播结束前始终有效。
        let _ = std::thread::Builder::new()
            .name("用户环境变更通知".into())
            .spawn(|| unsafe {
                SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    0,
                    w!("Environment") as isize,
                    SMTO_ABORTIFHUNG,
                    1000,
                    null_mut(),
                );
            });
        Ok(())
    }
}
