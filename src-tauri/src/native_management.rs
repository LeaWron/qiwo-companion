//! Platform adapters for one shared cleanup workflow. Old native binaries are
//! never probed with unknown commands (older IBus treats every request as sync).
use std::{fs, path::Path};

pub const PROTOCOL: &str = "qiwo-cleanup-v2";
pub const SYNC_PROTOCOL: &str = "qiwo-sync-apply-v1";
pub const NEED_SYNC_UPDATE: &str = "请更新并启动齐我输入法本体，以启用安全同步和待合并、待部署管理";
pub const NEED_UPDATE: &str = "请更新并启动齐我输入法本体，再重新打开助手以启用清理";

fn command_marker(path: &Path, command: &str, wide: bool) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > 128 * 1024 * 1024 {
        return false;
    }
    use std::{
        collections::HashMap,
        io::Read,
        sync::{Mutex, OnceLock},
    };
    type Key = (std::path::PathBuf, String, bool);
    type Entry = (u64, std::time::SystemTime, bool);
    static CACHE: OnceLock<Mutex<HashMap<Key, Entry>>> = OnceLock::new();
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let key = (path.to_owned(), command.to_owned(), wide);
    let cache = CACHE.get_or_init(Default::default);
    if let Some((len, time, found)) = cache.lock().ok().and_then(|c| c.get(&key).copied()) {
        if len == meta.len() && time == modified {
            return found;
        }
    }
    let marker: Vec<u8> = if wide {
        command.encode_utf16().flat_map(u16::to_le_bytes).collect()
    } else {
        command.as_bytes().to_vec()
    };
    if marker.is_empty() {
        return false;
    }
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut block = vec![0; 65536 + marker.len() - 1];
    let mut carry = 0;
    let found = loop {
        let Ok(n) = file.read(&mut block[carry..]) else {
            return false;
        };
        if n == 0 {
            break false;
        }
        let end = carry + n;
        if block[..end].windows(marker.len()).any(|w| w == marker) {
            break true;
        }
        carry = end.min(marker.len() - 1);
        block.copy_within(end - carry..end, 0);
    };
    if let Ok(mut c) = cache.lock() {
        c.insert(key, (meta.len(), modified, found));
    }
    found
}

#[cfg(target_os = "linux")]
pub fn ibus_call(request: &str, management: bool) -> Result<String, String> {
    use std::{
        io::{Read, Write},
        net::Shutdown,
        os::fd::AsRawFd,
        os::unix::net::UnixStream,
        time::Duration,
    };
    let path = gio::glib::user_runtime_dir().join("qiwo-ibus-rime-sync.sock");
    let mut stream = UnixStream::connect(path).map_err(|_| NEED_UPDATE.to_owned())?;
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of_val(&peer) as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut peer as *mut libc::ucred).cast(),
            &mut size,
        )
    };
    if result != 0 || peer.uid != unsafe { libc::geteuid() } {
        return Err("输入法连接身份不一致".into());
    }
    if management
        && !command_marker(
            Path::new(&format!("/proc/{}/exe", peer.pid)),
            PROTOCOL,
            false,
        )
    {
        return Err(NEED_UPDATE.into());
    }
    stream
        .set_read_timeout(Some(Duration::from_secs(if request == "CAPS\n" {
            5
        } else {
            210
        })))
        .map_err(|_| "无法配置输入法连接")?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|_| "无法配置输入法连接")?;
    stream
        .write_all(request.as_bytes())
        .map_err(|_| "无法提交输入法任务")?;
    stream
        .shutdown(Shutdown::Write)
        .map_err(|_| "无法提交输入法任务")?;
    let mut response = String::new();
    stream
        .take(65537)
        .read_to_string(&mut response)
        .map_err(|_| "输入法任务结果待确认，请重新扫描")?;
    if response.len() > 65536 {
        return Err("输入法响应过大".into());
    }
    if let Some(text) = response.strip_prefix("OK\n") {
        Ok(text.trim().into())
    } else {
        Err(response
            .strip_prefix("ERROR\n")
            .unwrap_or("输入法响应无效")
            .trim()
            .into())
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn executable() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "windows")]
    {
        super::find_qiwo_deployer()
    }
    #[cfg(target_os = "macos")]
    {
        Some("/Library/Input Methods/Qiwo.app/Contents/MacOS/Qiwo".into())
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn native_command(args: &[&str]) -> Result<std::process::Output, String> {
    use std::{
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };
    let exe = executable().ok_or(NEED_UPDATE)?;
    let marker = if cfg!(target_os = "windows") {
        "/cleanup-capability"
    } else {
        "--cleanup-capability"
    };
    if !command_marker(&exe, marker, cfg!(target_os = "windows")) {
        return Err(NEED_UPDATE.into());
    }
    let mut command = Command::new(exe);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().map_err(|_| "无法启动输入法管理接口")?;
    let deadline = Instant::now() + Duration::from_secs(if args.len() == 1 { 5 } else { 210 });
    while child
        .try_wait()
        .map_err(|_| "输入法任务状态异常")?
        .is_none()
    {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("输入法任务结果待确认，请等待任务结束后重新扫描".into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    child
        .wait_with_output()
        .map_err(|_| "无法读取输入法任务结果".into())
}

pub fn cleanup_supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        if super::is_fcitx() {
            return super::fcitx::cleanup_capable();
        }
        ibus_call("CAPS\n", true).is_ok_and(|reply| reply == PROTOCOL)
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let flag = if cfg!(target_os = "windows") {
            "/cleanup-capability"
        } else {
            "--cleanup-capability"
        };
        native_command(&[flag]).is_ok_and(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == PROTOCOL
        })
    }
}

