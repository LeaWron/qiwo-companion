#[cfg(windows)]
use crate::shell_open;
#[cfg(unix)]
use crate::user_update;
use crate::{
    blocking,
    sync_commands::{sync_gate, UiSummary},
    update_network,
};
#[cfg(all(unix, not(target_os = "macos")))]
use crate::{fcitx_update, fcitx_work, is_fcitx};
use serde::{Deserialize, Serialize};
pub(crate) static SELF_UPDATING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
fn user_update_supported() -> bool {
    #[cfg(unix)]
    {
        user_update::supported()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

// ---- 更新检查：查 qiwo-releases 里 companion-v* 的最新版 ----

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateInfo {
    pub(crate) ok: bool,
    pub(crate) text: String,
    pub(crate) url: Option<String>,
    /// 本机输入法的更新入口可用。
    pub(crate) can_install: bool,
    /// 待安装的输入法版本，一键更新时原样回传给 install_ime_update。
    pub(crate) ime_version: Option<String>,
    /// IBus publishes under two tag prefixes. Preserve the selected release for installation.
    pub(crate) ime_tag: Option<String>,
    /// 助手自身可自更新到的版本（Windows：下载便携 exe 原地自替换），
    /// 回传给 self_update。
    pub(crate) companion_version: Option<String>,
}

fn update_err(text: String) -> UpdateInfo {
    UpdateInfo {
        ok: false,
        text,
        ..Default::default()
    }
}

fn parse_version(s: &str) -> Vec<u64> {
    s.split('.')
        .map(|p| {
            p.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        })
        .collect()
}

fn update_check_failure(bundled: Option<UpdateInfo>, text: String) -> UpdateInfo {
    match bundled {
        Some(mut info) => {
            info.text = format!(
                "助手：{}（通用版本检查失败：{}）\n{}",
                env!("CARGO_PKG_VERSION"),
                text,
                info.text
            );
            info
        }
        None => update_err(text),
    }
}

#[cfg(test)]
mod shared_update_tests {
    use super::*;
    #[test]
    fn concurrent_installs_have_separate_staging_directories() {
        let first = ime_staging().unwrap();
        let second = ime_staging().unwrap();
        assert_ne!(first.path(), second.path());
        std::fs::write(first.path().join("installer.exe"), b"fixture").unwrap();
        assert!(!second.path().join("installer.exe").exists());
    }
    #[test]
    fn ime_install_versions_match_platform_releases() {
        assert!(valid_ime_version("0.2.18.4", true));
        assert!(valid_ime_version("0.1.10", false));
        for version in [
            "../1.2.3",
            "1.2.3-beta",
            "1.2.3.01",
            "1.2.3.+2",
            "1.2.3.4.5",
        ] {
            assert!(!valid_ime_version(version, true));
        }
    }
    #[test]
    fn ibus_update_and_install_resolve_published_tags() {
        for (tags, expected) in [
            (vec!["lin-v0.1.9"], "lin-v0.1.9"),
            (vec!["ibus-v0.1.10"], "ibus-v0.1.10"),
            (vec!["ibus-v0.1.10", "lin-v0.1.9"], "ibus-v0.1.10"),
            (vec!["lin-v0.1.11", "ibus-v0.1.10"], "lin-v0.1.11"),
            (vec!["ibus-v0.1.10", "lin-v0.1.10"], "ibus-v0.1.10"),
        ] {
            let releases: Vec<_> = tags
                .into_iter()
                .map(|t| UpdateRelease {
                    tag_name: t.into(),
                    html_url: format!("/tag/{t}"),
                    draft: false,
                    prerelease: false,
                })
                .collect();
            let (latest, version) = latest_release(&releases, IBUS_PREFIXES, None).unwrap();
            assert_eq!(latest.html_url, format!("/tag/{expected}"));
            let (install, _) = latest_release(&releases, IBUS_PREFIXES, Some(version)).unwrap();
            assert_eq!(install.tag_name, expected);
        }
    }
    #[test]
    fn common_lookup_failure_keeps_valid_package_update() {
        let info = update_check_failure(
            Some(UpdateInfo {
                ok: true,
                text: "package update".into(),
                can_install: true,
                ime_version: Some("0.1.4".into()),
                ..Default::default()
            }),
            "offline".into(),
        );
        assert!(info.ok && info.can_install);
        assert_eq!(info.ime_version.as_deref(), Some("0.1.4"));
        assert!(info.text.contains("通用版本检查失败") && info.text.contains("package update"));
        assert!(!update_check_failure(None, "offline".into()).ok);
    }
}

#[derive(Deserialize)]
struct UpdateRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

const IBUS_PREFIXES: &[&str] = &["ibus-v", "lin-v"];

#[cfg(any(windows, target_os = "linux", test))]
fn ime_staging() -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix("qiwo-update-")
        .tempdir()
        .map_err(|e| e.to_string())
}

// Windows publishes four-part IME versions. Companion and IBus publish triplets.
fn valid_ime_version(version: &str, windows: bool) -> bool {
    if update_network::valid_version(version) {
        return true;
    }
    windows
        && version.rsplit_once('.').is_some_and(|(base, revision)| {
            update_network::valid_version(base)
                && revision
                    .parse::<u64>()
                    .is_ok_and(|n| n.to_string() == revision)
        })
}

fn latest_release<'a>(
    releases: &'a [UpdateRelease],
    prefixes: &[&str],
    requested: Option<&str>,
) -> Option<(&'a UpdateRelease, &'a str)> {
    releases
        .iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let (rank, version) = prefixes
                .iter()
                .enumerate()
                .find_map(|(i, prefix)| r.tag_name.strip_prefix(prefix).map(|v| (i, v)))?;
            let windows = prefixes == ["win-v"];
            if !valid_ime_version(version, windows) || requested.is_some_and(|v| v != version) {
                return None;
            }
            let numbers = normalize_version(version);
            Some(((numbers, std::cmp::Reverse(rank)), (r, version)))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, release)| release)
}

