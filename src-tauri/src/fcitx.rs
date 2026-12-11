//! Explicitly selected Qiwo Fcitx instance. Never falls back to IBus or file sync.
use super::{UiSummary, WebDavConfig};
use gio::glib::{variant::ToVariant, Variant};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};

const DISCONNECTED: &str = "无法连接齐我 Fcitx5 实例，请从输入法菜单重新打开助手";
const BAD_CONFIG: &str = "同步配置无法读取：请检查 JSON 格式、文件权限（600）和大小（最多 64 KiB）";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub frontend: String,
    pub user_dir: PathBuf,
    pub config_file: PathBuf,
    pub device_id: String,
    pub version: String,
}

impl Info {
    fn parse(values: Vec<String>) -> Result<Self, String> {
        if values.len() != 5
            || values[0] != "qiwo-fcitx5-v1"
            || !Path::new(&values[1]).is_absolute()
            || !Path::new(&values[2]).is_absolute()
            || values[3].is_empty()
        {
            return Err("此 fcitx5 实例不支持齐我助手协议".into());
        }
        Ok(Self {
            frontend: "fcitx5-rime".into(),
            user_dir: values[1].clone().into(),
            config_file: values[2].clone().into(),
            device_id: values[3].clone(),
            version: values[4].clone(),
        })
    }
}

#[derive(Clone)]
struct Client {
    bus: gio::DBusConnection,
    owner: String,
}

impl Client {
    fn connect() -> Result<Self, String> {
        let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)
            .map_err(|_| DISCONNECTED.to_string())?;
        let reply = bus
            .call_sync(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetNameOwner",
                Some(&("org.fcitx.Fcitx5",).to_variant()),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                3000,
                None::<&gio::Cancellable>,
            )
            .map_err(|_| DISCONNECTED.to_string())?;
        let (owner,) = reply.get::<(String,)>().ok_or(DISCONNECTED)?;
        let client = Self { bus, owner };
        client.info()?;
        Ok(client)
    }

    fn call(&self, method: &str) -> Result<Variant, String> {
        self.call_args(method, None)
    }

    fn call_args(&self, method: &str, args: Option<&Variant>) -> Result<Variant, String> {
        // Pin the unique owner, so daemon replacement cannot redirect an open assistant.
        self.bus
            .call_sync(
                Some(&self.owner),
                "/rime",
                "org.fcitx.Fcitx.Rime1",
                method,
                args,
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                3000,
                None::<&gio::Cancellable>,
            )
            .map_err(|_| DISCONNECTED.to_string())
    }

    fn string(&self, method: &str) -> Result<String, String> {
        self.call(method)?
            .get::<(String,)>()
            .map(|v| v.0)
            .ok_or(DISCONNECTED.into())
    }

    fn info(&self) -> Result<Info, String> {
        let (values,) = self
            .call("GetQiwoCompanionInfo")?
            .get::<(Vec<String>,)>()
            .ok_or(DISCONNECTED)?;
        Info::parse(values)
    }
}

fn client() -> Result<Client, String> {
    static CLIENT: Mutex<Option<Client>> = Mutex::new(None);
    let mut slot = CLIENT.lock().map_err(|_| DISCONNECTED.to_string())?;
    if let Some(client) = slot.as_ref() {
        return Ok(client.clone());
    }
    let client = Client::connect()?;
    *slot = Some(client.clone());
    Ok(client)
}

pub fn info() -> Result<Info, String> {
    client()?.info()
}

fn read_settings(path: &Path) -> Result<Value, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(_) => return Err(BAD_CONFIG.into()),
    };
    if !meta.is_file() || meta.len() > 65536 || meta.permissions().mode() & 0o077 != 0 {
        return Err(BAD_CONFIG.into());
    }
    let value: Value =
        serde_json::from_slice(&fs::read(path).map_err(|_| BAD_CONFIG)?).map_err(|_| BAD_CONFIG)?;
    if !value.is_object() {
        return Err(BAD_CONFIG.into());
    }
    Ok(value)
}

