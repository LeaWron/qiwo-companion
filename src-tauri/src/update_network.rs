//! Update-only HTTP policy. Each transaction reads current system proxy settings.
use reqwest::{Client, Response, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::{error::Error, path::Path, time::Duration};
use tokio::io::AsyncWriteExt;

const REPOSITORY: &str = "LeaWron/qiwo-releases";
const METADATA_LIMIT: usize = 1024 * 1024;
const ASSET_LIMIT: u64 = 256 * 1024 * 1024;
const ATTEMPTS: usize = 3;

pub fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent("qiwo-companion")
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .read_timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|e| describe(&e))
}

fn redact(text: &str) -> String {
    text.split_whitespace()
        .map(|part| {
            if part.contains("://")
                || part.contains('@')
                || part.to_ascii_lowercase().contains("token=")
            {
                "<地址或凭据已脱敏>".to_owned()
            } else {
                part.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(1000)
        .collect()
}

pub fn describe(error: &reqwest::Error) -> String {
    let mut causes = Vec::new();
    let top = error.to_string();
    causes.push(redact(&top));
    let mut source = error.source();
    while let Some(cause) = source {
        let text = redact(&cause.to_string());
        if causes.last() != Some(&text) {
            causes.push(text);
        }
        source = cause.source();
    }
    let detail = causes.join(" → ");
    let lower = detail.to_ascii_lowercase();
    let category = if error.is_timeout() {
        "请求超时"
    } else if error.status().is_some() {
        "HTTP 错误"
    } else if lower.contains("certificate")
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("unknownissuer")
    {
        "TLS 或证书验证失败"
    } else if lower.contains("dns") || lower.contains("lookup") || lower.contains("resolve") {
        "DNS 解析失败"
    } else if lower.contains("proxy") || lower.contains("tunnel") {
        "代理连接失败"
    } else if error.is_connect() {
        "连接失败（请检查系统代理或网络）"
    } else if error.is_body() || error.is_decode() {
        "下载传输中断"
    } else {
        "网络请求失败"
    };
    format!("{category}：{detail}")
}

fn retryable(error: &reqwest::Error) -> bool {
    if let Some(status) = error.status() {
        return status == StatusCode::REQUEST_TIMEOUT
            || status == StatusCode::TOO_MANY_REQUESTS
            || status.is_server_error();
    }
    let detail = describe(error).to_ascii_lowercase();
    !detail.contains("certificate")
        && !detail.contains("unknownissuer")
        && (error.is_timeout()
            || error.is_connect()
            || error.is_body()
            || error.is_decode()
            || error.is_request())
}

async fn response(client: &Client, url: &str, metadata: bool) -> Result<Response, reqwest::Error> {
    let request = client.get(url);
    let request = if metadata {
        request.timeout(Duration::from_secs(45))
    } else {
        request
    };
    request.send().await?.error_for_status()
}

async fn pause(attempt: usize) {
    tokio::time::sleep(Duration::from_millis(500 * (attempt as u64 + 1))).await;
}

pub async fn json<T: DeserializeOwned>(client: &Client, url: &str) -> Result<T, String> {
    for attempt in 0..ATTEMPTS {
        let result = async {
            let mut response = response(client, url, true).await?;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                if bytes.len() + chunk.len() > METADATA_LIMIT {
                    return Ok::<_, reqwest::Error>(None);
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(Some(bytes))
        }
        .await;
        match result {
            Ok(Some(bytes)) => {
                return serde_json::from_slice(&bytes).map_err(|_| "更新元数据格式无效".into())
            }
            Ok(None) => return Err("更新元数据超过大小限制".into()),
            Err(error) if attempt + 1 < ATTEMPTS && retryable(&error) => pause(attempt).await,
            Err(error) => return Err(describe(&error)),
        }
    }
    unreachable!()
}

// Public first-party index avoids the shared unauthenticated REST API quota.
const RELEASE_INDEX: &str =
    "https://raw.githubusercontent.com/LeaWron/qiwo-releases/main/updates/releases.json";
#[derive(Deserialize)]
struct ReleaseIndex {
    schema: u32,
    releases: Vec<serde_json::Value>,
}
async fn release_values(client: &Client) -> Result<Vec<serde_json::Value>, String> {
    type Cache = Option<(std::time::Instant, Vec<serde_json::Value>)>;
    static CACHE: tokio::sync::Mutex<Cache> = tokio::sync::Mutex::const_new(None);
    if let Some((time, values)) = CACHE.lock().await.as_ref() {
        if time.elapsed() < Duration::from_secs(300) {
            return Ok(values.clone());
        }
    }
    let values = load_release_values(
        client,
        RELEASE_INDEX,
        &format!("https://api.github.com/repos/{REPOSITORY}/releases?per_page=100"),
    )
    .await?;
    *CACHE.lock().await = Some((std::time::Instant::now(), values.clone()));
    Ok(values)
}
async fn load_release_values(
    client: &Client,
    index_url: &str,
    api_url: &str,
) -> Result<Vec<serde_json::Value>, String> {
    match json::<ReleaseIndex>(client, index_url).await {
        Ok(index) if index.schema == 1 => Ok(index.releases),
        Ok(_) => Err("发布索引版本不受支持".into()),
        Err(index_error) => json(client, api_url).await.map_err(|api_error| {
            format!("发布索引读取失败：{index_error}；备用查询失败：{api_error}")
        }),
    }
}
pub async fn releases<T: DeserializeOwned>(client: &Client) -> Result<Vec<T>, String> {
    serde_json::from_value(serde_json::Value::Array(release_values(client).await?))
        .map_err(|_| "发布列表格式无效".into())
}
pub async fn release<T: DeserializeOwned>(client: &Client, tag: &str) -> Result<T, String> {
    if let Some(value) = release_values(client)
        .await?
        .into_iter()
        .find(|value| value["tag_name"].as_str() == Some(tag))
    {
        return serde_json::from_value(value).map_err(|_| "发布附件元数据格式无效".into());
    }
    // A newly published tag can precede the index workflow by a few seconds.
    json(
        client,
        &format!("https://api.github.com/repos/{REPOSITORY}/releases/tags/{tag}"),
    )
    .await
}

#[derive(Clone, Deserialize)]
pub struct AssetDigest {
    pub size: u64,
    pub sha256: String,
}
impl AssetDigest {
    pub(super) fn validate(&self, limit: u64) -> Result<(), String> {
        if self.size == 0
            || self.size > limit
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err("发布清单中的附件大小或 SHA-256 无效".into());
        }
        Ok(())
    }
}

/// Staging is in the destination directory so the final rename is atomic.
struct StagingFile(PathBuf);
impl Drop for StagingFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub async fn download(
    client: &Client,
    url: &str,
    destination: &Path,
    expected: &AssetDigest,
) -> Result<(), String> {
    download_with_limit(client, url, destination, expected, ASSET_LIMIT).await
}

pub async fn download_with_limit(
    client: &Client,
    url: &str,
    destination: &Path,
    expected: &AssetDigest,
    limit: u64,
) -> Result<(), String> {
    expected.validate(limit)?;
    let parent = destination.parent().ok_or("下载目标目录无效")?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|_| "无法创建下载目录")?;
    for attempt in 0..ATTEMPTS {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let part = parent.join(format!(
            ".qiwo-update-{}-{nonce}-{attempt}.part",
            std::process::id()
        ));
        let _cleanup = StagingFile(part.clone());
        let result = download_once(client, url, &part, expected).await;
        match result {
            Ok(()) => {
                if let Err(error) = tokio::fs::rename(&part, destination).await {
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(format!("保存已校验下载失败：{}", error.kind()));
                }
                return Ok(());
            }
            Err((message, retry)) => {
                let _ = tokio::fs::remove_file(&part).await;
                if retry && attempt + 1 < ATTEMPTS {
                    pause(attempt).await;
                } else {
                    return Err(message);
                }
            }
        }
    }
    unreachable!()
}

async fn download_once(
    client: &Client,
    url: &str,
    part: &Path,
    expected: &AssetDigest,
) -> Result<(), (String, bool)> {
    let mut response = response(client, url, false)
        .await
        .map_err(|e| (describe(&e), retryable(&e)))?;
    if response
        .content_length()
        .is_some_and(|size| size != expected.size)
    {
        return Err(("下载响应大小与发布清单不一致".into(), false));
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part)
        .await
        .map_err(|e| (format!("创建临时下载失败：{}", e.kind()), false))?;
    let mut hash = Sha256::new();
    let mut size = 0_u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| (describe(&e), retryable(&e)))?
    {
        size += chunk.len() as u64;
        if size > expected.size {
            return Err(("下载内容超过发布清单大小".into(), false));
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| (format!("写入临时下载失败：{}", e.kind()), false))?;
        hash.update(&chunk);
    }
    if size != expected.size {
        return Err(("下载未完成，大小与发布清单不一致".into(), true));
    }
    if format!("{:x}", hash.finalize()) != expected.sha256.to_ascii_lowercase() {
        return Err(("下载 SHA-256 与发布清单不一致，保留现有版本".into(), false));
    }
    file.sync_all()
        .await
        .map_err(|e| (format!("保存临时下载失败：{}", e.kind()), false))?;
    Ok(())
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    size: u64,
    digest: Option<String>,
}
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ReleaseAsset>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema: u32,
    version: String,
    source_commit: String,
    assets: std::collections::BTreeMap<String, AssetDigest>,
}