pub fn sync_apply_supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        if super::is_fcitx() {
            return super::fcitx::sync_apply_capable();
        }
        ibus_call("SYNCAPPLY\n", true).is_ok_and(|reply| reply == SYNC_PROTOCOL)
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let Some(exe) = executable() else {
            return false;
        };
        let flag = if cfg!(target_os = "windows") {
            "/sync-apply-capability"
        } else {
            "--sync-apply-capability"
        };
        command_marker(&exe, flag, cfg!(target_os = "windows"))
            && native_command(&[flag]).is_ok_and(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).trim() == SYNC_PROTOCOL
            })
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn sync_command(
    exe: Option<std::path::PathBuf>,
) -> Result<std::process::Command, super::UiSummary> {
    exe.map(std::process::Command::new)
        .ok_or_else(|| super::UiSummary {
            ok: false,
            text: NEED_SYNC_UPDATE.into(),
        })
}

pub fn sync_action(action: &str) -> super::UiSummary {
    if !sync_apply_supported() {
        return super::UiSummary {
            ok: false,
            text: NEED_SYNC_UPDATE.into(),
        };
    }
    #[cfg(target_os = "linux")]
    let result = {
        if super::is_fcitx() {
            let method = match action {
                "sync" => "StartWebDavSync",
                "merge" => "MergePendingSync",
                "deploy" => "QiwoDeploy",
                _ => {
                    return super::UiSummary {
                        ok: false,
                        text: "同步操作无效".into(),
                    }
                }
            };
            return super::fcitx::action(method);
        }
        let request = match action {
            "sync" => "SYNC\n",
            "merge" => "MERGE\n",
            "deploy" => "DEPLOY\n",
            _ => "",
        };
        if request.is_empty() {
            Err("同步操作无效".into())
        } else {
            ibus_call(request, true)
        }
    };
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let result = {
        use std::process::Stdio;
        let flags = if cfg!(target_os = "windows") {
            ["/sync", "/merge-pending", "/deploy"]
        } else {
            ["--safe-sync", "--merge-pending", "--safe-deploy"]
        };
        let flag = match action {
            "sync" => flags[0],
            "merge" => flags[1],
            "deploy" => flags[2],
            _ => {
                return super::UiSummary {
                    ok: false,
                    text: "同步操作无效".into(),
                }
            }
        };
        let mut command = match sync_command(executable()) {
            Ok(command) => command,
            Err(summary) => return summary,
        };
        command
            .arg(flag)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        // Waiting for input idle has no deadline. Cancellation is scoped through
        // the persistent task ID; never kill an in-progress native write.
        command
            .status()
            .map_err(|_| "无法启动输入法任务".into())
            .and_then(|status| {
                if status.success() {
                    Ok("任务已完成，请查看文件同步、词库合并和待部署状态".into())
                } else {
                    Err(
                        "任务未全部完成或已取消；已下载内容及待处理记录已保留，请查看各阶段状态"
                            .into(),
                    )
                }
            })
    };
    match result {
        Ok(text) => super::UiSummary { ok: true, text },
        Err(text) => super::UiSummary { ok: false, text },
    }
}

pub fn execute_cleanup(id: &str) -> Result<(), String> {
    if !super::cleanup::valid_task_id(id) {
        return Err("清理任务 ID 无效".into());
    }
    #[cfg(target_os = "linux")]
    {
        if super::is_fcitx() {
            return super::fcitx::managed_run(id);
        }
        ibus_call(&format!("CLEANUP {id}\n"), true).map(|_| ())
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let flag = if cfg!(target_os = "windows") {
            "/cleanup"
        } else {
            "--cleanup"
        };
        if native_command(&[flag, id])?.status.success() {
            Ok(())
        } else {
            Err("清理未完成，请等待其他任务结束，再重新扫描并核对备份".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marker_at_a_block_boundary_is_found_and_cache_tracks_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native");
        let mut bytes = vec![0; 65536 + PROTOCOL.len() - 3];
        bytes.extend(PROTOCOL.as_bytes());
        fs::write(&path, bytes).unwrap();
        assert!(command_marker(&path, PROTOCOL, false));
        fs::write(&path, b"legacy").unwrap();
        assert!(!command_marker(&path, PROTOCOL, false));
    }
    #[test]
    fn missing_sync_executable_returns_update_message() {
        let result = sync_command(None).unwrap_err();
        assert!(!result.ok);
        assert_eq!(result.text, NEED_SYNC_UPDATE);
    }
    #[test]
    fn old_native_programs_are_rejected_before_any_unknown_command() {
        let path = std::env::temp_dir().join(format!("qiwo-native-marker-{}", std::process::id()));
        fs::write(&path, b"legacy input method with only SYNC support").unwrap();
        assert!(!command_marker(&path, "/cleanup-capability", true));
        assert!(!command_marker(&path, PROTOCOL, false));
        fs::write(
            &path,
            "/cleanup-capability"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert!(command_marker(&path, "/cleanup-capability", true));
        assert!(!command_marker(&path, "/cleanup-capability", false));
        fs::write(&path, PROTOCOL).unwrap();
        assert!(command_marker(&path, PROTOCOL, false));
        fs::remove_file(path).unwrap();
    }
}