fn field(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub fn load() -> Result<WebDavConfig, String> {
    let info = info()?;
    let value = read_settings(&info.config_file)?;
    Ok(WebDavConfig {
        server_url: field(&value, "remoteUrl"),
        username: field(&value, "username"),
        password: field(&value, "password"),
        device_id: info.device_id,
        auto_sync_minutes: value
            .get("autoSyncMinutes")
            .and_then(Value::as_u64)
            .filter(|minutes| *minutes <= 10080)
            .unwrap_or(0) as u32,
        ..Default::default()
    })
}

fn settings(config: &WebDavConfig, mut previous: Value) -> Result<Value, String> {
    if config.auto_sync_minutes > 10080 {
        return Err("自动同步间隔须在 0 至 10080 分钟之间（0 表示关闭）".into());
    }
    let enabled = !config.server_url.trim().is_empty();
    if enabled {
        let url = reqwest::Url::parse(config.server_url.trim())
            .map_err(|_| "请输入完整的 WebDAV 同步目录地址")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("WebDAV 地址须为 HTTP(S)，不能包含账号、查询参数或片段".into());
        }
    }
    previous["enabled"] = json!(enabled);
    previous["autoSyncMinutes"] = json!(config.auto_sync_minutes);
    previous["remoteUrl"] = json!(config.server_url.trim());
    previous["username"] = json!(config.username);
    if !config.password.is_empty() {
        previous.as_object_mut().unwrap().remove("passwordEnv");
        previous["password"] = json!(config.password);
    } else if config.username.is_empty() {
        previous.as_object_mut().unwrap().remove("passwordEnv");
        previous.as_object_mut().unwrap().remove("password");
    }
    let has_password =
        !field(&previous, "password").is_empty() || !field(&previous, "passwordEnv").is_empty();
    if config.username.is_empty() == has_password {
        return Err("用户名与密码须同时填写；留空密码会保留已保存的凭据".into());
    }
    Ok(previous)
}

fn write_settings(path: &Path, value: &Value) -> Result<(), String> {
    let parent = path.parent().ok_or("同步配置路径无效")?;
    fs::create_dir_all(parent).map_err(|_| "无法创建同步配置目录")?;
    let temp = parent.join(format!(".qiwo-webdav.{}.tmp", std::process::id()));
    // Exclusive creation + atomic rename keeps credentials private throughout the write.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|_| "无法创建临时同步配置")?;
    let result = (|| {
        let bytes = serde_json::to_vec_pretty(value).map_err(|_| "无法编码同步配置")?;
        if bytes.len() > 65536 {
            return Err("同步配置过大");
        }
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| "无法写入同步配置")?;
        fs::rename(&temp, path).map_err(|_| "无法保存同步配置")
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(String::from)
}

pub fn save(config: &WebDavConfig) -> Result<(), String> {
    static SAVE: Mutex<()> = Mutex::new(());
    let _guard = SAVE.lock().map_err(|_| "保存任务异常")?;
    let info = info()?;
    let device_id = normalized_device_id(&config.device_id)?;
    if busy(&client()?.string("GetWebDavSyncStatus")?) {
        return Err("请等待当前同步或部署完成后再保存配置".into());
    }
    if let Some(enrollment) =
        qiwo_sync::lifecycle::local::enrollment(&info.user_dir).map_err(|e| e.to_string())?
    {
        let store =
            qiwo_sync::lifecycle::store::Store::new(config.server_url.trim(), &config.username, "")
                .map_err(|e| e.to_string())?;
        if enrollment.endpoint != store.endpoint_id() || enrollment.device_id != device_id {
            return Err("已加入管理空间，不能直接更换同步地址或设备 ID".into());
        }
    }
    let value = settings(config, read_settings(&info.config_file)?)?;
    // Validate the independent WebDAV settings before accepting an identity change.
    // Store them first, so a filesystem failure cannot leave a silently changed ID.
    write_settings(&info.config_file, &value)?;
    if device_id != info.device_id {
        change_device_id(&device_id).map_err(|e| format!("同步连接配置已保存；{e}"))?;
    }
    Ok(())
}

fn normalized_device_id(raw: &str) -> Result<String, String> {
    let id = safe_device_id(raw.trim());
    if raw.trim().is_empty() || id == "." || id == ".." || id.len() > 128 {
        return Err("设备 ID 不能为空、不能为 . 或 ..，且规范化后最多 128 个字符".into());
    }
    Ok(id)
}

// Mirrored from qiwo-sync-core/installation.rs and Android QiwoSync.safeDeviceId.
// This companion's pinned sync-core predates the shared public helper; keep the
// same fixture contract here until that submodule can advance to a released commit.
fn safe_device_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let mapped = match ch.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9' | '.' | '_' | '-') => c,
            _ => '-',
        };
        if mapped == '-' && out.ends_with('-') {
            continue;
        }
        out.push(mapped);
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "unknown".into()
    } else {
        trimmed.into()
    }
}