pub fn valid_version(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes().all(|c| c.is_ascii_digit())
                && (p.len() == 1 || !p.starts_with('0'))
                && p.parse::<u64>().is_ok()
        })
}

pub async fn companion_download(version: &str, directory: &Path) -> Result<PathBuf, String> {
    if !valid_version(version) {
        return Err("版本号不合法".into());
    }
    let client = client()?;
    let tag = format!("companion-v{version}");
    let release: Release = release(&client, &tag).await?;
    if release.draft || release.prerelease || release.tag_name != tag {
        return Err("助手版本尚未正式发布".into());
    }
    let manifest_asset = release
        .assets
        .iter()
        .find(|a| a.name == "companion-manifest.json")
        .ok_or("正式发布缺少校验清单")?;
    let expected = AssetDigest {
        size: manifest_asset.size,
        sha256: manifest_asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .ok_or("发布清单缺少 SHA-256")?
            .into(),
    };
    if expected.size > METADATA_LIMIT as u64 {
        return Err("发布清单过大".into());
    }
    let manifest_path = directory.join("companion-manifest.json");
    download(
        &client,
        &format!("https://github.com/{REPOSITORY}/releases/download/{tag}/companion-manifest.json"),
        &manifest_path,
        &expected,
    )
    .await?;
    let bytes = tokio::fs::read(&manifest_path)
        .await
        .map_err(|_| "读取校验清单失败")?;
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| "发布清单格式无效")?;
    if manifest.schema != 1
        || manifest.version != version
        || manifest.source_commit.len() != 40
        || !manifest
            .source_commit
            .bytes()
            .all(|c| c.is_ascii_hexdigit())
    {
        return Err("发布清单版本或源码标识无效".into());
    }
    let suffix = if cfg!(target_os = "windows") {
        "portable.exe"
    } else if cfg!(target_os = "macos") {
        "macos-app.tar.gz"
    } else {
        "linux-bin.tar.gz"
    };
    let name = format!("qiwo-companion_{version}_{suffix}");
    let expected = manifest
        .assets
        .get(&name)
        .ok_or("发布清单缺少本平台助手附件")?;
    let public_asset = release
        .assets
        .iter()
        .find(|a| a.name == name)
        .ok_or("正式发布缺少本平台助手附件")?;
    if public_asset.size != expected.size
        || !public_asset
            .digest
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(&format!("sha256:{}", expected.sha256)))
    {
        return Err("发布清单与公开附件摘要不一致".into());
    }
    let path = directory.join(&name);
    download(
        &client,
        &format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{name}"),
        &path,
        expected,
    )
    .await?;
    Ok(path)
}

