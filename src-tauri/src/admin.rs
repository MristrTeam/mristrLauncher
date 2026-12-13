//! EML AdminTool services ported from EML-Lib and the Electron handlers.
//!
//! Integration contract (commands are exposed to Tauri when `desktop` is enabled):
//! `news_get_news`, `news_get_categories`, `background_get`, `maintenance_get`,
//! `profiles_get`, `profiles_get_protected`, `profiles_auth`,
//! `bootstraps_check`, `bootstraps_download`, `bootstraps_install`,
//! `crashreports_send`, `stats_initialize`,
//! `stats_record`, and `stats_record_login`.
//!
//! The legacy renderer event names are `bootstraps:download_progress`,
//! `bootstraps:download_end`, `bootstraps:error`, and
//! `crashreports:detected`. This isolated module does not emit window events:
//! the Tauri host should forward download results/errors and emit
//! `crashreports:detected` from its game-process callback. The host must call
//! `crashreports_send` only after user consent.
//!
//! Bootstrap download requires a writable destination directory; install
//! requires the downloaded Linux AppImage and the actual installed executable
//! path. The current process must exit after a successful replacement. Linux
//! `sha512sum` (Linux) or `shasum -a 512` (macOS) is required to verify
//! Electron's `sha512` manifest field.
//! Other installer formats/platforms deliberately return an error rather
//! than reporting a no-op as a successful installation. Stats and crash
//! reports use the AdminTool handshake endpoints and keep their short-lived
//! bearer tokens in process memory. Network access is required for all
//! AdminTool operations.

use crate::{Account, AccountMeta};
use base64::{engine::general_purpose, Engine as _};
use reqwest::{header, Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const ADMINTOOL_URL: &str = "https://eml.mristr.fun";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

static HTTP: OnceLock<Client> = OnceLock::new();
static PROFILE_TOKENS: OnceLock<Mutex<std::collections::HashMap<String, String>>> = OnceLock::new();
static VERIFIED_BOOTSTRAPS: OnceLock<Mutex<std::collections::HashMap<PathBuf, Vec<u8>>>> =
    OnceLock::new();
static STATS_TOKEN: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static CRASH_TOKEN: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static STATS_INITIALIZED: OnceLock<Mutex<bool>> = OnceLock::new();

fn client() -> &'static Client {
    HTTP.get_or_init(Client::new)
}

fn token_map() -> &'static Mutex<std::collections::HashMap<String, String>> {
    PROFILE_TOKENS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn api_url(path: &[&str]) -> Result<Url, String> {
    let mut url = Url::parse(&format!("{ADMINTOOL_URL}/api/"))
        .map_err(|error| format!("Invalid AdminTool URL: {error}"))?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| "AdminTool URL cannot accept path segments".to_owned())?;
        segments.pop_if_empty();
        for segment in path {
            segments.push(segment);
        }
    }
    Ok(url)
}

async fn get_json(path: &[&str]) -> Result<Value, String> {
    let url = api_url(path)?;
    let response = client()
        .get(url)
        .send()
        .await
        .map_err(|error| format!("AdminTool request failed: {error}"))?;
    response_json(response, "AdminTool request").await
}

async fn response_json(response: reqwest::Response, context: &str) -> Result<Value, String> {
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "{context} returned HTTP {status}: {}",
            bounded_text(&body, 500)
        ));
    }
    response
        .json()
        .await
        .map_err(|error| format!("{context} returned invalid JSON: {error}"))
}