#[tauri::command]
pub(crate) async fn check_update() -> UpdateInfo {
    #[cfg(all(unix, not(target_os = "macos")))]
    let bundled_update = if is_fcitx() {
        Some(
            fcitx_work(fcitx_update::check)
                .await
                .unwrap_or_else(update_err),
        )
    } else {
        None
    };
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let bundled_update: Option<UpdateInfo> = None;
    let client = match update_network::client() {
        Ok(client) => client,
        Err(error) => return update_check_failure(bundled_update, error),
    };
    let releases: Vec<UpdateRelease> = match update_network::releases(&client).await {
        Ok(releases) => releases,
        Err(error) => return update_check_failure(bundled_update, error),
    };
    let mut lines = Vec::new();
    let mut update_url: Option<String> = None;

    // Desktop assistants have a separate release and install path from the input method.
    let current_str = env!("CARGO_PKG_VERSION");
    let current = normalize_version(current_str);
    let mut companion_version: Option<String> = None;
    match latest_release(&releases, &["companion-v"], None) {
        Some((_, ver_str)) if normalize_version(ver_str) > current => {
            // Windows replaces the executable; Unix activates a verified user-owned bundle.
            if cfg!(target_os = "windows") || cfg!(unix) && user_update_supported() {
                lines.push(format!("助手：发现新版本 {ver_str}（当前 {current_str}）"));
                companion_version = Some(ver_str.to_owned());
            } else {
                lines.push(format!(
                    "助手：{current_str}（已发布 {ver_str}，随下次输入法更新一起送达）"
                ));
            }
        }
        Some(_) => lines.push(format!("助手：已是最新（{current_str}）")),
        None => lines.push("助手：尚无正式发布版本".into()),
    }

    if let Some(mut info) = bundled_update {
        info.text = format!("{}\n{}", lines.join("\n"), info.text);
        info.companion_version = companion_version;
        return info;
    }

    // 本机输入法（三端都有版本探测渠道了）
    let mut can_install = false;
    let mut ime_tag = None;
    let mut ime_version: Option<String> = None;
    {
        let prefixes = ime_tag_prefixes();
        match tauri::async_runtime::spawn_blocking(installed_ime_version)
            .await
            .ok()
            .flatten()
        {
            Some(installed) => match latest_release(&releases, prefixes, None) {
                Some((release, ver_str))
                    if normalize_version(ver_str) > normalize_version(&installed) =>
                {
                    lines.push(format!("输入法：发现新版本 {ver_str}（当前 {installed}）"));
                    update_url = Some(release.html_url.clone());
                    #[cfg(target_os = "macos")]
                    {
                        can_install = std::path::Path::new(MAC_IME).is_file();
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        can_install = true;
                    }
                    if prefixes == IBUS_PREFIXES {
                        ime_tag = Some(release.tag_name.clone());
                    }
                    ime_version = Some(ver_str.to_owned());
                }
                Some(_) => lines.push(format!("输入法：已是最新（{installed}）")),
                None => lines.push("输入法：远端暂无本平台的发布".into()),
            },
            None => lines.push("输入法：未检测到本机安装".into()),
        }
    }

    UpdateInfo {
        ok: true,
        text: lines.join("\n"),
        url: update_url,
        can_install,
        ime_version,
        ime_tag,
        companion_version,
    }
}

