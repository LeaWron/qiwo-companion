mod direct;
mod model;
// Librime-lua transport. Loaded only by the opt-in desktop patch.
// Resolve the two stable Lua C ABI functions in the host, never link a second VM.
use std::{
    ffi::{c_char, c_void},
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

#[cfg(unix)]
unsafe fn symbol(name: &[u8]) -> *mut c_void {
    #[cfg_attr(target_os = "linux", link(name = "dl"))]
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    let scope = if cfg!(target_os = "macos") {
        -2isize as *mut c_void
    } else {
        std::ptr::null_mut()
    };
    let symbol = dlsym(scope, name.as_ptr().cast());
    #[cfg(target_os = "linux")]
    if symbol.is_null() {
        // Some Fcitx/IBus hosts load librime plugins with RTLD_LOCAL.
        // RTLD_NOLOAD only examines modules already present in this process.
        unsafe extern "C" {
            fn dlopen(path: *const c_char, flags: i32) -> *mut c_void;
            fn dlclose(handle: *mut c_void) -> i32;
        }
        for lib in [c"librime-lua.so", c"liblua5.4.so.0", c"liblua5.3.so.0"] {
            let handle = dlopen(lib.as_ptr(), 4 | 2);
            if !handle.is_null() {
                let local = dlsym(handle, name.as_ptr().cast());
                dlclose(handle);
                if !local.is_null() {
                    return local;
                }
            }
        }
    }
    symbol
}
#[cfg(windows)]
unsafe fn symbol(name: &[u8]) -> *mut c_void {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(name: *const u8) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }
    for dll in [
        b"rime-lua.dll\0".as_slice(),
        b"librime-lua.dll\0",
        b"lua54.dll\0",
        b"lua53.dll\0",
        b"lua.dll\0",
        b"rime.dll\0",
    ] {
        let h = GetModuleHandleA(dll.as_ptr());
        if !h.is_null() {
            let p = GetProcAddress(h, name.as_ptr());
            if !p.is_null() {
                return p;
            }
        }
    }
    std::ptr::null_mut()
}

use model::AiContext;

impl AiContext {
    fn parse(raw: Option<&str>) -> Self {
        fn clean(s: String, limit: usize) -> Option<String> {
            let text: String = s
                .chars()
                .filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
                .take(limit)
                .collect();
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        }
        let ctx: Self = raw
            .and_then(|v| serde_json::from_str(v).ok())
            .unwrap_or_default();
        let mut candidates = Vec::new();
        for text in ctx.candidates.into_iter().filter_map(|v| clean(v, 128)) {
            if !candidates.contains(&text) {
                candidates.push(text);
            }
            if candidates.len() == 3 {
                break;
            }
        }
        Self {
            preedit: ctx.preedit.and_then(|v| clean(v, 384)),
            candidates,
        }
    }
}

fn exchange(
    port: u16,
    token: &str,
    route: &str,
    input: &str,
    ms: u64,
    ctx: AiContext,
) -> Option<String> {
    if token.len() != 64
        || !token.bytes().all(|c| c.is_ascii_hexdigit())
        || !matches!(route, "rewrite" | "async_query")
        || input.is_empty()
        || input.len() > 256
        || !input
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" '`-".contains(&b))
    {
        return None;
    }
    let deadline = Instant::now()
        + Duration::from_millis(if route == "async_query" {
            25
        } else {
            ms.clamp(500, 10000)
        });
    let remaining = || deadline.checked_duration_since(Instant::now());
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, remaining()?).ok()?;
    let mut body = serde_json::json!({"input":input});
    if let Some(value) = ctx.preedit {
        body["preedit"] = value.into();
    }
    if !ctx.candidates.is_empty() {
        body["candidates"] = ctx.candidates.into();
    }
    let body = body.to_string();
    let request=format!("POST /v1/{route} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Qiwo-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
    stream.set_write_timeout(Some(remaining()?)).ok()?;
    stream.write_all(request.as_bytes()).ok()?;
    let mut data = Vec::new();
    let mut buf = [0; 2048];
    loop {
        stream.set_read_timeout(Some(remaining()?)).ok()?;
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        if data.len() + n > 16384 {
            return None;
        }
        data.extend_from_slice(&buf[..n]);
    }
    let response = std::str::from_utf8(&data).ok()?;
    let (headers, body) = response.split_once("\r\n\r\n")?;
    if !headers.starts_with("HTTP/1.1 200 ") && !headers.starts_with("HTTP/1.0 200 ") {
        return None;
    }
    Some(body.to_owned())
}

// Lua can close its package handles while a background request is running.
// Retain one loader reference for the lifetime of the input method.
fn retain_module() -> bool {
    static PIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PIN.get_or_init(|| unsafe {
        let address = qiwo_ai_direct as *const c_void;
        #[cfg(unix)]
        {
            let mut info: libc::Dl_info = std::mem::zeroed();
            libc::dladdr(address, &mut info) != 0
                && !info.dli_fname.is_null()
                && !libc::dlopen(info.dli_fname, libc::RTLD_NOW).is_null()
        }
        #[cfg(windows)]
        {
            #[link(name = "kernel32")]
            extern "system" {
                fn GetModuleHandleExW(
                    flags: u32,
                    address: *const c_void,
                    handle: *mut *mut c_void,
                ) -> i32;
            }
            let mut handle = std::ptr::null_mut();
            GetModuleHandleExW(4, address, &mut handle) != 0
        }
    })
}

/// # Safety
/// The host must pass its live Lua state on the owning thread.
#[no_mangle]
pub unsafe extern "C" fn qiwo_ai_direct(state: *mut c_void) -> i32 {
    invoke(state, true)
}

/// # Safety
/// The host must pass its live Lua state on the owning thread.
#[no_mangle]
pub unsafe extern "C" fn qiwo_loopback(state: *mut c_void) -> i32 {
    invoke(state, false)
}
unsafe fn invoke(state: *mut c_void, direct: bool) -> i32 {
    let read = symbol(b"lua_tolstring\0");
    let push = symbol(b"lua_pushlstring\0");
    if read.is_null() || push.is_null() {
        return 0;
    }
    let read: unsafe extern "C" fn(*mut c_void, i32, *mut usize) -> *const u8 =
        std::mem::transmute(read);
    let push: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> *const u8 =
        std::mem::transmute(push);
    let arg = |i| {
        let mut len = 0;
        let p = read(state, i, &mut len);
        if p.is_null()
            || len
                > if i == (if direct { 4 } else { 6 }) || direct && i == 1 {
                    32768
                } else {
                    256
                }
        {
            return None;
        }
        std::str::from_utf8(std::slice::from_raw_parts(p, len))
            .ok()
            .map(str::to_owned)
    };
    let result = std::panic::catch_unwind(|| {
        if direct {
            if !retain_module() {
                return None;
            }
            return direct::query(
                std::path::Path::new(&arg(1)?),
                &arg(2)?,
                &arg(3)?,
                AiContext::parse(arg(4).as_deref()),
            )
            .map(|v| v.to_string());
        }
        exchange(
            arg(1)?.parse().ok()?,
            &arg(2)?,
            &arg(3)?,
            &arg(4)?,
            arg(5)?.parse().ok()?,
            AiContext::parse(arg(6).as_deref()),
        )
    })
    .ok()
    .flatten();
    let result = result.or_else(|| direct.then(|| r#"{"status":"miss"}"#.to_owned()));
    if let Some(body) = result {
        push(state, body.as_ptr(), body.len());
        1
    } else {
        0
    }
}