fn bounded_text(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

/// Return all AdminTool news entries.
pub async fn news_get_news() -> Result<Vec<Value>, String> {
    let response = get_json(&["news"]).await?;
    Ok(response
        .get("news")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

/// Return the AdminTool news categories.
pub async fn news_get_categories() -> Result<Vec<Value>, String> {
    let response = get_json(&["news", "categories"]).await?;
    Ok(response
        .get("categories")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

/// Return the current AdminTool background, or `None` if it is unset.
pub async fn background_get() -> Result<Option<Value>, String> {
    let response = get_json(&["background"]).await?;
    Ok((!response.is_null()).then_some(response))
}

/// Return maintenance only while its configured interval is active.
pub async fn maintenance_get() -> Result<Option<Value>, String> {
    maintenance_get_for_account(None).await
}

/// Variant for hosts that want to use an account's maintenance bypass.
pub async fn maintenance_get_for_account(
    account: Option<Account>,
) -> Result<Option<Value>, String> {
    let mut request = client().get(api_url(&["maintenance"])?);
    if let Some(account) = account {
        request = request.header("pseudo", account.name);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("Failed to fetch maintenance status: {error}"))?;
    let data = response_json(response, "Maintenance request").await?;
    Ok(maintenance_is_active(&data).then_some(data))
}

fn maintenance_is_active(data: &Value) -> bool {
    let Some(start) = data.get("startTime").and_then(Value::as_str) else {
        return false;
    };
    let Ok(start) =
        time::OffsetDateTime::parse(start, &time::format_description::well_known::Rfc3339)
    else {
        return false;
    };
    let now = time::OffsetDateTime::now_utc();
    if start > now {
        return false;
    }
    data.get("endTime")
        .and_then(Value::as_str)
        .and_then(|end| {
            time::OffsetDateTime::parse(end, &time::format_description::well_known::Rfc3339).ok()
        })
        .map_or(true, |end| end >= now)
}

/// Fetch profiles visible to the account.
pub async fn profiles_get(account: Account) -> Result<Vec<Value>, String> {
    get_profiles(account, None).await
}

/// Fetch profiles with the in-memory token returned by `profiles_auth`.
pub async fn profiles_get_protected(account: Account, slug: String) -> Result<Vec<Value>, String> {
    get_profiles(account, Some(slug)).await
}

async fn get_profiles(account: Account, slug: Option<String>) -> Result<Vec<Value>, String> {
    let mut request = client()
        .get(api_url(&["profiles"])?)
        .header("pseudo", account.name);
    if let Some(slug) = slug {
        let token = token_map()
            .lock()
            .map_err(|_| "Protected profile token storage is unavailable".to_owned())?
            .get(&slug)
            .cloned()
            .ok_or_else(|| format!("No authentication token found for profile slug: {slug}"))?;
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("Failed to fetch profiles: {error}"))?;
    let status = response.status();
    let payload = response_json(response, "Profile request").await?;
    if payload.get("success").and_then(Value::as_bool) == Some(false) {
        return Err(payload
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Profile request failed")
            .to_owned());
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err("Too many requests fetching profiles; try again later.".into());
    }
    let mut profiles = payload
        .get("profiles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    sort_profiles(&mut profiles);
    Ok(profiles)
}

fn sort_profiles(profiles: &mut [Value]) {
    profiles.sort_by_key(|profile| {
        !profile
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
}

/// Authenticate to a protected profile; its bearer token is retained in process memory.
pub async fn profiles_auth(slug: String, password: String) -> Result<Value, String> {
    let mut url = api_url(&["profiles"])?;
    url.path_segments_mut()
        .map_err(|_| "Invalid profile authentication URL".to_owned())?
        .push(&slug)
        .push("auth");
    let credentials = general_purpose::STANDARD.encode(format!("{slug}:{password}"));
    let response = client()
        .post(url)
        .header(header::AUTHORIZATION, format!("Basic {credentials}"))
        .send()
        .await
        .map_err(|error| format!("Profile authentication request failed: {error}"))?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err("Too many requests. Please try again later.".into());
    }
    let payload = response_json(response, "Profile authentication").await?;
    if payload.get("success").and_then(Value::as_bool) != Some(true) {
        return Err(payload
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Profile authentication failed.")
            .to_owned());
    }
    let token = payload
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "Profile authentication succeeded without a token".to_owned())?
        .to_owned();
    token_map()
        .lock()
        .map_err(|_| "Protected profile token storage is unavailable".to_owned())?
        .insert(slug.clone(), token.clone());
    Ok(json!({ "success": true, "token": token, "slug": slug }))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapInfo {
    pub update_available: bool,
    pub current_version: String,
    pub latest_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_info: Option<BootstrapReleaseInfo>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapReleaseInfo {
    pub release_name: Option<String>,
    pub release_notes: Option<String>,
    pub release_date: String,
}

#[derive(Clone, Debug, PartialEq)]
struct UpdateManifest {
    version: String,
    artifact: String,
    sha512: Vec<u8>,
    release_name: Option<String>,
    release_notes: Option<String>,
    release_date: Option<String>,
}

fn bootstrap_platform() -> Result<(&'static str, &'static str), String> {
    match std::env::consts::OS {
        "linux" => Ok(("lin", "latest-linux.yml")),
        "macos" => Ok(("mac", "latest-mac.yml")),
        "windows" => Ok(("win", "latest.yml")),
        other => Err(format!("Bootstrap updates are not supported on {other}.")),
    }
}

fn bootstrap_base_url() -> Result<Url, String> {
    let (platform, _) = bootstrap_platform()?;
    Url::parse(&format!("{ADMINTOOL_URL}/files/bootstraps/{platform}/"))
        .map_err(|error| format!("Invalid bootstrap URL: {error}"))
}

async fn fetch_update_manifest() -> Result<UpdateManifest, String> {
    let (_, manifest_name) = bootstrap_platform()?;
    let base = bootstrap_base_url()?;
    let url = base
        .join(manifest_name)
        .map_err(|error| format!("Invalid bootstrap manifest URL: {error}"))?;
    let response = client()
        .get(url)
        .send()
        .await
        .map_err(|error| format!("Failed to fetch bootstrap manifest: {error}"))?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "Bootstrap manifest returned HTTP {status}: {}",
            bounded_text(&body, 500)
        ));
    }
    let text = response
        .text()
        .await
        .map_err(|error| format!("Failed to read bootstrap manifest: {error}"))?;
    parse_update_manifest(&text)
}

/// Parse the fields used from the Electron generic-provider YAML manifest.
fn parse_update_manifest(text: &str) -> Result<UpdateManifest, String> {
    let mut version = None;
    let mut artifact = None;
    let mut checksum = None;
    let mut release_name = None;
    let mut release_notes = None;
    let mut release_date = None;
    let mut in_notes_block = false;
    let mut notes = Vec::new();
    let mut in_files = false;
    let mut artifact_count = 0usize;

    for line in text.lines() {
        let trimmed = line.trim();
        if in_notes_block {
            if line.chars().next().is_some_and(char::is_whitespace) {
                notes.push(trimmed);
                continue;
            }
            release_notes = Some(notes.join("\n").trim().to_owned());
            in_notes_block = false;
        }
        if trimmed == "files:" {
            in_files = true;
            continue;
        }
        if in_files && (trimmed.starts_with("- url:") || trimmed.starts_with("url:")) {
            artifact_count += 1;
            if artifact_count > 1 {
                return Err("Bootstrap manifest contains multiple platform artifacts; this port requires a single matching artifact.".into());
            }
            artifact = Some(unquote(trimmed.split_once(':').unwrap().1.trim()));
            continue;
        }
        if in_files && (trimmed.starts_with("sha512:") || trimmed.starts_with("- sha512:")) {
            if checksum.is_none() {
                checksum = Some(unquote(trimmed.split_once(':').unwrap().1.trim()));
            }
            continue;
        }
        if line.chars().next().is_some_and(char::is_whitespace) {
            continue;
        }
        in_files = false;
        let Some((key, raw_value)) = trimmed.split_once(':') else {
            continue;
        };
        let raw_value = raw_value.trim();
        match key {
            "version" => version = Some(unquote(raw_value)),
            "path" if artifact.is_none() => artifact = Some(unquote(raw_value)),
            "sha512" if checksum.is_none() => checksum = Some(unquote(raw_value)),
            "releaseName" => release_name = nonempty(unquote(raw_value)),
            "releaseDate" => release_date = nonempty(unquote(raw_value)),
            "releaseNotes" if raw_value.starts_with('|') || raw_value.starts_with('>') => {
                in_notes_block = true
            }
            "releaseNotes" => release_notes = nonempty(unquote(raw_value)),
            _ => {}
        }
    }
    if in_notes_block {
        release_notes = Some(notes.join("\n").trim().to_owned());
    }
    if artifact_count > 1 {
        return Err("Bootstrap manifest contains multiple platform artifacts; this port requires a single matching artifact.".into());
    }

    let version = version
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Bootstrap manifest does not specify a version".to_owned())?;
    let artifact = artifact
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Bootstrap manifest does not specify an update artifact".to_owned())?;
    let checksum = checksum
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Bootstrap manifest does not specify a SHA-512 checksum".to_owned())?;
    let sha512 = general_purpose::STANDARD
        .decode(checksum)
        .map_err(|error| format!("Bootstrap manifest has an invalid SHA-512 checksum: {error}"))?;
    if sha512.len() != 64 {
        return Err("Bootstrap manifest SHA-512 checksum must be 64 bytes".into());
    }
    Ok(UpdateManifest {
        version,
        artifact,
        sha512,
        release_name,
        release_notes,
        release_date,
    })
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2 {
        let first = value.as_bytes()[0] as char;
        let last = value.as_bytes()[value.len() - 1] as char;
        if (first == '\'' && last == '\'') || (first == '"' && last == '"') {
            return value[1..value.len() - 1].to_owned();
        }
    }
    value.to_owned()
}

fn nonempty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

async fn checked_manifest() -> Result<(BootstrapInfo, UpdateManifest), String> {
    let manifest = fetch_update_manifest().await?;
    let update_available = manifest.version != CURRENT_VERSION;
    let update_info = if update_available {
        manifest
            .release_date
            .as_ref()
            .map(|date| BootstrapReleaseInfo {
                release_name: manifest.release_name.clone(),
                release_notes: manifest.release_notes.clone(),
                release_date: date.clone(),
            })
    } else {
        None
    };
    Ok((
        BootstrapInfo {
            update_available,
            current_version: CURRENT_VERSION.into(),
            latest_version: manifest.version.clone(),
            update_info,
        },
        manifest,
    ))
}

/// Check the current platform's AdminTool bootstrap manifest.
pub async fn bootstraps_check() -> Result<BootstrapInfo, String> {
    checked_manifest().await.map(|(info, _)| info)
}

/// Download and checksum-verify the latest bootstrap artifact into `destination_dir`.
pub async fn bootstraps_download(destination_dir: PathBuf) -> Result<String, String> {
    let (info, manifest) = checked_manifest().await?;
    if !info.update_available {
        return Err(format!(
            "No bootstrap update is available; current version is {}.",
            info.current_version
        ));
    }
    let base = bootstrap_base_url()?;
    let artifact_url = base
        .join(&manifest.artifact)
        .map_err(|error| format!("Invalid bootstrap artifact URL: {error}"))?;
    if artifact_url.scheme() != "https"
        || artifact_url.origin() != base.origin()
        || !artifact_url.path().starts_with(base.path())
    {
        return Err("Bootstrap artifact must use HTTPS and the AdminTool host.".into());
    }
    let filename = artifact_url
        .path_segments()
        .and_then(Iterator::last)
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .map(str::to_owned)
        .ok_or_else(|| "Bootstrap artifact URL has no safe filename".to_owned())?;
    let response = client()
        .get(artifact_url)
        .send()
        .await
        .map_err(|error| format!("Failed to download bootstrap update: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Bootstrap download returned HTTP {}",
            response.status()
        ));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("Failed to read bootstrap update: {error}"))?;
    let actual_hash = system_sha512(bytes.as_ref())?;
    if actual_hash != manifest.sha512 {
        return Err("Downloaded bootstrap SHA-512 checksum does not match the manifest.".into());
    }
    fs::create_dir_all(&destination_dir).map_err(|error| {
        format!(
            "Could not create bootstrap download directory {}: {error}",
            destination_dir.display()
        )
    })?;
    let destination = destination_dir.join(filename);
    fs::write(&destination, &bytes).map_err(|error| {
        format!(
            "Could not save bootstrap update to {}: {error}",
            destination.display()
        )
    })?;
    let canonical = fs::canonicalize(&destination)
        .map_err(|error| format!("Could not verify saved bootstrap path: {error}"))?;
    VERIFIED_BOOTSTRAPS
        .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
        .lock()
        .map_err(|_| "Verified bootstrap state is unavailable".to_owned())?
        .insert(canonical, manifest.sha512.clone());
    Ok(destination.to_string_lossy().into_owned())
}

fn system_sha512(bytes: &[u8]) -> Result<Vec<u8>, String> {
    #[cfg(target_os = "linux")]
    {
        return system_sha512_with_command(bytes, Command::new("sha512sum"));
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("shasum");
        command.arg("-a").arg("512");
        return system_sha512_with_command(bytes, command);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = bytes;
        Err("Bootstrap checksum verification requires sha512sum (Linux) or shasum (macOS).".into())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn system_sha512_with_command(bytes: &[u8], mut command: Command) -> Result<Vec<u8>, String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Could not start the SHA-512 verifier: {error}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| "SHA-512 verifier stdin is unavailable".to_owned())?
        .write_all(bytes)
        .map_err(|error| format!("Could not pass update to SHA-512 verifier: {error}"))?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("SHA-512 verification failed: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "SHA-512 verifier failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let hex = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .ok_or_else(|| "SHA-512 verifier returned no digest".to_owned())?
        .to_owned();
    decode_hex(&hex)
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, String> {
    if hex.len() != 128 {
        return Err("SHA-512 verifier returned a malformed digest".into());
    }
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let pair = std::str::from_utf8(pair)
                .map_err(|error| format!("Invalid SHA-512 digest: {error}"))?;
            u8::from_str_radix(pair, 16).map_err(|error| format!("Invalid SHA-512 digest: {error}"))
        })
        .collect()
}

/// Atomically replace a Linux AppImage executable with the verified download.
pub fn bootstraps_install(downloaded_path: String, install_path: String) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("Bootstrap installation is implemented only for Linux AppImage builds.".into());
    }
    let downloaded = PathBuf::from(downloaded_path);
    let installed = PathBuf::from(install_path);
    if !downloaded.is_file() {
        return Err(format!(
            "Downloaded bootstrap artifact does not exist: {}",
            downloaded.display()
        ));
    }
    if !downloaded
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("appimage"))
    {
        return Err("Bootstrap installation supports only Linux .AppImage artifacts.".into());
    }
    if !installed.is_file() {
        return Err(format!(
            "Installed launcher executable does not exist: {}",
            installed.display()
        ));
    }
    let downloaded_canonical = fs::canonicalize(&downloaded)
        .map_err(|error| format!("Could not verify downloaded update path: {error}"))?;
    let installed_canonical = fs::canonicalize(&installed)
        .map_err(|error| format!("Could not verify installed executable path: {error}"))?;
    let running_path = if let Some(appimage) = std::env::var_os("APPIMAGE") {
        PathBuf::from(appimage)
    } else {
        std::env::current_exe().map_err(|error| {
            format!("Could not determine the running launcher executable: {error}")
        })?
    };
    let running_executable = fs::canonicalize(running_path)
        .map_err(|error| format!("Could not determine the running launcher executable: {error}"))?;
    if installed_canonical != running_executable {
        return Err("Install target must be the currently running launcher executable.".into());
    }
    if downloaded_canonical == installed_canonical {
        return Err("Downloaded update and installed executable refer to the same file.".into());
    }
    let expected_hash = VERIFIED_BOOTSTRAPS
        .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
        .lock()
        .map_err(|_| "Verified bootstrap state is unavailable".to_owned())?
        .get(&downloaded_canonical)
        .cloned()
        .ok_or_else(|| {
            "Install requires an update downloaded and checksum-verified in this process."
                .to_owned()
        })?;
    if system_sha512(
        &fs::read(&downloaded)
            .map_err(|error| format!("Could not read the verified update artifact: {error}"))?,
    )? != expected_hash
    {
        return Err("Downloaded update changed after checksum verification.".into());
    }
    let mut magic = [0u8; 4];
    use std::io::Read;
    fs::File::open(&downloaded)
        .and_then(|mut file| file.read_exact(&mut magic))
        .map_err(|error| format!("Could not inspect downloaded AppImage: {error}"))?;
    if magic != *b"\x7fELF" {
        return Err("Downloaded update is not a Linux ELF executable/AppImage.".into());
    }
    let parent = installed
        .parent()
        .ok_or_else(|| "Installed executable has no parent directory.".to_owned())?;
    let filename = installed
        .file_name()
        .ok_or_else(|| "Installed executable has no filename.".to_owned())?;
    let replacement = parent.join(format!(
        ".{}.update-{}",
        filename.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| {
        fs::copy(&downloaded, &replacement)
            .map_err(|error| format!("Could not stage bootstrap replacement: {error}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&downloaded)
                .map_err(|error| format!("Could not read update permissions: {error}"))?
                .permissions()
                .mode();
            fs::set_permissions(&replacement, fs::Permissions::from_mode(mode))
                .map_err(|error| format!("Could not set replacement permissions: {error}"))?;
        }
        fs::rename(&replacement, &installed).map_err(|error| {
            format!(
                "Could not replace {} with the update; close the launcher and check directory permissions: {error}",
                installed.display()
            )
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&replacement);
    } else if let Ok(mut verified) = VERIFIED_BOOTSTRAPS
        .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
        .lock()
    {
        verified.remove(&downloaded_canonical);
    }
    result
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrashReportInput {
    pub consent: bool,
    pub exit_code: i32,
    pub date: String,
    pub java_path: String,
    pub logs_path: String,
    pub crash_reports_dir: String,
    pub launcher_logs: Vec<String>,
    pub launch_args: Vec<String>,
    pub account: Account,
    pub profile: Option<String>,
    pub minecraft_version: Option<String>,
    pub loader: Option<String>,
    pub loader_version: Option<String>,
    pub min_ram: Option<f64>,
    pub max_ram: Option<f64>,
}

/// Send a consented, sanitized crash report. The host owns crash-detection IDs and dismissal.
pub async fn crashreports_send(input: CrashReportInput) -> Result<Value, String> {
    if !input.consent {
        return Err("Crash report was not sent because user consent was not provided.".into());
    }
    let latest_log = fs::read_to_string(&input.logs_path)
        .unwrap_or_else(|_| "File latest.log not found or inaccessible.".into());
    let crash_report_log = most_recent_crash_log(Path::new(&input.crash_reports_dir));
    let java = java_info(&input.java_path);
    let sensitive = vec![
        (input.account.name.clone(), "<PSEUDO>"),
        (input.account.uuid.clone(), "<UUID>"),
        (input.account.access_token.clone(), "<TOKEN>"),
        (input.account.client_token.clone(), "<TOKEN>"),
        (
            std::env::var("HOME")
                .ok()
                .and_then(|home| {
                    PathBuf::from(home)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_default(),
            "<USER>",
        ),
        (std::env::var("USER").unwrap_or_default(), "<USER>"),
    ];
    let args = redact_launch_args(&input.launch_args);
    let logs = format!(
        "=== LAUNCHER LOGS ===\n{}\n\n=== LAUNCH ARGUMENTS ===\n{}\n\n=== CRASH REPORT LOG ===\n{}\n\n=== LATEST LOG ===\n{}\n",
        sanitize_text(&input.launcher_logs.join("\n"), &sensitive),
        sanitize_text(&args, &sensitive),
        sanitize_text(&crash_report_log, &sensitive),
        sanitize_text(&latest_log, &sensitive),
    );
    let compressed = gzip_stored(logs.as_bytes());
    let log_data = general_purpose::STANDARD.encode(compressed);
    let metadata = json!({
        "date": input.date,
        "os": system_os_code(),
        "arch": std::env::consts::ARCH,
        "javaVersion": java.0,
        "javaArch": java.1,
        "profile": input.profile.unwrap_or_default(),
        "version": input.minecraft_version.unwrap_or_else(|| "unknown".into()),
        "loader": input.loader.unwrap_or_else(|| "vanilla".into()),
        "loaderVersion": input.loader_version.unwrap_or_default(),
        "authType": crash_auth_type(&input.account.meta),
        "minRam": input.min_ram,
        "maxRam": input.max_ram,
        "exitCode": input.exit_code
    });
    let token = get_bearer_token(&["crash-reports", "handshake"], &CRASH_TOKEN).await?;
    let response = client()
        .post(api_url(&["crash-reports"])?)
        .bearer_auth(token)
        .json(&json!({ "metadata": metadata, "logData": log_data }))
        .send()
        .await
        .map_err(|error| format!("Crash report transmission failed: {error}"))?;
    ensure_success(response, "Crash report transmission").await?;
    Ok(json!({ "success": true }))
}

fn most_recent_crash_log(directory: &Path) -> String {
    let mut files = match fs::read_dir(directory) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "txt"))
            .collect::<Vec<_>>(),
        Err(_) => return "No dedicated crash report file found.".into(),
    };
    files.sort();
    files
        .last()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_else(|| "No dedicated crash report file found.".into())
}

fn java_info(java_path: &str) -> (String, String) {
    let output = Command::new(java_path).arg("-version").output();
    let Ok(output) = output else {
        return ("unknown".into(), "unknown".into());
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let version = text
        .split('"')
        .nth(1)
        .filter(|version| !version.is_empty())
        .unwrap_or("unknown")
        .to_owned();
    let arch = if text.contains("64-Bit") {
        "64-bit"
    } else if text.is_empty() {
        "unknown"
    } else {
        "32-bit"
    };
    (version, arch.into())
}

fn redact_launch_args(args: &[String]) -> String {
    let mut output = args.to_vec();
    for key in ["--accessToken", "--uuid", "--clientId"] {
        for index in 0..output.len().saturating_sub(1) {
            if output[index] == key {
                output[index + 1] = "<TOKEN>".into();
            }
        }
    }
    output.join(" ")
}

fn sanitize_text(text: &str, sensitive: &[(String, &str)]) -> String {
    let mut cleaned = text.to_owned();
    let mut values = sensitive
        .iter()
        .filter(|(value, _)| value.chars().count() > 1)
        .cloned()
        .collect::<Vec<_>>();
    values.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    for (value, replacement) in values {
        cleaned = replace_ascii_case_insensitive(&cleaned, &value, replacement);
    }
    cleaned = redact_ipv4(&cleaned);
    redact_jwts(&cleaned)
}

fn replace_ascii_case_insensitive(text: &str, target: &str, replacement: &str) -> String {
    if target.is_empty() {
        return text.to_owned();
    }
    let lower = text.to_ascii_lowercase();
    let needle = target.to_ascii_lowercase();
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(relative) = lower[cursor..].find(&needle) {
        let start = cursor + relative;
        output.push_str(&text[cursor..start]);
        output.push_str(replacement);
        cursor = start + target.len();
    }
    output.push_str(&text[cursor..]);
    output
}

fn redact_ipv4(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_digit()
            && (index == 0 || !bytes[index - 1].is_ascii_digit() && bytes[index - 1] != b'.')
        {
            let start = index;
            let mut cursor = index;
            let mut parts = 0;
            let mut valid = true;
            while parts < 4 {
                let part_start = cursor;
                while cursor < bytes.len()
                    && bytes[cursor].is_ascii_digit()
                    && cursor - part_start < 4
                {
                    cursor += 1;
                }
                if cursor == part_start || cursor - part_start > 3 {
                    valid = false;
                    break;
                }
                if parts < 3 {
                    if bytes.get(cursor) != Some(&b'.') {
                        valid = false;
                        break;
                    }
                    cursor += 1;
                }
                parts += 1;
            }
            if valid
                && (cursor == bytes.len()
                    || !bytes[cursor].is_ascii_digit() && bytes[cursor] != b'.')
            {
                output.push_str(&text[index..start]);
                output.push_str("<IP>");
                index = cursor;
                continue;
            }
        }
        let character = text[index..]
            .chars()
            .next()
            .expect("index is at a character boundary");
        output.push(character);
        index += character.len_utf8();
    }
    output
}

fn redact_jwts(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(relative) = text[cursor..].find("eyJ") {
        let start = cursor + relative;
        output.push_str(&text[cursor..start]);
        let end = text[start..]
            .find(char::is_whitespace)
            .map(|offset| start + offset)
            .unwrap_or(text.len());
        let candidate = text[start..end].trim_matches(|character: char| {
            matches!(character, '"' | '\'' | ',' | ')' | ']' | '}')
        });
        if candidate.split('.').count() == 3
            && candidate
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            output.push_str("<JWT>");
            cursor = start + candidate.len();
        } else {
            output.push_str("eyJ");
            cursor = start + 3;
        }
    }
    output.push_str(&text[cursor..]);
    output
}

fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let mut output = vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0, 0xff];
    let chunks = data.chunks(65_535);
    let count = chunks.len();
    if count == 0 {
        output.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    } else {
        for (index, chunk) in data.chunks(65_535).enumerate() {
            output.push(u8::from(index + 1 == count));
            let len = chunk.len() as u16;
            output.extend_from_slice(&len.to_le_bytes());
            output.extend_from_slice(&(!len).to_le_bytes());
            output.extend_from_slice(chunk);
        }
    }
    output.extend_from_slice(&crc32(data).to_le_bytes());
    output.extend_from_slice(&(data.len() as u32).to_le_bytes());
    output
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

fn system_os_code() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win",
        "macos" => "mac",
        "linux" => "lin",
        _ => "unknown",
    }
}

/// Initialize anonymous STARTUP statistics for this launcher version.
pub async fn stats_initialize(version: Option<String>) -> Result<(), String> {
    let version = version.unwrap_or_else(|| CURRENT_VERSION.into());
    {
        let initialized = STATS_INITIALIZED
            .get_or_init(|| Mutex::new(false))
            .lock()
            .map_err(|_| "Statistics state is unavailable".to_owned())?;
        if *initialized {
            return Ok(());
        }
    }
    send_stat(
        "startup",
        &json!({
            "os": system_os_code(),
            "arch": std::env::consts::ARCH,
            "current": version
        }),
    )
    .await?;
    {
        let mut initialized = STATS_INITIALIZED
            .get_or_init(|| Mutex::new(false))
            .lock()
            .map_err(|_| "Statistics state is unavailable".to_owned())?;
        *initialized = true;
    }
    Ok(())
}

/// Record a supported anonymous AdminTool event (`login`, `launch`, or `bootstrap`).
pub async fn stats_record(event: String, data: Value) -> Result<(), String> {
    if !matches!(event.as_str(), "login" | "launch" | "bootstrap") {
        return Err(format!("Unsupported statistics event '{event}'."));
    }
    let is_initialized = {
        let initialized = STATS_INITIALIZED
            .get_or_init(|| Mutex::new(false))
            .lock()
            .map_err(|_| "Statistics state is unavailable".to_owned())?;
        *initialized
    };
    if !is_initialized {
        return Err("Statistics are not initialized; call stats_initialize first.".into());
    }
    send_stat(&event, &data).await
}

/// Record a login without sending account identifiers.
pub async fn stats_record_login(account: Account) -> Result<(), String> {
    stats_record("login".into(), login_stat_payload(&account.meta)).await
}

fn login_stat_payload(meta: &AccountMeta) -> Value {
    let account_type = match meta.account_type.as_str() {
        "msa" => "microsoft",
        "azuriom" => "azauth",
        "yggdrasil" => "yggdrasil",
        "crack" => "crack",
        _ => "unknown",
    };
    json!({ "type": account_type })
}

fn crash_auth_type(meta: &AccountMeta) -> &'static str {
    match meta.account_type.as_str() {
        "msa" => "msa",
        "azuriom" => "azuriom",
        "yggdrasil" => "yggdrasil",
        "crack" => "crack",
        _ => "crack",
    }
}