/// Read-only download probe for the user's Windows network; never replaces a binary.
#[tauri::command]
pub(crate) async fn verify_update_download() -> UiSummary {
    #[cfg(not(target_os = "windows"))]
    {
        UiSummary {
            ok: false,
            text: "本平台的助手随输入法更新送达".into(),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let result = async {
            #[derive(Deserialize)]
            struct Release {
                tag_name: String,
                draft: bool,
                prerelease: bool,
            }
            let client = update_network::client()?;
            let releases: Vec<Release> = update_network::releases(&client).await?;
            let version = releases
                .iter()
                .filter(|r| !r.draft && !r.prerelease)
                .filter_map(|r| r.tag_name.strip_prefix("companion-v"))
                .filter(|v| update_network::valid_version(v))
                .max_by_key(|v| normalize_version(v))
                .ok_or("没有可用于验证的正式助手版本")?;
            let directory = std::env::temp_dir().join(format!(
                "qiwo-update-probe-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            let downloaded = update_network::companion_download(version, &directory).await;
            let _ = tokio::fs::remove_dir_all(&directory).await;
            downloaded?;
            Ok::<_, String>(format!(
                "助手 {version} 的更新下载验证通过：清单、大小与 SHA-256 均一致，现有版本未替换"
            ))
        }
        .await;
        match result {
            Ok(text) => UiSummary { ok: true, text },
            Err(text) => UiSummary { ok: false, text },
        }
    }
}

/// Independently update the desktop assistant; preserve the input method and user data.
#[tauri::command]
pub(crate) async fn self_update(version: String) -> UiSummary {
    static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Ok(_gate) = GATE.try_lock() else {
        return UiSummary {
            ok: false,
            text: "助手更新正在进行".into(),
        };
    };
    let Ok(_task) = sync_gate().try_lock() else {
        return UiSummary {
            ok: false,
            text: "请等待同步或内容任务完成后更新助手".into(),
        };
    };
    if !update_network::valid_version(&version)
        || normalize_version(&version) <= normalize_version(env!("CARGO_PKG_VERSION"))
    {
        return UiSummary {
            ok: false,
            text: "请更新到已发布的更新版本".into(),
        };
    }
    SELF_UPDATING.store(true, std::sync::atomic::Ordering::Release);
    struct Finish;
    impl Drop for Finish {
        fn drop(&mut self) {
            SELF_UPDATING.store(false, std::sync::atomic::Ordering::Release);
        }
    }
    let _finish = Finish;
    #[cfg(unix)]
    {
        if !user_update::supported() {
            return UiSummary {
                ok: false,
                text: "本平台尚无独立助手附件".into(),
            };
        }
        match user_update::install(version).await {
            Ok(text) => {
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(800));
                    std::process::exit(0);
                });
                UiSummary { ok: true, text }
            }
            Err(text) => UiSummary { ok: false, text },
        }
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        UiSummary {
            ok: false,
            text: "本平台尚不支持独立助手更新".into(),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                return UiSummary {
                    ok: false,
                    text: format!("定位自身失败：{e}"),
                }
            }
        };
        let Some(directory) = exe.parent() else {
            return UiSummary {
                ok: false,
                text: "定位助手目录失败".into(),
            };
        };
        let staging = directory.join(format!(".qiwo-assistant-update-{}", std::process::id()));
        let staged = match update_network::companion_download(&version, &staging).await {
            Ok(staged) => staged,
            Err(error) => {
                let _ = tokio::fs::remove_dir_all(&staging).await;
                return UiSummary {
                    ok: false,
                    text: error,
                };
            }
        };
        tauri::async_runtime::spawn_blocking(move || {
            // Only a completely downloaded and verified inode can replace the running executable.
            let aside =
                exe.with_file_name(format!("qiwo-companion-{}.self.old", std::process::id()));
            if let Err(error) = update_network::replace_verified(&exe, &staged, &aside) {
                let _ = std::fs::remove_dir_all(&staging);
                return UiSummary {
                    ok: false,
                    text: error,
                };
            }
            if let Err(error) = std::process::Command::new(&exe).spawn() {
                let rollback =
                    std::fs::rename(&exe, &staged).and_then(|_| std::fs::rename(&aside, &exe));
                let _ = std::fs::remove_dir_all(&staging);
                return UiSummary {
                    ok: false,
                    text: format!(
                        "启动新版失败（{}）；{}",
                        error.kind(),
                        if rollback.is_ok() {
                            "已恢复旧版"
                        } else {
                            "旧版保留在 .self.old 文件，请恢复"
                        }
                    ),
                };
            }
            let _ = std::fs::remove_dir_all(&staging);
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(800));
                std::process::exit(0);
            });
            UiSummary {
                ok: true,
                text: format!("已更新到 {version}，正在重启助手…"),
            }
        })
        .await
        .unwrap_or_else(|_| UiSummary {
            ok: false,
            text: "助手更新任务异常".into(),
        })
    }
}

