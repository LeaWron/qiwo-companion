//! Shared assistant operations; Android owns input-idle waits and the native task lease.
use jni::{
    JNIEnv,
    objects::{JClass, JString},
    sys::jstring,
};
use qiwo_sync::{
    cleanup::Selection,
    lifecycle::{job::Job, local},
    types::SyncRequest,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    request: SyncRequest,
    #[serde(default)]
    args: Value,
}
fn identifier(args: &Value) -> Result<&str, String> {
    let id = args["id"].as_str().ok_or("缺少任务 ID")?;
    if id.len() != 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("任务 ID 无效".into());
    }
    Ok(id)
}
fn error(error: impl std::fmt::Display) -> String {
    error
        .to_string()
        .split_whitespace()
        .map(|part| {
            if part.contains("://") || part.contains('@') {
                "<地址或凭据已脱敏>"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
fn sync_dispatch(command: &str, input: Input) -> Result<Value, String> {
    let request = input.request;
    let root = &request.rime_user_dir;
    match command {
        "core_info" => Ok(
            json!({"version":env!("CARGO_PKG_VERSION"), "sourceCommit":option_env!("QIWO_ASSISTANT_SOURCE_COMMIT").unwrap_or("development"), "api":1}),
        ),
        "sync_pending_state" => serde_json::to_value(if root.is_dir() {
            qiwo_sync::changes::state(root).map_err(error)?
        } else {
            qiwo_sync::changes::PendingState::default()
        })
        .map_err(error),
        "cancel_sync_cleanup" => {
            let id = identifier(&input.args)?;
            let bytes = local::read(
                root,
                &format!(".qiwo-sync/managed-requests/{id}.json"),
                4 * 1024 * 1024,
            )
            .map_err(error)?;
            let job: Job = serde_json::from_slice(&bytes).map_err(error)?;
            if !matches!(job,Job::CleanupResiduals { ref plan } if plan.id==id && plan.actor==request.device_id)
            {
                return Err("清理任务身份不一致".into());
            }
            local::atomic_write(
                root,
                &format!(".qiwo-sync/managed-requests/{id}.cancel"),
                b"",
            )
            .map_err(error)?;
            Ok(json!(true))
        }
        _ => Err("未知的共享助手操作".into()),
    }
}
async fn dispatch(command: &str, input: Input) -> Result<Value, String> {
    let request = input.request;
    let root = &request.rime_user_dir;
    match command {
        "run_sync" => serde_json::to_value(
            qiwo_sync::sync_engine::SyncEngine::new()
                .execute(request)
                .await
                .map_err(error)?,
        )
        .map_err(error),
        "inspect_sync_content" => serde_json::to_value(
            qiwo_sync::inventory::inspect(
                root,
                request.remote_url.as_deref().ok_or("请先配置 WebDAV")?,
                request.username.as_deref().unwrap_or(""),
                request.password.as_deref().unwrap_or(""),
                &request.device_id,
            )
            .await
            .map_err(error)?,
        )
        .map_err(error),
        "preview_sync_cleanup" => {
            let selection: Selection =
                serde_json::from_value(input.args["selection"].clone()).map_err(error)?;
            let plan = qiwo_sync::cleanup::preview(&request, selection)
                .await
                .map_err(error)?;
            local::atomic_write(
                root,
                &format!(".qiwo-sync/managed-requests/{}.json", plan.id),
                &serde_json::to_vec(&Job::CleanupResiduals { plan: plan.clone() })
                    .map_err(error)?,
            )
            .map_err(error)?;
            Ok(
                json!({"id": plan.id, "backupPath": root.join(".qiwo-sync/cleanup-backups").join(&plan.id), "plan":plan}),
            )
        }
        "execute_sync_cleanup" => {
            if input.args["otherSyncPaused"] != true {
                return Err("请先暂停其他设备同步并核对清理范围".into());
            }
            let id = identifier(&input.args)?;
            let bytes = local::read(
                root,
                &format!(".qiwo-sync/managed-requests/{id}.json"),
                4 * 1024 * 1024,
            )
            .map_err(error)?;
            let job: Job = serde_json::from_slice(&bytes).map_err(error)?;
            let Job::CleanupResiduals { plan } = job else {
                return Err("不是有效的清理任务".into());
            };
            if plan.id != id || plan.actor != request.device_id {
                return Err("任务身份不一致".into());
            }
            if local::safe_path(
                root,
                &format!(".qiwo-sync/managed-requests/{}.cancel", plan.id),
            )
            .map_err(error)?
            .exists()
            {
                return Ok(
                    json!({"complete":false,"remoteDeleted":[],"localRemoved":[],"backupPath":"", "message":"清理已取消，尚未开始写入"}),
                );
            }
            serde_json::to_value(
                qiwo_sync::cleanup::execute(&request, &plan)
                    .await
                    .map_err(error)?,
            )
            .map_err(error)
        }
        _ => Err("未知的共享助手操作".into()),
    }
}
fn runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    use std::sync::{Mutex, OnceLock};
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    static INIT: Mutex<()> = Mutex::new(());
    if let Some(runtime) = RUNTIME.get() {
        return Ok(runtime);
    }
    let _guard = INIT.lock().map_err(error)?;
    if RUNTIME.get().is_none() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(error)?;
        let _ = RUNTIME.set(runtime);
    }
    RUNTIME
        .get()
        .ok_or_else(|| "共享助手运行环境初始化失败".into())
}
/// Caller controls the context and must hold the Android sync/native maintenance lease for writes.
pub fn call(command: &str, payload: &str) -> String {
    let result = std::panic::catch_unwind(|| -> Result<Value, String> {
        let input: Input = serde_json::from_str(payload).map_err(error)?;
        if !input.request.rime_user_dir.is_absolute() {
            return Err("用户目录必须是绝对路径".into());
        }
        if !matches!(
            command,
            "run_sync" | "inspect_sync_content" | "preview_sync_cleanup" | "execute_sync_cleanup"
        ) {
            return sync_dispatch(command, input);
        }
        let runtime = runtime()?;
        runtime.block_on(dispatch(command, input))
    })
    .unwrap_or_else(|_| Err("共享助手操作异常；已应用的内容保留".into()));
    match result {
        Ok(value) => json!({"ok":true,"value":value}),
        Err(message) => json!({"ok":false,"error":message}),
    }
    .to_string()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_fcitx_fcitx5_android_qiwo_assistant_SharedCore_callNative(
    mut env: JNIEnv,
    _class: JClass,
    command: JString,
    payload: JString,
) -> jstring {
    let result = (|| {
        let command: String = env.get_string(&command).map_err(error)?.into();
        let payload: String = env.get_string(&payload).map_err(error)?.into();
        Ok::<_, String>(call(&command, &payload))
    })()
    .unwrap_or_else(|message| json!({"ok":false,"error":message}).to_string());
    env.new_string(result)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};
    fn root() -> PathBuf {
        let value = std::env::temp_dir().join(format!(
            "qiwo-mobile-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&value).unwrap();
        value
    }
    fn payload(root: &std::path::Path, args: Value) -> String {
        json!({"request":{"frontend":"qiwo-android","rimeUserDir":root,"remoteUrl":null,"username":null,"password":null,
            "deviceId":"android-phone","mode":"sync","dryRun":false},"args":args}).to_string()
    }
    #[test]
    fn android_receipts_remain_readable_by_shared_pending_state() {
        let root = root();
        fs::create_dir_all(root.join(".qiwo-sync/applied-changes")).unwrap();
        let id = "a".repeat(64);
        fs::write(root.join(format!(".qiwo-sync/applied-changes/{id}.json")),json!({"id":id,"path":"sync/other/words.userdb.txt",
            "purpose":"learning-snapshot","operation":"added","beforeHash":null,"afterHash":"b".repeat(64),"committed":true}).to_string()).unwrap();
        fs::write(
            root.join(".qiwo-sync/file-sync-result.json"),
            json!({"id":"c".repeat(64),"outcome":"succeeded"}).to_string(),
        )
        .unwrap();
        let result: Value =
            serde_json::from_str(&call("sync_pending_state", &payload(&root, json!({})))).unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["value"]["pendingMerge"].as_array().unwrap().len(), 1);
        assert_eq!(result["value"]["fileSync"]["outcome"], "succeeded");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn cleanup_requires_confirmation_and_a_bounded_task_identifier() {
        let root = root();
        for args in [
            json!({"id":"../outside","otherSyncPaused":true}),
            json!({"id":"a".repeat(64),"otherSyncPaused":false}),
        ] {
            let result: Value =
                serde_json::from_str(&call("execute_sync_cleanup", &payload(&root, args))).unwrap();
            assert_eq!(result["ok"], false);
            assert!(!root.join(".qiwo-sync").exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn cleanup_checks_actor_and_lowercase_id_before_execution() {
        let root = root();
        let id = "a".repeat(64);
        let job = json!({"action":"cleanup-residuals","plan":{"id":id,"actor":"other","endpoint":"remote",
            "createdAt":"2025-01-01T00:00:00Z","selection":{"kind":"files","paths":[]},"files":{}}});
        local::atomic_write(
            &root,
            &format!(".qiwo-sync/managed-requests/{id}.json"),
            job.to_string().as_bytes(),
        )
        .unwrap();
        for (id, message) in [
            (id.clone(), "任务身份不一致"),
            (id.to_uppercase(), "任务 ID 无效"),
        ] {
            let result: Value = serde_json::from_str(&call(
                "execute_sync_cleanup",
                &payload(&root, json!({"id":id,"otherSyncPaused":true})),
            ))
            .unwrap();
            assert_eq!(result["error"], message);
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn core_identity_and_unknown_commands_have_structured_responses() {
        let root = root();
        let identity: Value =
            serde_json::from_str(&call("core_info", &payload(&root, json!({})))).unwrap();
        assert_eq!(identity["value"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(identity["value"]["api"], 1);
        let unknown: Value =
            serde_json::from_str(&call("delete-everything", &payload(&root, json!({})))).unwrap();
        assert_eq!(unknown["ok"], false);
        fs::remove_dir_all(root).unwrap();
    }
}