async fn send_stat(event: &str, data: &Value) -> Result<(), String> {
    let token = get_bearer_token(&["stats", "handshake"], &STATS_TOKEN).await?;
    let response = client()
        .post(api_url(&["stats", event])?)
        .bearer_auth(token)
        .json(data)
        .send()
        .await
        .map_err(|error| format!("Failed to send {event} statistics: {error}"))?;
    ensure_success(response, &format!("Statistics {event} request")).await
}

async fn get_bearer_token(
    path: &[&str],
    store: &'static OnceLock<Mutex<Option<String>>>,
) -> Result<String, String> {
    if let Some(token) = store
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| "AdminTool token storage is unavailable".to_owned())?
        .clone()
        .filter(|token| jwt_has_time_left(token))
    {
        return Ok(token);
    }
    let response = client()
        .get(api_url(path)?)
        .send()
        .await
        .map_err(|error| format!("AdminTool token handshake failed: {error}"))?;
    let payload = response_json(response, "AdminTool token handshake").await?;
    let token = payload
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "AdminTool token handshake returned no token".to_owned())?
        .to_owned();
    *store
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| "AdminTool token storage is unavailable".to_owned())? = Some(token.clone());
    Ok(token)
}

fn jwt_has_time_left(token: &str) -> bool {
    let Some(payload) = token.split('.').nth(1) else {
        return false;
    };
    let decoded = general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| general_purpose::URL_SAFE.decode(payload));
    let Ok(decoded) = decoded else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&decoded) else {
        return false;
    };
    value
        .get("exp")
        .and_then(Value::as_i64)
        .is_some_and(|expiry| expiry > unix_now().saturating_add(10))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

