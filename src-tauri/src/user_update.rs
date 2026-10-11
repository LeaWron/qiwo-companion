//! Unix assistant updates live outside the input method installation and user dictionaries.
//! The bundled launcher delegates only to a newer, completely installed managed version.
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const APP: &str = "qiwo-companion.app";
const READY_ARG: &str = "--assistant-ready-token";
const MAX_BINARY: u64 = 128 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    version: String,
    source_commit: String,
    binary_sha256: String,
}

fn error(e: impl std::fmt::Display) -> String {
    format!("助手更新失败：{e}；现有版本保留")
}
fn version(v: &str) -> Option<Vec<u64>> {
    super::update_network::valid_version(v)
        .then(|| v.split('.').map(|p| p.parse().unwrap()).collect())
}
pub fn supported() -> bool {
    cfg!(target_os = "macos") || cfg!(all(target_os = "linux", target_arch = "x86_64"))
}
fn root() -> Result<PathBuf, String> {
    if unsafe { libc::geteuid() } == 0 {
        return Err("请以桌面用户身份更新助手".into());
    }
    let path = dirs::data_local_dir()
        .map(|p| p.join("qiwo/assistant-updates"))
        .ok_or_else(|| "无法定位用户更新目录".to_string())?;
    if path.exists() {
        owned(&path, true)?;
        fs::canonicalize(path).map_err(error)
    } else {
        Ok(path)
    }
}
fn owned(path: &Path, directory: bool) -> Result<(), String> {
    let m = fs::symlink_metadata(path).map_err(error)?;
    if m.file_type().is_symlink()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o022 != 0
        || (directory && !m.is_dir())
        || (!directory && !m.is_file())
    {
        return Err("助手更新目录或文件的所有权、类型、权限不安全".into());
    }
    Ok(())
}
fn mkdir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(error)?;
    owned(path, true)
}
fn binary(payload: &Path, mac: bool) -> PathBuf {
    if mac {
        payload.join(APP).join("Contents/MacOS/qiwo-companion")
    } else {
        payload.join("qiwo-companion")
    }
}
fn sha(path: &Path) -> Result<String, String> {
    owned(path, false)?;
    let f = fs::File::open(path).map_err(error)?;
    if f.metadata().map_err(error)?.len() > MAX_BINARY {
        return Err("助手程序过大".into());
    }
    let mut h = Sha256::new();
    let mut reader = f;
    let mut buffer = [0; 65536];
    loop {
        let n = reader.read(&mut buffer).map_err(error)?;
        if n == 0 {
            break;
        }
        h.update(&buffer[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
fn atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(error)?;
    let result = (|| {
        f.write_all(bytes).map_err(error)?;
        f.sync_all().map_err(error)?;
        fs::rename(&tmp, path).map_err(error)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn receipt(base: &Path, requested: &str, mac: bool) -> Result<(Receipt, PathBuf), String> {
    if version(requested).is_none() {
        return Err("助手版本号无效".into());
    }
    owned(base, true)?;
    owned(&base.join("versions"), true)?;
    let dir = base.join("versions").join(requested);
    owned(&dir, true)?;
    let file = dir.join("receipt.json");
    owned(&file, false)?;
    if fs::metadata(&file).map_err(error)?.len() > 4096 {
        return Err("助手安装记录过大".into());
    }
    let r: Receipt = serde_json::from_slice(&fs::read(file).map_err(error)?).map_err(error)?;
    owned(&dir.join("payload"), true)?;
    if mac {
        for part in [
            APP,
            "qiwo-companion.app/Contents",
            "qiwo-companion.app/Contents/MacOS",
        ] {
            owned(&dir.join("payload").join(part), true)?;
        }
    }
    let executable = binary(&dir.join("payload"), mac);
    if r.version != requested
        || r.source_commit.len() != 40
        || !r.source_commit.bytes().all(|c| c.is_ascii_hexdigit())
        || r.binary_sha256 != sha(&executable)?
    {
        return Err("助手安装记录或程序校验失败".into());
    }
    Ok((r, executable))
}
fn selected(base: &Path, current: &str, mac: bool) -> Option<PathBuf> {
    let pointer = base.join("current.json");
    owned(&pointer, false).ok()?;
    if fs::metadata(&pointer).ok()?.len() > 4096 {
        return None;
    }
    let requested: String = serde_json::from_slice(&fs::read(pointer).ok()?).ok()?;
    if version(&requested)? <= version(current)? {
        return None;
    }
    receipt(base, &requested, mac).ok().map(|(_, path)| path)
}
fn args() -> Vec<std::ffi::OsString> {
    let mut result = Vec::new();
    let mut input = std::env::args_os().skip(1);
    while let Some(arg) = input.next() {
        if arg == READY_ARG {
            input.next();
        } else {
            result.push(arg);
        }
    }
    result
}
pub fn delegate() {
    let Some(executable) = root()
        .ok()
        .and_then(|p| selected(&p, env!("CARGO_PKG_VERSION"), cfg!(target_os = "macos")))
    else {
        return;
    };
    let requested = executable.ancestors().find_map(|p| {
        p.file_name()
            .and_then(|v| v.to_str())
            .filter(|v| version(v).is_some())
    });
    if requested.is_some_and(|v| probe(&executable, v).is_ok())
        && Command::new(executable).args(args()).spawn().is_ok()
    {
        std::process::exit(0);
    }
    // A failed cached launch must never prevent opening the bundled version.
}
pub fn current_managed() -> bool {
    let Ok(base) = root() else {
        return false;
    };
    let Ok(current) = std::env::current_exe() else {
        return false;
    };
    receipt(&base, env!("CARGO_PKG_VERSION"), cfg!(target_os = "macos"))
        .is_ok_and(|(_, path)| path == current)
}
fn token_ok(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|c| c.is_ascii_hexdigit())
}
pub fn signal_ready() -> Result<(), String> {
    let argv: Vec<_> = std::env::args().collect();
    let tokens: Vec<_> = argv
        .windows(2)
        .filter(|w| w[0] == READY_ARG)
        .map(|w| w[1].as_str())
        .collect();
    if tokens.is_empty() {
        return Ok(());
    }
    if tokens.len() != 1 || !token_ok(tokens[0]) || !current_managed() {
        return Err("助手启动确认参数无效".into());
    }
    let base = root()?;
    owned(&base.join("health"), true)?;
    atomic(
        &base.join("health").join(format!("{}.json", tokens[0])),
        &serde_json::to_vec(
            &serde_json::json!({"version":env!("CARGO_PKG_VERSION"),"token":tokens[0]}),
        )
        .map_err(error)?,
    )
}
fn unpack(archive: &Path, payload: &Path, mac: bool) -> Result<(), String> {
    mkdir(payload)?;
    let mut archive = tar::Archive::new(GzDecoder::new(fs::File::open(archive).map_err(error)?));
    let mut total = 0u64;
    let mut count = 0usize;
    for item in archive.entries().map_err(error)? {
        let mut item = item.map_err(error)?;
        let path = item.path().map_err(error)?.into_owned();
        if path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err("助手附件包含越界路径".into());
        }
        if (mac && !path.starts_with(APP)) || (!mac && path != Path::new("qiwo-companion")) {
            return Err("助手附件包含非助手文件".into());
        }
        count += 1;
        total = total.checked_add(item.size()).ok_or("助手附件过大")?;
        if count > 4096 || total > 256 * 1024 * 1024 {
            return Err("助手附件超过解包限制".into());
        }
        let target = payload.join(path);
        let kind = item.header().entry_type();
        if kind.is_dir() {
            mkdir(&target)?;
        } else if kind.is_file() {
            mkdir(target.parent().ok_or("助手附件路径无效")?)?;
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&target)
                .map_err(error)?;
            std::io::copy(&mut item, &mut file).map_err(error)?;
            file.sync_all().map_err(error)?;
        } else {
            return Err("助手附件包含符号链接或非普通文件".into());
        }
    }
    let executable = binary(payload, mac);
    owned(&executable, false)?;
    fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).map_err(error)
}
fn probe(executable: &Path, expected: &str) -> Result<(), String> {
    let mut child = Command::new(executable)
        .arg("--assistant-version")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(error)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().map_err(error)? {
            let mut output = String::new();
            child
                .stdout
                .take()
                .ok_or("助手版本查询失败")?
                .take(256)
                .read_to_string(&mut output)
                .map_err(error)?;
            return if status.success() && output.trim() == expected {
                Ok(())
            } else {
                Err("新版助手无法启动或版本不符，保留现有版本".into())
            };
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("新版助手版本查询超时，保留现有版本".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn activate(
    base: &Path,
    requested: &str,
    executable: &Path,
    child: &mut Child,
    token: &str,
    mac: bool,
) -> Result<(), String> {
    let path = base.join("health").join(format!("{token}.json"));
    let deadline = Instant::now() + Duration::from_secs(30);
    let result = (|| {
        loop {
            if path.exists() {
                owned(&path, false)?;
                let bytes = fs::read(&path).map_err(error)?;
                if bytes.len() > 4096 {
                    return Err("助手启动确认过大".into());
                }
                let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(error)?;
                if value["version"] != requested || value["token"] != token {
                    return Err("助手启动确认不匹配".into());
                }
                break;
            }
            if child.try_wait().map_err(error)?.is_some() || Instant::now() > deadline {
                return Err("新版助手启动失败或超时，保留现有版本".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let (_, path) = receipt(base, requested, mac)?;
        if path != executable {
            return Err("助手安装路径发生变化".into());
        }
        atomic(
            &base.join("current.json"),
            &serde_json::to_vec(requested).map_err(error)?,
        )
    })();
    let _ = fs::remove_file(path);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
pub async fn install(requested: String) -> Result<String, String> {
    let base = root()?;
    mkdir(&base)?;
    mkdir(&base.join("versions"))?;
    mkdir(&base.join("health"))?;
    let lock_path = base.join("update.lock");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .map_err(error)?;
    owned(&lock_path, false)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("另一助手更新正在进行".into());
    }
    let stamp = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(error)?
            .as_nanos()
    );
    let staging = base.join(format!("install-{stamp}"));
    mkdir(&staging)?;
    let result = async {
        let archive = super::update_network::companion_download(&requested, &staging).await?;
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(staging.join("companion-manifest.json")).map_err(error)?,
        )
        .map_err(error)?;
        let base = base.clone();
        let staging = staging.clone();
        let requested = requested.clone();
        tauri::async_runtime::spawn_blocking(move || {
            unpack(
                &archive,
                &staging.join("payload"),
                cfg!(target_os = "macos"),
            )?;
            let executable = binary(&staging.join("payload"), cfg!(target_os = "macos"));
            probe(&executable, &requested)?;
            let receipt = Receipt {
                version: requested.clone(),
                source_commit: manifest["sourceCommit"]
                    .as_str()
                    .ok_or("源码标识缺失")?
                    .into(),
                binary_sha256: sha(&executable)?,
            };
            atomic(
                &staging.join("receipt.json"),
                &serde_json::to_vec(&receipt).map_err(error)?,
            )?;
            let installed = base.join("versions").join(&requested);
            if installed.exists() {
                return Err("该助手版本已有安装记录，请重新打开助手后检查更新".into());
            }
            fs::rename(&staging, &installed).map_err(error)?;
            let executable = binary(&installed.join("payload"), cfg!(target_os = "macos"));
            let token = format!("{:x}", Sha256::digest(stamp.as_bytes()));
            let launch = (|| {
                let mut child = Command::new(&executable)
                    .args(args())
                    .args([READY_ARG, &token])
                    .spawn()
                    .map_err(error)?;
                activate(
                    &base,
                    &requested,
                    &executable,
                    &mut child,
                    &token,
                    cfg!(target_os = "macos"),
                )
            })();
            if launch.is_err() {
                let _ = fs::remove_dir_all(&installed);
            }
            launch?;
            Ok::<_, String>(format!(
                "助手已独立更新到 {requested}，正在重新打开；输入法和词库保持不变"
            ))
        })
        .await
        .map_err(error)?
    }
    .await;
    let _ = fs::remove_dir_all(&staging);
    drop(lock);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn base() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "qiwo-self-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        mkdir(&p).unwrap();
        p
    }
    fn cached(base: &Path, v: &str) -> PathBuf {
        let dir = base.join("versions").join(v);
        mkdir(&dir.join("payload")).unwrap();
        let exe = binary(&dir.join("payload"), false);
        fs::write(&exe, b"verified assistant").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        atomic(
            &dir.join("receipt.json"),
            &serde_json::to_vec(&Receipt {
                version: v.into(),
                source_commit: "a".repeat(40),
                binary_sha256: sha(&exe).unwrap(),
            })
            .unwrap(),
        )
        .unwrap();
        atomic(&base.join("current.json"), &serde_json::to_vec(v).unwrap()).unwrap();
        exe
    }
    #[test]
    fn only_newer_verified_binary_is_selected() {
        let p = base();
        let exe = cached(&p, "0.1.18");
        assert_eq!(selected(&p, "0.1.17", false), Some(exe.clone()));
        assert!(selected(&p, "0.1.18", false).is_none());
        assert!(selected(&p, "0.1.19", false).is_none());
        fs::write(&exe, b"tampered").unwrap();
        assert!(selected(&p, "0.1.17", false).is_none());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn symbolic_link_pointer_cannot_select_an_update() {
        let p = base();
        cached(&p, "0.1.18");
        fs::rename(p.join("current.json"), p.join("other.json")).unwrap();
        std::os::unix::fs::symlink(p.join("other.json"), p.join("current.json")).unwrap();
        assert!(selected(&p, "0.1.17", false).is_none());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn failed_child_keeps_previous_active_version() {
        let p = base();
        cached(&p, "0.1.17");
        let previous = fs::read(p.join("current.json")).unwrap();
        let mut child = Command::new("/bin/false").spawn().unwrap();
        assert!(activate(
            &p,
            "0.1.18",
            Path::new("/missing"),
            &mut child,
            &"b".repeat(64),
            false
        )
        .is_err());
        assert_eq!(fs::read(p.join("current.json")).unwrap(), previous);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn unsafe_archive_entries_do_not_write_outside_payload() {
        let p = base();
        let archive = p.join("input.tar.gz");
        let f = fs::File::create(&archive).unwrap();
        let gz = flate2::write::GzEncoder::new(f, flate2::Compression::default());
        let mut builder = tar::Builder::new(gz);
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        h.set_mode(0o755);
        h.set_link_name("/etc/passwd").unwrap();
        h.set_cksum();
        builder
            .append_data(&mut h, "qiwo-companion", std::io::empty())
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        assert!(unpack(&archive, &p.join("payload"), false).is_err());
        assert!(!p.join("payload/qiwo-companion").exists());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn regular_linux_archive_is_extracted_and_executable() {
        let p = base();
        let archive = p.join("input.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            fs::File::create(&archive).unwrap(),
            flate2::Compression::default(),
        );
        let mut tar = tar::Builder::new(gz);
        let bytes = b"#!/bin/sh\necho 0.1.18\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "qiwo-companion", &bytes[..])
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        unpack(&archive, &p.join("payload"), false).unwrap();
        probe(&binary(&p.join("payload"), false), "0.1.18").unwrap();
        assert!(probe(&binary(&p.join("payload"), false), "0.1.19").is_err());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn startup_confirmation_activates_new_version_without_removing_old() {
        let p = base();
        let old = cached(&p, "0.1.17");
        let new = cached(&p, "0.1.18");
        atomic(
            &p.join("current.json"),
            &serde_json::to_vec("0.1.17").unwrap(),
        )
        .unwrap();
        mkdir(&p.join("health")).unwrap();
        let token = "c".repeat(64);
        atomic(
            &p.join("health").join(format!("{token}.json")),
            &serde_json::to_vec(&serde_json::json!({"version":"0.1.18","token":token})).unwrap(),
        )
        .unwrap();
        let mut child = Command::new("/bin/sleep").arg("5").spawn().unwrap();
        activate(&p, "0.1.18", &new, &mut child, &token, false).unwrap();
        assert_eq!(selected(&p, "0.1.17", false), Some(new));
        assert!(old.is_file());
        child.kill().unwrap();
        child.wait().unwrap();
        fs::remove_dir_all(p).unwrap();
    }
}
