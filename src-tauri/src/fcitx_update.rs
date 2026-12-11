//! Installed Fcitx5 package updates are performed by the root-owned user helper.
use super::{UiSummary, UpdateInfo};
use serde_json::Value;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const HELPER: &str = "/usr/bin/qiwo-fcitx5-update";
const LAUNCHER: &str = "/usr/bin/qiwo-fcitx5-assistant";
static UPDATING: AtomicBool = AtomicBool::new(false);

pub fn in_progress() -> bool {
    UPDATING.load(Ordering::Acquire)
}

pub fn installed_context() -> bool {
    static MANAGED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let helper = std::fs::symlink_metadata(HELPER).ok();
    super::fcitx_install::system_install(
        std::env::current_exe().ok().as_deref(),
        *MANAGED.get_or_init(super::user_update::current_managed),
        helper.map(|m| (m.is_file(), m.uid(), m.permissions().mode())),
    )
}

fn invoke(args: &[&str]) -> Result<Value, String> {
    if !installed_context() {
        return Err("隔离运行环境不支持系统更新，请从系统菜单打开齐我输入法设置".into());
    }
    use std::{
        io::{Read, Seek},
        process::Stdio,
        time::{Duration, Instant},
    };
    // Spool output so a full pipe never prevents the helper from exiting.
    let mut output = tempfile::tempfile().map_err(|_| "无法创建更新结果文件")?;
    let mut child = Command::new(HELPER)
        .args(args)
        .stdout(output.try_clone().map_err(|_| "无法读取更新结果")?)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "无法启动齐我更新组件")?;
    let install = args.first() == Some(&"install");
    let deadline = Instant::now()
        + Duration::from_secs(if install {
            1800
        } else if args.first() == Some(&"check") {
            120
        } else {
            10
        });
    while child
        .try_wait()
        .map_err(|_| "无法读取更新组件状态")?
        .is_none()
    {
        if Instant::now() >= deadline {
            if install {
                // Reap without interrupting package installation or rollback.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            } else {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err("等待更新组件超时，请查看更新状态".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    output.rewind().map_err(|_| "无法读取更新结果")?;
    let mut bytes = Vec::new();
    output
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取更新结果")?;
    if bytes.len() > 65536 {
        return Err("更新组件返回数据过大".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "更新组件返回格式无效".into())
}

pub fn local() -> Option<Value> {
    invoke(&["local"]).ok().filter(|v| v["ok"] == true)
}

pub fn check() -> UpdateInfo {
    if !installed_context() {
        return UpdateInfo {
            ok: true,
            text: "隔离运行环境使用独立构建；系统更新请从齐我输入法设置打开".into(),
            ..Default::default()
        };
    }
    match invoke(&["check"]) {
        Ok(value) => UpdateInfo {
            ok: value["ok"].as_bool().unwrap_or(false),
            text: value["text"].as_str().unwrap_or("无法检查更新").into(),
            url: value["url"].as_str().map(String::from),
            can_install: value["canInstall"].as_bool().unwrap_or(false),
            ime_version: value["imeVersion"].as_str().map(String::from),
            ime_tag: None,
            companion_version: None,
        },
        Err(text) => UpdateInfo {
            ok: false,
            text,
            ..Default::default()
        },
    }
}

pub fn install(version: &str) -> UiSummary {
    if UPDATING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return UiSummary {
            ok: false,
            text: "已有更新任务正在进行".into(),
        };
    }
    struct Finish;
    impl Drop for Finish {
        fn drop(&mut self) {
            UPDATING.store(false, Ordering::Release);
        }
    }
    let _finish = Finish;
    match invoke(&["install", "--version", version]) {
        Ok(value) => UiSummary {
            ok: value["ok"].as_bool().unwrap_or(false),
            text: value["text"].as_str().unwrap_or("更新未完成").into(),
        },
        Err(text) => UiSummary { ok: false, text },
    }
}

pub fn status() -> Result<Value, String> {
    invoke(&["status"])
}

pub fn restart(app: &tauri::AppHandle) -> Result<(), String> {
    let state = status()?;
    if state["restartRequired"] != true
        || !matches!(state["state"].as_str(), Some("succeeded" | "failed"))
    {
        return Err("更新尚未完成，不能重新打开助手".into());
    }
    // A child in the old desktop service would be killed when that service exits.
    let mut launch = Command::new("/usr/bin/systemd-run");
    launch.args(["--user", "--quiet", "--collect", "--property=Type=exec"]);
    for name in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "GTK_IM_MODULE",
        "QT_IM_MODULE",
        "XMODIFIERS",
    ] {
        if let Ok(value) = std::env::var(name) {
            launch.arg(format!("--setenv={name}={value}"));
        }
    }
    let result = launch
        .args([LAUNCHER, "--update-result"])
        .status()
        .map_err(|_| "无法重新打开助手，请从系统菜单打开".to_string())?;
    if !result.success() {
        return Err("无法重新打开助手，请从系统菜单打开".into());
    }
    app.exit(0);
    Ok(())
}