pub fn asset_digest(size: u64, digest: Option<&str>) -> Result<AssetDigest, String> {
    let expected = AssetDigest {
        size,
        sha256: digest
            .and_then(|d| d.strip_prefix("sha256:"))
            .ok_or("发布附件缺少 SHA-256，未开始安装")?
            .into(),
    };
    expected.validate(ASSET_LIMIT)?;
    Ok(expected)
}

#[cfg(any(target_os = "windows", test))]
pub fn replace_verified(exe: &Path, staged: &Path, aside: &Path) -> Result<(), String> {
    if aside.exists() {
        return Err("旧版恢复文件已存在，请检查后重试".into());
    }
    std::fs::rename(exe, aside).map_err(|e| {
        format!(
            "无法为新版让位（{}），现有版本未替换；请检查目录写入权限",
            e.kind()
        )
    })?;
    if let Err(error) = std::fs::rename(staged, exe) {
        let rollback = std::fs::rename(aside, exe);
        return Err(format!(
            "替换失败（{}）；{}",
            error.kind(),
            if rollback.is_ok() {
                "已恢复旧版"
            } else {
                "旧版保留在 .self.old 文件，请恢复"
            }
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }
    fn direct() -> Client {
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap()
    }
    fn digest(bytes: &[u8]) -> AssetDigest {
        AssetDigest {
            size: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(bytes)),
        }
    }
    struct Server {
        url: String,
        requests: Arc<Mutex<Vec<String>>>,
        worker: Option<thread::JoinHandle<()>>,
    }
    impl Server {
        fn new(count: usize, handler: impl Fn(usize, &str) -> Vec<u8> + Send + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let copied = requests.clone();
            let worker = thread::spawn(move || {
                let start = std::time::Instant::now();
                let mut index = 0;
                while index < count && start.elapsed() < Duration::from_secs(30) {
                    let (mut socket, _) = match listener.accept() {
                        Ok(socket) => socket,
                        Err(_) => {
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                    };
                    // BSD sockets may inherit the nonblocking listener flag.
                    // Read the whole mock HTTP request before sending its response.
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut data = Vec::new();
                    let mut chunk = [0; 1024];
                    while !data.windows(4).any(|part| part == b"\r\n\r\n") {
                        match socket.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(count) => data.extend_from_slice(&chunk[..count]),
                        }
                    }
                    if data.is_empty() {
                        continue;
                    }
                    let request = String::from_utf8_lossy(&data).to_string();
                    copied.lock().unwrap().push(request.clone());
                    socket.write_all(&handler(index, &request)).unwrap();
                    socket.shutdown(std::net::Shutdown::Write).unwrap();
                    // Drain until the client closes, avoiding an abrupt Windows TCP reset.
                    while matches!(socket.read(&mut chunk), Ok(count) if count > 0) {}
                    index += 1;
                }
            });
            Self {
                url,
                requests,
                worker: Some(worker),
            }
        }
    }
    impl Drop for Server {
        fn drop(&mut self) {
            self.worker.take().unwrap().join().unwrap();
        }
    }
    fn ok(bytes: &[u8]) -> Vec<u8> {
        [
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            )
            .into_bytes(),
            bytes.to_vec(),
        ]
        .concat()
    }
    fn temporary() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "qiwo-update-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn public_index_works_without_requesting_rate_limited_api() {
        let server = Server::new(1, |_, request| {
            assert!(request.starts_with("GET /index "));
            ok(br#"{"schema":1,"releases":[{"tag_name":"companion-v0.1.14","assets":[]}]}"#)
        });
        let values = runtime()
            .block_on(load_release_values(
                &direct(),
                &format!("{}/index", server.url),
                &format!("{}/rate-limited-api", server.url),
            ))
            .unwrap();
        assert_eq!(values[0]["tag_name"], "companion-v0.1.14");
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
    #[test]
    fn unavailable_index_uses_compatible_api_fallback() {
        let server = Server::new(2, |index, request| {
            if index == 0 {
                assert!(request.starts_with("GET /index "));
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                assert!(request.starts_with("GET /api "));
                ok(br#"[{"tag_name":"win-v0.2.17"}]"#)
            }
        });
        let values = runtime()
            .block_on(load_release_values(
                &direct(),
                &format!("{}/index", server.url),
                &format!("{}/api", server.url),
            ))
            .unwrap();
        assert_eq!(values[0]["tag_name"], "win-v0.2.17");
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    #[test]
    fn redirect_and_transient_http_retry_apply_only_verified_content() {
        let data = b"verified update";
        let server = Server::new(4, move |index, _| match index {
            0 => b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
            1 | 2 => {
                if index == 1 {
                    b"HTTP/1.1 302 Found\r\nLocation: /asset\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                } else {
                    ok(data)
                }
            }
            _ => ok(b"{}"),
        });
        let directory = temporary();
        let path = directory.join("candidate.exe");
        let runtime = runtime();
        runtime
            .block_on(download(&direct(), &server.url, &path, &digest(data)))
            .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), data);
        let result: serde_json::Value = runtime.block_on(json(&direct(), &server.url)).unwrap();
        assert!(result.is_object());
        assert_eq!(server.requests.lock().unwrap().len(), 4);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn interrupted_transfer_retries_without_replacing_existing_file_early() {
        let bytes = b"complete update";
        let directory = temporary();
        let path = directory.join("candidate.exe");
        std::fs::write(&path, b"old version").unwrap();
        let copied = path.clone();
        let server = Server::new(2, move |index, _| {
            assert_eq!(std::fs::read(&copied).unwrap(), b"old version");
            if index == 0 {
                b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\nbroken".to_vec()
            } else {
                ok(bytes)
            }
        });
        runtime()
            .block_on(download(&direct(), &server.url, &path, &digest(bytes)))
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn checksum_failure_and_replacement_failure_preserve_existing_version() {
        let server = Server::new(1, |_, _| ok(b"malicious"));
        let directory = temporary();
        let exe = directory.join("current.exe");
        std::fs::write(&exe, b"old version").unwrap();
        let expected = AssetDigest {
            size: 9,
            sha256: "0".repeat(64),
        };
        assert!(runtime()
            .block_on(download(&direct(), &server.url, &exe, &expected))
            .unwrap_err()
            .contains("SHA-256"));
        assert_eq!(std::fs::read(&exe).unwrap(), b"old version");
        assert!(
            replace_verified(&exe, &directory.join("missing"), &directory.join("aside")).is_err()
        );
        assert_eq!(std::fs::read(&exe).unwrap(), b"old version");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn diagnostics_hide_urls_credentials_tokens_and_keep_causes() {
        let text =
            redact("proxy https://alice:secret@host/a?token=private failed: connection refused");
        for secret in ["alice", "secret", "host", "private"] {
            assert!(!text.contains(secret));
        }
        assert!(text.contains("connection refused"));
        assert!(valid_version("0.1.15"));
        assert!(!valid_version("1..2"));
        assert!(!valid_version("01.2.3"));
        assert!(asset_digest(42, Some("sha256:bad")).is_err());
    }

    #[test]
    #[ignore = "explicit live public release download verification"]
    fn public_platform_companion_manifest_and_download_verify() {
        let directory = temporary();
        let file = runtime()
            .block_on(companion_download("0.1.17", &directory))
            .unwrap();
        assert!(std::fs::metadata(file).unwrap().len() > 1024 * 1024);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_system_proxy_is_used_for_metadata_and_download() {
        if std::env::var_os("QIWO_SYSTEM_PROXY_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "update_network::tests::windows_system_proxy_is_used_for_metadata_and_download",
                    "--nocapture",
                ])
                .env("QIWO_SYSTEM_PROXY_CHILD", "1")
                .env_remove("HTTP_PROXY")
                .env_remove("http_proxy")
                .env_remove("HTTPS_PROXY")
                .env_remove("https_proxy")
                .env_remove("ALL_PROXY")
                .env_remove("all_proxy")
                .env_remove("NO_PROXY")
                .env_remove("no_proxy")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        assert_eq!(
            std::env::var("GITHUB_ACTIONS").as_deref(),
            Ok("true"),
            "registry fixture is CI-only"
        );
        use winreg::{
            enums::{HKEY_CURRENT_USER, KEY_ALL_ACCESS},
            RegKey,
        };
        struct Restore {
            key: RegKey,
            values: Vec<(&'static str, Option<winreg::RegValue>)>,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                for (name, value) in &self.values {
                    if let Some(value) = value {
                        self.key.set_raw_value(name, value).unwrap();
                    } else {
                        let _ = self.key.delete_value(name);
                    }
                }
            }
        }
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings",
                KEY_ALL_ACCESS,
            )
            .unwrap();
        let names = ["ProxyEnable", "ProxyServer", "ProxyOverride"];
        let values = names
            .iter()
            .map(|&name| (name, key.get_raw_value(name).ok()))
            .collect();
        let restore = Restore { key, values };
        let server = Server::new(2, |index, request| {
            assert!(request.contains("qiwo-update-network-test.invalid"));
            if index == 0 {
                ok(b"{\"proxy\":true}")
            } else {
                ok(b"verified")
            }
        });
        restore.key.set_value("ProxyEnable", &1_u32).unwrap();
        restore.key.set_value("ProxyServer", &server.url).unwrap();
        restore.key.set_value("ProxyOverride", &"").unwrap();
        let client = client().unwrap();
        let data: serde_json::Value = runtime()
            .block_on(json(
                &client,
                "http://qiwo-update-network-test.invalid/metadata",
            ))
            .unwrap();
        assert_eq!(data["proxy"], true);
        let directory = temporary();
        runtime()
            .block_on(download(
                &client,
                "http://qiwo-update-network-test.invalid/asset",
                &directory.join("update"),
                &digest(b"verified"),
            ))
            .unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[cfg(windows)]
    #[test]
    fn windows_native_roots_work_and_certificate_validation_stays_enabled() {
        assert_eq!(
            std::env::var("GITHUB_ACTIONS").as_deref(),
            Ok("true"),
            "certificate-store fixture is CI-only"
        );
        use std::process::{Command, Stdio};
        fn output(command: &mut Command) -> std::process::Output {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = command.spawn().unwrap();
            let started = std::time::Instant::now();
            loop {
                if child.try_wait().unwrap().is_some() {
                    return child.wait_with_output().unwrap();
                }
                if started.elapsed() > Duration::from_secs(15) {
                    let _ = child.kill();
                    let result = child.wait_with_output().unwrap();
                    panic!(
                        "certificate fixture command timed out: {}",
                        String::from_utf8_lossy(&result.stderr)
                    );
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        eprintln!("TLS fixture: starting loopback server");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/update-tls");
        let openssl = std::env::var("QIWO_TEST_OPENSSL").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let worker = Command::new(&openssl)
            .args([
                "s_server",
                "-quiet",
                "-www",
                "-accept",
                &address.to_string(),
                "-cert",
            ])
            .arg(fixture.join("server.pem"))
            .arg("-key")
            .arg(fixture.join("server-key.pem"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        struct Kill(std::process::Child);
        impl Drop for Kill {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let _worker = Kill(worker);
        let start = std::time::Instant::now();
        while std::net::TcpStream::connect(address).is_err() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(50));
        }
        let runtime = runtime();
        let url = format!("https://localhost:{}/", address.port());
        eprintln!("TLS fixture: checking untrusted certificate");
        let before = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let error = runtime
            .block_on(async { before.get(&url).send().await })
            .unwrap_err();
        assert!(describe(&error).contains("证书"), "{}", describe(&error));
        eprintln!("TLS fixture: calculating temporary root fingerprint");
        let fingerprint = output(
            Command::new(&openssl)
                .args(["x509", "-in"])
                .arg(fixture.join("ca.pem"))
                .args(["-noout", "-fingerprint", "-sha1"]),
        );
        assert!(fingerprint.status.success());
        let thumbprint = String::from_utf8(fingerprint.stdout)
            .unwrap()
            .split('=')
            .nth(1)
            .unwrap()
            .trim()
            .replace(':', "");
        assert!(
            !output(Command::new("certutil").args(["-store", "Root", &thumbprint]))
                .status
                .success(),
            "test root already exists"
        );
        struct RemoveRoot(String);
        impl Drop for RemoveRoot {
            fn drop(&mut self) {
                assert!(output(Command::new("certutil").args([
                    "-f",
                    "-delstore",
                    "Root",
                    &self.0
                ]))
                .status
                .success());
            }
        }
        eprintln!("TLS fixture: importing temporary root into isolated CI machine store");
        assert!(output(
            Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command",
                    "$ErrorActionPreference = 'Stop'; $certificate = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($env:QIWO_TEST_ROOT_FILE); $store = [System.Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine'); try { $store.Open([System.Security.Cryptography.X509Certificates.OpenFlags]::ReadWrite); $store.Add($certificate) } finally { $store.Close() }"])
                .env("QIWO_TEST_ROOT_FILE", fixture.join("ca.pem"))
        )
        .status
        .success());
        let _root = RemoveRoot(thumbprint);
        eprintln!("TLS fixture: checking system trust");
        let after = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        runtime.block_on(async {
            let response = after.get(&url).send().await.unwrap();
            assert!(response.status().is_success());
            response.bytes().await.unwrap();
        });
        drop(after);
        eprintln!("TLS fixture: checking hostname rejection");
        let mismatch = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .resolve("wrong-name.invalid", address)
            .build()
            .unwrap();
        let error = runtime
            .block_on(async {
                mismatch
                    .get(format!("https://wrong-name.invalid:{}/", address.port()))
                    .send()
                    .await
            })
            .unwrap_err();
        assert!(describe(&error).contains("证书"), "{}", describe(&error));
    }
}