fn change_device_id(id: &str) -> Result<(), String> {
    use std::time::{Duration, Instant};
    let client = client()?;
    let (reply,) = client
        .call_args("ChangeQiwoDeviceId", Some(&(id,).to_variant()))?
        .get::<(String,)>()
        .ok_or(DISCONNECTED)?;
    match reply.as_str() {
        "unchanged" => return Ok(()),
        "started" => {}
        "device-id-in-use" => return Err("该设备 ID 的同步目录已存在，请使用其他 ID".into()),
        "composing" => return Err("请先完成当前输入，再修改设备 ID".into()),
        "busy" | "rime-busy" => return Err("请等待当前同步或部署完成后再修改设备 ID".into()),
        "unsupported-sync-directory" => return Err("当前自定义同步目录不支持修改设备 ID".into()),
        _ => return Err("输入法未接受设备 ID 修改，请检查 ID 并重新打开试用窗口".into()),
    }
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let state = client.string("GetWebDavSyncStatus")?;
        if !busy(&state) {
            let actual = client.info()?.device_id;
            if state == "succeeded" && actual == id {
                return Ok(());
            }
            return Err(if actual == id {
                "设备 ID 已修改，但输入法重新部署失败，请检查试用日志"
            } else {
                "设备 ID 修改失败，请检查目录权限和试用日志"
            }
            .into());
        }
        if Instant::now() >= deadline {
            return Err("设备 ID 修改仍在进行，请稍后重新打开助手确认结果".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn probe_config(config: WebDavConfig) -> Result<WebDavConfig, String> {
    let info = info()?;
    let value = settings(&config, read_settings(&info.config_file)?)?;
    let mut config = config;
    config.password = field(&value, "password");
    if config.password.is_empty() && !field(&value, "passwordEnv").is_empty() {
        config.password = std::env::var(field(&value, "passwordEnv"))
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or("密码环境变量未设置")?;
    }
    Ok(config)
}

pub fn managed_capable() -> bool {
    client()
        .and_then(|c| c.string("ManagedSyncCapability"))
        .is_ok_and(|v| v == "qiwo-managed-v3-fcitx5-1")
}

pub fn cleanup_capable() -> bool {
    client()
        .and_then(|c| c.string("CleanupTaskCapability"))
        .is_ok_and(|v| v == "qiwo-cleanup-v2")
}

pub fn sync_apply_capable() -> bool {
    client()
        .and_then(|c| c.string("SyncApplyCapability"))
        .is_ok_and(|value| value == "qiwo-sync-apply-v1")
}

pub fn cancel_managed(id: &str) -> Result<bool, String> {
    client()?
        .call_args("CancelManagedSyncTask", Some(&(id,).to_variant()))?
        .get::<(bool,)>()
        .map(|v| v.0)
        .ok_or(DISCONNECTED.into())
}

pub fn managed_run(id: &str) -> Result<(), String> {
    use std::time::{Duration, Instant};
    if !managed_capable() {
        return Err("当前输入法不支持清理任务，请更新并重启输入法本体".into());
    }
    let client = client()?;
    if busy(&client.string("GetWebDavSyncStatus")?) {
        return Err("请等待当前任务完成".into());
    }
    let info = client.info()?;
    let result_path = qiwo_sync::lifecycle::local::safe_path(
        &info.user_dir,
        &format!(".qiwo-sync/managed-requests/{id}.result.json"),
    )
    .map_err(|e| e.to_string())?;
    if result_path.exists() {
        fs::remove_file(result_path).map_err(|_| "无法更新任务结果")?;
    }
    let reply = client.call_args("StartManagedSyncTask", Some(&(id,).to_variant()))?;
    if reply.get::<(String,)>().map(|v| v.0).as_deref() != Some("started") {
        return Err("输入法未接受清理任务，请完成当前输入并稍后重试".into());
    }
    let deadline = Instant::now() + Duration::from_secs(195);
    while busy(&client.string("GetWebDavSyncStatus")?) {
        if Instant::now() >= deadline {
            return Err("任务结果待确认；请等待输入法任务结束后重新扫描".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let bytes = qiwo_sync::lifecycle::local::read(
        &info.user_dir,
        &format!(".qiwo-sync/managed-requests/{id}.result.json"),
        64 * 1024,
    )
    .map_err(|_| "任务结果待确认；请等待输入法任务结束后重新扫描")?;
    let result: Value = serde_json::from_slice(&bytes).map_err(|_| "任务结果无法读取")?;
    if result["ok"] == true {
        Ok(())
    } else {
        Err(result["message"]
            .as_str()
            .unwrap_or("清理未完成；请重新扫描，原备份已保留")
            .into())
    }
}

pub fn busy(state: &str) -> bool {
    !matches!(state, "idle" | "succeeded" | "failed" | "cancelled")
}

pub fn action(method: &str) -> UiSummary {
    match client().and_then(|c| c.string(method)) {
        Ok(value) => UiSummary {
            ok: value == "started",
            text: match value.as_str() {
                "started" => "任务已交给 fcitx5，正在等待完成",
                "busy" | "rime-busy" => "输入法正在同步或部署，请稍后重试",
                "composing" => "请先完成当前输入，再执行此操作",
                "not-configured" => "请先保存 WebDAV 配置",
                _ => "输入法未接受操作，请检查同步配置与试用日志",
            }
            .into(),
        },
        Err(text) => UiSummary { ok: false, text },
    }
}

#[derive(Serialize)]
pub struct Status {
    pub state: String,
    pub error: String,
}

pub fn status() -> Result<Status, String> {
    let client = client()?;
    Ok(Status {
        state: client.string("GetWebDavSyncStatus")?,
        error: client.string("GetWebDavSyncError")?,
    })
}

pub fn cancel() -> Result<bool, String> {
    client()?
        .call("CancelWebDavSync")?
        .get::<(bool,)>()
        .map(|v| v.0)
        .ok_or(DISCONNECTED.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_sync_interval_preserves_settings_and_rejects_overflow() {
        let mut config = WebDavConfig {
            auto_sync_minutes: 15,
            ..Default::default()
        };
        let saved = settings(&config, json!({"extension":"preserved"})).unwrap();
        assert_eq!(saved["autoSyncMinutes"], 15);
        assert_eq!(saved["extension"], "preserved");
        config.auto_sync_minutes = 0;
        assert_eq!(settings(&config, saved).unwrap()["autoSyncMinutes"], 0);
        config.auto_sync_minutes = 10080;
        assert!(settings(&config, json!({})).is_ok());
        config.auto_sync_minutes = u32::MAX;
        assert!(settings(&config, json!({})).is_err());
    }

    #[test]
    fn identity_normalization_and_save_without_webdav() {
        for line in include_str!("../../tests/fixtures/device_id_cases.jsonl").lines() {
            let case: Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                safe_device_id(case["input"].as_str().unwrap()),
                case["expected"].as_str().unwrap()
            );
        }
        assert_eq!(normalized_device_id("My Desktop").unwrap(), "my-desktop");
        for raw in ["", " ", ".", ".."] {
            assert!(normalized_device_id(raw).is_err());
        }
        assert!(normalized_device_id(&"x".repeat(129)).is_err());
        assert_eq!(
            settings(&WebDavConfig::default(), json!({})).unwrap()["enabled"],
            false
        );
    }

    #[test]
    fn rejects_other_protocols_and_relative_paths() {
        for values in [
            vec![],
            vec!["upstream", "/data", "/config", "device", "version"],
            vec!["qiwo-fcitx5-v1", "relative", "/config", "device", "version"],
        ] {
            assert!(Info::parse(values.into_iter().map(String::from).collect()).is_err());
        }
    }

    #[test]
    fn exact_url_and_credentials_are_preserved() {
        let mut config = WebDavConfig {
            server_url: "https://example.com/exact/path".into(),
            username: "user".into(),
            password: " pass with spaces ".into(),
            ..Default::default()
        };
        let saved = settings(&config, json!({"passwordEnv":"OLD"})).unwrap();
        assert_eq!(saved["remoteUrl"], config.server_url);
        assert_eq!(saved["password"], " pass with spaces ");
        assert!(saved.get("passwordEnv").is_none());
        config.password.clear();
        let env = settings(&config, json!({"passwordEnv":"TEST_SECRET"})).unwrap();
        assert_eq!(env["passwordEnv"], "TEST_SECRET");
        assert!(settings(&config, json!({})).is_err());
        config.username.clear();
        assert!(settings(&config, saved).unwrap().get("password").is_none());
        for url in [
            "ftp://example.com",
            "https://user:secret@example.com",
            "https://example.com/?token=x",
        ] {
            config.server_url = url.into();
            assert!(settings(&config, json!({})).is_err());
        }
    }

    #[test]
    fn private_atomic_config_does_not_touch_neighbor() {
        let dir =
            std::env::temp_dir().join(format!("qiwo-companion-config-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("qiwo-webdav.json");
        let other = dir.join("ibus.conf");
        fs::write(&other, "unchanged").unwrap();
        write_settings(&path, &json!({"password":"secret"})).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(read_settings(&path).unwrap()["password"], "secret");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_settings(&path).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "unchanged");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn frontend_selection_is_explicit_and_fail_closed() {
        let parse = |args: &[&str]| {
            super::super::select_frontend(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(parse(&["companion"]), Ok(false));
        assert_eq!(parse(&["companion", "--frontend", "fcitx5-rime"]), Ok(true));
        for args in [
            vec!["--frontend"],
            vec!["--frontend", "typo"],
            vec!["--frontend=fcitx5-rime"],
            vec!["--frontend", "fcitx5-rime", "--frontend", "fcitx5-rime"],
        ] {
            assert!(parse(&args).is_err());
        }
    }

    /// Run only from addon/tests/desktop_companion.py against its disposable bus/profile.
    #[test]
    #[ignore]
    fn private_instance_integration() {
        use super::super::*;
        use crate::{
            app_update::{check_update, install_ime_update},
            config::{load_config, save_config},
            sync_commands::{probe, run_sync},
        };
        use std::time::{Duration, Instant};
        let profile = PathBuf::from(std::env::var("QIWO_COMPANION_TEST_PROFILE").unwrap());
        assert!(profile.ends_with("qiwo-fcitx5-companion/trial-autotest"));
        let mut identity = info().unwrap();
        assert_eq!(identity.user_dir, profile.join("data/fcitx5/rime"));
        assert_eq!(
            identity.config_file,
            profile.join("config/fcitx5/conf/qiwo-webdav.json")
        );
        FRONTEND_FCITX.set(true).unwrap();
        let wait_done = || {
            let deadline = Instant::now() + Duration::from_secs(90);
            loop {
                let state = status().unwrap();
                if !busy(&state.state) {
                    assert_eq!(state.state, "succeeded", "{}", state.error);
                    break;
                }
                assert!(Instant::now() < deadline, "maintenance timeout");
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        tauri::async_runtime::block_on(async {
            assert_eq!(frontend_info().await.unwrap()["frontend"], "fcitx5-rime");
            assert_eq!(
                rime_dir_display().await.unwrap(),
                identity.user_dir.display().to_string()
            );
            let mut config = load_config().await.unwrap();
            assert_eq!(config.device_id, identity.device_id);
            // Identity can be saved before entering a WebDAV account.
            config.device_id = format!("Companion Rename {}", std::process::id());
            config.server_url.clear();
            config.username.clear();
            config.password.clear();
            save_config(config.clone()).await.unwrap();
            identity = info().unwrap();
            config.device_id = normalized_device_id(&config.device_id).unwrap();
            assert_eq!(identity.device_id, config.device_id);
            assert_eq!(load_config().await.unwrap().device_id, config.device_id);
            config.server_url = std::env::var("QIWO_COMPANION_TEST_DAV").unwrap();
            config.username.clear();
            config.password.clear();
            save_config(config.clone()).await.unwrap();
            assert_eq!(config.remote_url().unwrap(), config.server_url);
            assert_eq!(load_config().await.unwrap().server_url, config.server_url);
            assert_eq!(
                fs::metadata(&identity.config_file)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert!(probe(config.clone()).await.ok);
            assert!(!run_sync("push".into(), config.clone()).await.ok);
            assert!(!run_sync("pull".into(), config.clone()).await.ok);
            let update = check_update().await;
            assert!(
                update.ok
                    && !update.can_install
                    && update.ime_version.is_none()
                    && update.url.is_none()
            );
            assert!(!install_ime_update("999.0.0".into()).await.ok);
            let result = run_sync("sync".into(), config).await;
            assert!(result.ok, "{}", result.text);
            wait_done();
            assert!(identity
                .user_dir
                .join("sync")
                .join(&identity.device_id)
                .is_dir());
            let result = redeploy().await;
            assert!(result.ok, "{}", result.text);
            wait_done();
            assert!(!fcitx_cancel().await.unwrap());
            assert_eq!(fcitx_status().await.unwrap()["state"], "succeeded");
        });
    }
}