async fn ensure_success(response: reqwest::Response, context: &str) -> Result<(), String> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let body = response.text().await.unwrap_or_default();
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(format!("{context} was rate limited; try again later."));
    }
    Err(format!(
        "{context} returned HTTP {status}: {}",
        bounded_text(&body, 500)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_electron_update_yaml_and_rejects_missing_integrity_data() {
        let digest = [7u8; 64];
        let yaml = format!(
            "version: 2.4.0\nfiles:\n  - url: launcher.AppImage\n    sha512: {}\npath: launcher.AppImage\nreleaseName: Stable\nreleaseNotes: |\n  fixes\n  and polish\nreleaseDate: '2026-01-02T03:04:05.000Z'\n",
            general_purpose::STANDARD.encode(digest)
        );
        let parsed = parse_update_manifest(&yaml).expect("valid manifest");
        assert_eq!(parsed.version, "2.4.0");
        assert_eq!(parsed.artifact, "launcher.AppImage");
        assert_eq!(parsed.sha512, digest);
        assert_eq!(parsed.release_notes.as_deref(), Some("fixes\nand polish"));

        assert!(
            parse_update_manifest("version: 2.4.0\npath: launcher.AppImage\n")
                .unwrap_err()
                .contains("SHA-512")
        );
    }

    #[test]
    fn maintenance_requires_started_and_not_expired_window() {
        assert!(maintenance_is_active(&json!({
            "startTime": "2020-01-01T00:00:00Z",
            "endTime": "2999-01-01T00:00:00Z"
        })));
        assert!(!maintenance_is_active(&json!({
            "startTime": "2999-01-01T00:00:00Z"
        })));
        assert!(!maintenance_is_active(&json!({})));
    }

    #[test]
    fn profile_sorting_puts_defaults_first_and_crash_sanitizer_masks_secrets() {
        let mut profiles = vec![
            json!({ "name": "custom", "isDefault": false }),
            json!({ "name": "default", "isDefault": true }),
        ];
        sort_profiles(&mut profiles);
        assert_eq!(profiles[0]["name"], "default");

        let cleaned = sanitize_text(
            "User Alice uuid-123 token-secret at 192.168.1.12 eyJhbGci.eyJzdWI.sig",
            &[
                ("Alice".into(), "<PSEUDO>"),
                ("uuid-123".into(), "<UUID>"),
                ("token-secret".into(), "<TOKEN>"),
            ],
        );
        assert!(cleaned.contains("<PSEUDO>"));
        assert!(cleaned.contains("<UUID>"));
        assert!(cleaned.contains("<TOKEN>"));
        assert!(cleaned.contains("<IP>"));
        assert!(cleaned.contains("<JWT>"));
    }

    #[test]
    fn login_statistics_never_include_account_identifiers() {
        let payload = login_stat_payload(&AccountMeta {
            online: true,
            account_type: "msa".into(),
            url: None,
        });
        assert_eq!(payload, json!({ "type": "microsoft" }));
    }

    #[test]
    fn stored_gzip_stream_has_valid_header_checksum_and_size() {
        let input = b"AdminTool crash log";
        let gzip = gzip_stored(input);
        assert_eq!(&gzip[..3], &[0x1f, 0x8b, 0x08]);
        assert_eq!(
            u32::from_le_bytes(gzip[gzip.len() - 4..].try_into().unwrap()),
            input.len() as u32
        );
        assert_eq!(
            u32::from_le_bytes(gzip[gzip.len() - 8..gzip.len() - 4].try_into().unwrap()),
            crc32(input)
        );
    }
}
