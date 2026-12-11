use super::*;
use std::fs;
/// Windows DPAPI 密码加解密：与 QiwoDeployer 的 `password_dpapi` 键互通
/// （CryptProtectData 标准 blob、无附加熵、UTF-16 明文、base64 落盘、绑定当前用户）。
#[cfg(target_os = "windows")]
mod dpapi {
    use base64::Engine;
    use std::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            descr: *const u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            descr_out: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    fn take_output(ok: i32, out: DataBlob) -> Option<Vec<u8>> {
        let len = out.cb_data as usize;
        let bytes = if ok != 0 && !out.pb_data.is_null() && len > 0 && len <= isize::MAX as usize {
            // A successful DPAPI call owns exactly cb_data readable bytes here.
            Some(unsafe { std::slice::from_raw_parts(out.pb_data, len) }.to_vec())
        } else {
            None
        };
        if !out.pb_data.is_null() {
            unsafe {
                LocalFree(out.pb_data.cast());
            }
        }
        bytes
    }
    #[cfg(test)]
    #[test]
    fn null_dpapi_outputs_are_rejected_even_on_success() {
        for len in [0, 8] {
            assert!(take_output(
                1,
                DataBlob {
                    cb_data: len,
                    pb_data: std::ptr::null_mut()
                }
            )
            .is_none());
        }
    }

    pub fn protect(password: &str) -> Option<String> {
        if password.is_empty() {
            return None;
        }
        let mut bytes: Vec<u8> = password
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        let input = DataBlob {
            cb_data: u32::try_from(bytes.len()).ok()?,
            pb_data: bytes.as_mut_ptr(),
        };
        let descr: Vec<u16> = "Qiwo WebDAV password\0".encode_utf16().collect();
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &input,
                descr.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        let enc = take_output(ok, out)?;
        Some(base64::engine::general_purpose::STANDARD.encode(enc))
    }

    pub fn unprotect(b64: &str) -> Option<String> {
        let mut enc = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .ok()?;
        if enc.is_empty() {
            return None;
        }
        let input = DataBlob {
            cb_data: u32::try_from(enc.len()).ok()?,
            pb_data: enc.as_mut_ptr(),
        };
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        let bytes = take_output(ok, out)?;
        if bytes.len() % 2 != 0 {
            return None;
        }
        let wide: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&wide).ok()
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn platform_load() -> WebDavConfig {
    let mut config = WebDavConfig {
        remote_path: "qiwo-rime-sync".into(),
        ..Default::default()
    };
    // 与 QiwoServer 的自动同步共用 auto_sync / sync_interval_minutes 两键
    let mut auto_sync_on = false;
    let mut interval_minutes: u32 = 60;
    let mut plain_password = String::new();
    let mut dpapi_password: Option<String> = None;
    if let Ok(text) = fs::read_to_string(webdav_ini_path()) {
        let mut webdav = !text.lines().any(|l| l.trim_start().starts_with('['));
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                webdav = line == "[webdav]";
                continue;
            }
            if !webdav || line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                let value = value.trim().to_string();
                match key.trim() {
                    "server_url" => config.server_url = value,
                    "remote_path" if !value.is_empty() => config.remote_path = value,
                    "username" => config.username = value,
                    "password" => plain_password = value,
                    "password_dpapi" => dpapi_password = Some(value),
                    "device_id" => config.device_id = value,
                    "auto_sync" => auto_sync_on = value.parse::<i64>().unwrap_or(0) != 0,
                    "sync_interval_minutes" => interval_minutes = value.parse().unwrap_or(60),
                    _ => {}
                }
            }
        }
    }
    // QiwoDeployer 新版以 DPAPI 密文存密码，优先解它；解不开退回明文键
    config.password = plain_password;
    #[cfg(target_os = "windows")]
    if let Some(enc) = dpapi_password {
        if let Some(plain) = dpapi::unprotect(&enc) {
            config.password = plain;
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = dpapi_password;
    config.auto_sync_minutes = if auto_sync_on { interval_minutes } else { 0 };
    if config.device_id.trim().is_empty() {
        config.device_id = default_device_id();
    }
    config
}

#[cfg(target_os = "windows")]
pub(crate) fn platform_save(config: &WebDavConfig) -> Result<(), String> {
    let path = webdav_ini_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    // 只更新自己认识的键，保留其他工具写入的键与注释——此前整文件重写会把
    // QiwoDeployer 存的 password_dpapi 抹掉，导致「每次都要重输密码」
    let original = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    let mut all: Vec<String> = original.lines().map(String::from).collect();
    let start = match all.iter().position(|l| l.trim() == "[webdav]") {
        Some(i) => i + 1,
        None if !all.iter().any(|line| line.trim_start().starts_with('[')) => {
            all.insert(0, "[webdav]".into());
            1
        }
        None => {
            all.push("[webdav]".into());
            all.len()
        }
    };
    let end = all[start..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(all.len(), |i| start + i);
    let mut lines: Vec<_> = all.drain(start..end).collect();
    fn remove_key(lines: &mut Vec<String>, key: &str) {
        lines.retain(|l| !l.split_once('=').is_some_and(|(k, _)| k.trim() == key));
    }
    fn set_key(lines: &mut Vec<String>, key: &str, value: &str) {
        remove_key(lines, key);
        lines.push(format!("{key}={value}"));
    }
    set_key(&mut lines, "server_url", &config.server_url);
    set_key(&mut lines, "remote_path", &config.remote_path);
    set_key(&mut lines, "username", &config.username);
    set_key(&mut lines, "device_id", &config.device_id);
    set_key(
        &mut lines,
        "auto_sync",
        if config.auto_sync_minutes > 0 {
            "1"
        } else {
            "0"
        },
    );
    let interval = if config.auto_sync_minutes > 0 {
        config.auto_sync_minutes
    } else {
        60
    };
    set_key(&mut lines, "sync_interval_minutes", &interval.to_string());
    if !config.password.is_empty() {
        let enc = dpapi::protect(&config.password).ok_or("密码加密失败")?;
        set_key(&mut lines, "password_dpapi", &enc);
        remove_key(&mut lines, "password");
    }
    all.splice(start..start, lines);
    let mut text = all.join("\n");
    text.push('\n');
    atomic_config(&path, text.as_bytes())
}

#[test]
fn dpapi_empty_invalid_and_unicode() {
    assert!(dpapi::protect("").is_none());
    assert!(dpapi::unprotect("   ").is_none());
    assert!(dpapi::unprotect("invalid").is_none());
    assert_eq!(
        dpapi::unprotect(&dpapi::protect("密码🔑").unwrap()).as_deref(),
        Some("密码🔑")
    );
}