/// 清理历次自更新留下的让位残骸（旧实例已退出，此时可删）。
pub(crate) fn cleanup_old_self() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else { return };
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("qiwo-companion-") && name.ends_with(".self.old") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) const IBUS_VERSIONS: [&str; 2] =
    ["/usr/share/qiwo/VERSION", "/usr/local/share/qiwo/VERSION"];

#[cfg(target_os = "macos")]
const MAC_IME: &str = "/Library/Input Methods/Qiwo.app/Contents/MacOS/Qiwo";

fn ime_tag_prefixes() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &["win-v"]
    }
    #[cfg(target_os = "macos")]
    {
        &["mac-v"]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        IBUS_PREFIXES
    }
}

/// 归一化版本便于比较：数字化并去掉尾部 0（"0.1.0.0" 与 "0.1.0" 视为同版本）。
fn normalize_version(s: &str) -> Vec<u64> {
    let mut v = parse_version(s);
    while v.last() == Some(&0) {
        v.pop();
    }
    v
}

/// 本机输入法已安装版本。
#[cfg(target_os = "windows")]
pub(crate) fn installed_ime_version() -> Option<String> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY};
    use winreg::RegKey;
    // 32 位安装器写入的卸载信息（DisplayVersion 形如 0.1.0.0）
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Qiwo",
            KEY_READ | KEY_WOW64_32KEY,
        )
        .ok()?;
    key.get_value("DisplayVersion").ok()
}

#[cfg(target_os = "macos")]
pub(crate) fn installed_ime_version() -> Option<String> {
    let info: plist::Value =
        plist::from_file("/Library/Input Methods/Qiwo.app/Contents/Info.plist").ok()?;
    info.as_dictionary()?
        .get("CFBundleVersion")?
        .as_string()
        .map(String::from)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn installed_ime_version() -> Option<String> {
    // Windows 读注册表的 DisplayVersion、macOS 读 Info.plist 的 CFBundleVersion，
    // Linux 上没有等价的注册表或包内元数据——IBus 组件的 <version> 是组件协议
    // 版本，不是产品版本。所以 qiwo-ibus 的 CMake 装一个纯文本文件专门给这里读。
    //
    // 顺带一提：在装这个文件之前，引擎编进去的版本一直是上游 ibus-rime 的
    // 2.0.0，就算读到了也会得出「本地比 lin-v0.1.0 新」。
    for path in IBUS_VERSIONS {
        if let Ok(text) = std::fs::read_to_string(path) {
            let v = text.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 一键安装输入法更新。
#[tauri::command]
pub(crate) async fn install_ime_update(version: String) -> UiSummary {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(move || fcitx_update::install(&version))
            .await
            .unwrap_or_else(|text| UiSummary { ok: false, text });
    }
    match install_ime_update_impl(&version).await {
        Ok(text) => UiSummary { ok: true, text },
        Err(text) => UiSummary { ok: false, text },
    }
}

#[cfg(target_os = "macos")]
async fn install_ime_update_impl(_version: &str) -> Result<String, String> {
    blocking(|| {
        let fallback = "也可在输入法菜单栏托盘点「检查更新」";
        if !std::path::Path::new(MAC_IME).is_file() {
            return Err(format!("未找到齐我输入法程序，{fallback}"));
        }
        let status = std::process::Command::new(MAC_IME)
            .arg("--check-updates")
            .status()
            .map_err(|error| format!("无法启动齐我输入法更新器（{error}），{fallback}"))?;
        if !status.success() {
            return Err(format!("齐我输入法更新器退出异常（{status}），{fallback}"));
        }
        Ok("已唤起齐我输入法更新窗口，请按弹窗提示完成升级".into())
    })
    .await
}

/// Windows：下载对应 tag 的安装包并启动（NSIS 自行请求 UAC；升级免重启），
/// 不再让用户跳浏览器手动下载。
#[cfg(target_os = "windows")]
async fn install_ime_update_impl(version: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
        size: u64,
        digest: Option<String>,
    }
    #[derive(Deserialize)]
    struct Release {
        assets: Vec<Asset>,
    }

    if !valid_ime_version(version, true) {
        return Err("版本号无效".into());
    }
    let tag = format!("win-v{version}");
    let client = update_network::client()?;
    let rel: Release = update_network::release(&client, &tag).await?;

    let asset = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with("-installer.exe"))
        .ok_or_else(|| format!("{tag} 里没有安装包"))?;
    let temp = blocking(ime_staging).await?;
    let work = temp.path();
    let installer = work.join("installer.exe");
    update_network::download(
        &client,
        &asset.browser_download_url,
        &installer,
        &update_network::asset_digest(asset.size, asset.digest.as_deref())?,
    )
    .await?;
    blocking(move || shell_open(installer.as_os_str())).await?;
    // The elevated installer continues after this command returns.
    let _ = temp.keep();
    Ok(format!(
        "安装器已启动（{}），请在 UAC 提示中允许，按提示完成即可；升级免重启",
        asset.name
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn install_ime_update_impl(version: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
        size: u64,
        digest: Option<String>,
    }
    #[derive(Deserialize)]
    struct Release {
        assets: Vec<Asset>,
    }

    let input = version;
    if !update_network::valid_version(
        IBUS_PREFIXES
            .iter()
            .find_map(|p| input.strip_prefix(p))
            .unwrap_or(input),
    ) {
        return Err("版本号无效".into());
    }
    let client = update_network::client()?;
    let tag;
    let version;
    if let Some(v) = IBUS_PREFIXES
        .iter()
        .find_map(|prefix| input.strip_prefix(prefix))
    {
        semver::Version::parse(v).map_err(|e| e.to_string())?;
        tag = input.to_owned();
        version = v;
    } else {
        // Older callers pass only the version.
        let releases: Vec<UpdateRelease> = update_network::releases(&client).await?;
        let (release, _) = latest_release(&releases, IBUS_PREFIXES, Some(input))
            .ok_or_else(|| format!("找不到 IBus {input} 的正式发布"))?;
        tag = release.tag_name.clone();
        version = input;
    }
    let rel: Release = update_network::release(&client, &tag).await?;

    let asset = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with(".tar.gz"))
        .ok_or_else(|| format!("{tag} 里没有 tar.gz 安装包"))?;

    let temp = blocking(ime_staging).await?;
    let work = temp.path();
    let tarball = work.join("package.tar.gz");
    update_network::download(
        &client,
        &asset.browser_download_url,
        &tarball,
        &update_network::asset_digest(asset.size, asset.digest.as_deref())?,
    )
    .await?;

    let version = version.to_owned();
    blocking(move || {
        let work = temp.path();
        // 用系统 tar 而不是引入 tar+flate2 两个 crate：Linux 上 tar 一定在，
        // 而助手的体积和编译时间是要随每次输入法发布一起分发的。
        let out = std::process::Command::new("tar")
            .arg("-xzf")
            .arg(&tarball)
            .arg("-C")
            .arg(work)
            .output()
            .map_err(|e| format!("解包失败（系统没有 tar？）：{e}"))?;
        if !out.status.success() {
            return Err(format!(
                "解包失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }

        let installer = std::fs::read_dir(work)
            .map_err(|e| format!("读取解包结果失败：{e}"))?
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("install.sh"))
            .find(|p| p.is_file())
            .ok_or("安装包里没有 install.sh")?;

        // pkexec 需要绝对路径的可执行文件，所以显式用 /bin/sh 起脚本；
        // install.sh 靠 dirname "$0" 定位同目录下的 usr/，传绝对路径不影响。
        let st = std::process::Command::new("pkexec")
            .arg("/bin/sh")
            .arg(&installer)
            .status()
            .map_err(|e| format!("调用 pkexec 失败（系统没装 polkit？）：{e}"))?;
        if !st.success() {
            return Err(format!(
                "安装未完成（pkexec 退出码 {}），请重试",
                st.code().unwrap_or(-1)
            ));
        }

        // install.sh 在 root 下不重启 ibus——那样连的是 root 的会话总线，不是用户的。
        // 由本进程（普通用户身份）来重启。
        let _ = std::process::Command::new("ibus").arg("restart").status();
        Ok(format!("已更新到 {version}，并已重启 ibus"))
    })
    .await
}
