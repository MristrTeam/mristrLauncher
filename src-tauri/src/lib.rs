use serde::{Deserialize, Serialize};

pub mod admin;
pub mod auth;
pub mod skins;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub name: String,
    pub uuid: String,
    pub access_token: String,
    pub client_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_properties: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xbox: Option<XboxProfile>,
    pub meta: AccountMeta,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct XboxProfile {
    pub xuid: String,
    pub gamertag: String,
    pub age_group: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountMeta {
    pub online: bool,
    #[serde(rename = "type")]
    pub account_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
#[serde(rename_all = "camelCase")]
pub struct GameSettings {
    pub java: String,
    pub memory: MemorySettings,
    pub resolution: ResolutionSettings,
    pub launcher_action: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct MemorySettings {
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct ResolutionSettings {
    pub width: u32,
    pub height: u32,
    pub fullscreen: bool,
}

impl Default for GameSettings {
    fn default() -> Self {
        Self {
            java: "bundled".into(),
            memory: MemorySettings { min: 1.0, max: 4.0 },
            resolution: ResolutionSettings {
                width: 1280,
                height: 720,
                fullscreen: false,
            },
            launcher_action: "close".into(),
        }
    }
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self { min: 1.0, max: 4.0 }
    }
}

impl Default for ResolutionSettings {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fullscreen: false,
        }
    }
}

impl GameSettings {
    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !self.memory.min.is_finite()
            || !self.memory.max.is_finite()
            || self.memory.min < 0.5
            || self.memory.max < self.memory.min
            || self.memory.max > 128.0
        {
            return Err("Invalid memory limits".into());
        }
        if !(320..=16384).contains(&self.resolution.width)
            || !(240..=16384).contains(&self.resolution.height)
        {
            return Err("Invalid display resolution".into());
        }
        if !matches!(self.launcher_action.as_str(), "close" | "keep" | "hide") {
            return Err("Invalid launcher action".into());
        }
        if self.java != "bundled" && self.java != "system" && self.java.trim().is_empty() {
            return Err("Java path cannot be empty".into());
        }
        Ok(())
    }
}

pub fn offline_account(username: &str) -> Result<Account, String> {
    if !(3..=16).contains(&username.len())
        || !username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err("Invalid username".into());
    }

    let digest = md5::compute(format!("OfflinePlayer:{username}"));
    let mut bytes = digest.0;
    bytes[6] = (bytes[6] & 0x0f) | 0x30;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let uuid = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    );

    Ok(Account {
        name: username.to_owned(),
        uuid: uuid.clone(),
        access_token: uuid.clone(),
        client_token: uuid,
        refresh_token: None,
        user_properties: None,
        xbox: None,
        meta: AccountMeta {
            online: false,
            account_type: "crack".into(),
            url: None,
        },
    })
}

#[cfg(feature = "desktop")]
mod desktop {
    use super::*;
    use serde_json::{json, Value};
    use std::{
        fs, io,
        path::PathBuf,
        sync::{Mutex, OnceLock},
        time::Duration,
    };
    use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        time::timeout,
    };

    static BOOTSTRAP_DOWNLOAD: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

    fn config_path(app: &AppHandle, name: &str) -> Result<PathBuf, String> {
        let directory = app
            .path()
            .app_config_dir()
            .map_err(|error| error.to_string())?;
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        Ok(directory.join(name))
    }

    fn save_json(path: &PathBuf, value: &impl Serialize) -> Result<(), String> {
        let contents = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
        fs::write(path, contents).map_err(|error| error.to_string())
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct AuthResponse {
        success: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        account: Option<Account>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    }

    #[tauri::command]
    pub fn settings_get(app: AppHandle) -> Result<GameSettings, String> {
        let path = config_path(&app, "settings.json")?;
        if !path.exists() {
            let settings = GameSettings::default();
            save_json(&path, &settings)?;
            return Ok(settings);
        }
        let text = fs::read_to_string(path).map_err(|error| error.to_string())?;
        let mut settings: GameSettings = serde_json::from_str(&text)
            .map_err(|error| format!("Invalid settings file: {error}"))?;
        settings.validate()?;
        Ok(settings)
    }

    #[tauri::command]
    pub fn settings_set(app: AppHandle, settings: GameSettings) -> Result<bool, String> {
        settings.validate()?;
        save_json(&config_path(&app, "settings.json")?, &settings)?;
        Ok(true)
    }

    #[tauri::command]
    pub async fn auth_login(app: AppHandle, username: String) -> AuthResponse {
        let account = match offline_account(username.trim()) {
            Ok(account) => account,
            Err(error) => {
                return AuthResponse {
                    success: false,
                    account: None,
                    error: Some(error),
                };
            }
        };
        let result = (|| {
            save_json(&config_path(&app, "session.json")?, &account)?;
            save_json(
                &config_path(&app, "config.json")?,
                &json!({ "username": account.name }),
            )
        })();
        match result {
            Ok(()) => {
                if let Err(error) = crate::admin::stats_record_login(account.clone()).await {
                    eprintln!("Could not record authentication statistics: {error}");
                }
                AuthResponse {
                    success: true,
                    account: Some(account),
                    error: None,
                }
            }
            Err(error) => AuthResponse {
                success: false,
                account: None,
                error: Some(error),
            },
        }
    }

    #[tauri::command]
    pub async fn auth_refresh(app: AppHandle) -> AuthResponse {
        let result = (|| -> Result<Option<Account>, String> {
            let config_file = config_path(&app, "config.json")?;
            if config_file.exists() {
                let config: Value = serde_json::from_slice(
                    &fs::read(config_file).map_err(|error| error.to_string())?,
                )
                .map_err(|error| error.to_string())?;
                if let Some(username) = config.get("username").and_then(Value::as_str) {
                    let account = offline_account(username)?;
                    save_json(&config_path(&app, "session.json")?, &account)?;
                    return Ok(Some(account));
                }
            }
            let session_path = config_path(&app, "session.json")?;
            if !session_path.exists() {
                return Ok(None);
            }
            let account: Account =
                serde_json::from_slice(&fs::read(session_path).map_err(|error| error.to_string())?)
                    .map_err(|error| error.to_string())?;
            if account.uuid.is_empty() {
                return Ok(None);
            }
            Ok(Some(account))
        })();
        match result {
            Ok(Some(account)) if account.meta.account_type != "crack" => {
                match auth_provider_refresh(app, account).await {
                    Ok(account) => AuthResponse {
                        success: true,
                        account: Some(account),
                        error: None,
                    },
                    Err(error) => AuthResponse {
                        success: false,
                        account: None,
                        error: Some(error),
                    },
                }
            }
            Ok(Some(account)) => AuthResponse {
                success: true,
                account: Some(account),
                error: None,
            },
            Ok(None) => AuthResponse {
                success: false,
                account: None,
                error: None,
            },
            Err(error) => AuthResponse {
                success: false,
                account: None,
                error: Some(error),
            },
        }
    }

    #[tauri::command]
    pub async fn auth_logout(app: AppHandle, account: Option<Account>) -> Result<bool, String> {
        if let Some(account) = account {
            if let Err(error) = provider_logout(&account).await {
                eprintln!("Remote logout failed; clearing the local session anyway: {error}");
            }
        }
        clear_session(&app)
    }

    fn clear_session(app: &AppHandle) -> Result<bool, String> {
        for filename in ["session.json", "config.json"] {
            let path = config_path(app, filename)?;
            if path.exists() {
                fs::remove_file(path).map_err(|error| error.to_string())?;
            }
        }
        Ok(true)
    }

    async fn provider_logout(account: &Account) -> Result<(), String> {
        let auth_account = crate::auth::AuthAccount {
            name: account.name.clone(),
            uuid: account.uuid.clone(),
            access_token: account.access_token.clone(),
            client_token: account.client_token.clone(),
            refresh_token: account.refresh_token.clone(),
            user_properties: account.user_properties.clone().unwrap_or(Value::Null),
            xbox: account.xbox.clone(),
            meta: crate::auth::AuthMeta {
                online: account.meta.online,
                account_type: account.meta.account_type.clone(),
                url: account.meta.url.clone(),
            },
        };
        match account.meta.account_type.as_str() {
            "msa" => {
                crate::auth::MicrosoftAuth::new(None)
                    .logout(&auth_account)
                    .await;
                Ok(())
            }
            "yggdrasil" => {
                let url = account
                    .meta
                    .url
                    .as_deref()
                    .ok_or("Yggdrasil account is missing its service URL")?;
                crate::auth::YggdrasilAuth::new(url)
                    .logout(&auth_account)
                    .await
                    .map_err(|error| error.to_string())
            }
            "azuriom" => {
                let url = account
                    .meta
                    .url
                    .as_deref()
                    .ok_or("AzAuth account is missing its service URL")?;
                crate::auth::AzAuth::new(url)
                    .logout(&auth_account)
                    .await
                    .map_err(|error| error.to_string())
            }
            "crack" => Ok(()),
            other => Err(format!("Unsupported account type for logout: {other}")),
        }
    }

    fn persist_provider_account(app: &AppHandle, account: &Account) -> Result<(), String> {
        save_json(&config_path(app, "session.json")?, account)?;
        if account.meta.account_type == "crack" {
            save_json(
                &config_path(app, "config.json")?,
                &json!({ "username": account.name }),
            )?;
        } else {
            let path = config_path(app, "config.json")?;
            if path.exists() {
                fs::remove_file(path).map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }

    fn emit_auth_failure(app: &AppHandle, error: &crate::auth::AuthError) {
        if let Err(emit_error) = app.emit(
            "auth_error",
            json!({ "code": error.code.as_str(), "message": error.message }),
        ) {
            eprintln!("Could not emit auth_error: {emit_error}");
        }
    }

    async fn persist_auth_success(
        app: &AppHandle,
        account: crate::auth::AuthAccount,
        record_login: bool,
    ) -> Result<Account, String> {
        let account = account.account();
        persist_provider_account(app, &account)?;
        app.emit("auth_success", &account)
            .map_err(|error| format!("Could not emit auth_success: {error}"))?;
        if record_login {
            if let Err(error) = crate::admin::stats_record_login(account.clone()).await {
                eprintln!("Could not record authentication statistics: {error}");
            }
        }
        Ok(account)
    }

    #[tauri::command]
    pub fn auth_microsoft_begin() -> String {
        crate::auth::MicrosoftAuth::new(None).authorization_url()
    }

    #[tauri::command]
    pub async fn auth_microsoft_complete(
        app: AppHandle,
        code: Option<String>,
    ) -> Result<Account, String> {
        match crate::auth::MicrosoftAuth::new(None)
            .authenticate_code(code.as_deref())
            .await
        {
            Ok(account) => persist_auth_success(&app, account, true).await,
            Err(error) => {
                emit_auth_failure(&app, &error);
                Err(error.to_string())
            }
        }
    }

    #[tauri::command]
    pub async fn auth_azuriom_login(
        app: AppHandle,
        url: String,
        username: String,
        password: String,
        two_fa_code: Option<String>,
    ) -> Result<Account, String> {
        match crate::auth::AzAuth::new(url)
            .authenticate(&username, &password, two_fa_code.as_deref())
            .await
        {
            Ok(account) => persist_auth_success(&app, account, true).await,
            Err(error) => {
                emit_auth_failure(&app, &error);
                Err(error.to_string())
            }
        }
    }

    #[tauri::command]
    pub async fn auth_yggdrasil_login(
        app: AppHandle,
        username: String,
        password: String,
    ) -> Result<Value, String> {
        match crate::auth::YggdrasilAuth::new(crate::auth::YGGDRASIL_AUTH_URL)
            .authenticate(&username, &password)
            .await
        {
            Ok(crate::auth::YggdrasilAuthResult::Account(account)) => {
                let account = persist_auth_success(&app, account, true).await?;
                Ok(json!({ "kind": "account", "account": account }))
            }
            Ok(crate::auth::YggdrasilAuthResult::ProfileSelection(profiles)) => {
                app.emit("auth_need_profile_selection", &profiles)
                    .map_err(|error| error.to_string())?;
                Ok(json!({ "kind": "profileSelection", "profiles": profiles }))
            }
            Err(error) => {
                emit_auth_failure(&app, &error);
                Err(error.to_string())
            }
        }
    }

    #[tauri::command]
    pub async fn auth_yggdrasil_select_profile(
        app: AppHandle,
        profiles: crate::auth::MultipleProfiles,
        profile_id: Option<String>,
        profile_name: Option<String>,
    ) -> Result<Account, String> {
        let mut profiles = profiles;
        profiles.url = crate::auth::YGGDRASIL_AUTH_URL.into();
        match crate::auth::YggdrasilAuth::new(crate::auth::YGGDRASIL_AUTH_URL).select_profile(
            &profiles,
            profile_id.as_deref(),
            profile_name.as_deref(),
        ) {
            Ok(account) => persist_auth_success(&app, account, true).await,
            Err(error) => {
                emit_auth_failure(&app, &error);
                Err(error.to_string())
            }
        }
    }

    #[tauri::command]
    pub async fn auth_provider_refresh(
        app: AppHandle,
        account: Account,
    ) -> Result<Account, String> {
        let user_properties = account.user_properties.clone().unwrap_or(Value::Null);
        let auth_account = crate::auth::AuthAccount {
            name: account.name.clone(),
            uuid: account.uuid.clone(),
            access_token: account.access_token.clone(),
            client_token: account.client_token.clone(),
            refresh_token: account.refresh_token.clone(),
            user_properties,
            xbox: account.xbox.clone(),
            meta: crate::auth::AuthMeta {
                online: account.meta.online,
                account_type: account.meta.account_type.clone(),
                url: account.meta.url.clone(),
            },
        };
        let refreshed = match account.meta.account_type.as_str() {
            "msa" => {
                crate::auth::MicrosoftAuth::new(None)
                    .refresh(&auth_account)
                    .await
            }
            "yggdrasil" => {
                let url = account
                    .meta
                    .url
                    .as_deref()
                    .ok_or("Yggdrasil account is missing its service URL")?;
                crate::auth::YggdrasilAuth::new(url)
                    .refresh(&auth_account)
                    .await
            }
            "azuriom" => {
                let url = account
                    .meta
                    .url
                    .as_deref()
                    .ok_or("AzAuth account is missing its service URL")?;
                crate::auth::AzAuth::new(url).verify(&auth_account).await
            }
            "crack" => return Ok(account),
            other => return Err(format!("Unsupported account type for refresh: {other}")),
        }
        .map_err(|error| error.to_string())?;
        persist_auth_success(&app, refreshed, false).await
    }

    #[tauri::command]
    pub async fn auth_provider_logout(app: AppHandle, account: Account) -> Result<bool, String> {
        provider_logout(&account).await?;
        clear_session(&app)
    }

    fn skin_manager(
        app: &AppHandle,
        account: Account,
    ) -> Result<crate::skins::SkinManager, String> {
        let cache_path = app
            .path()
            .app_config_dir()
            .map_err(|error| error.to_string())?
            .join("skins.json");
        let manager = crate::skins::SkinManager::new(account.clone(), cache_path);
        Ok(match account.meta.url {
            Some(url) => manager.with_server_url(url),
            None => manager,
        })
    }

    fn skin_source(value: Value) -> Result<crate::skins::SkinSource, String> {
        match value {
            Value::String(source) if source.starts_with("data:") => {
                let (metadata, data) = source
                    .split_once(',')
                    .ok_or("Malformed data URL for skin image")?;
                if !metadata.ends_with(";base64") {
                    return Err("Skin data URLs must use base64 encoding".into());
                }
                use base64::Engine;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(|error| format!("Invalid base64 skin image: {error}"))?;
                Ok(crate::skins::SkinSource::Bytes(bytes))
            }
            Value::String(source) => Ok(crate::skins::SkinSource::Url(source)),
            Value::Array(values) => values
                .into_iter()
                .map(|value| {
                    value
                        .as_u64()
                        .and_then(|byte| u8::try_from(byte).ok())
                        .ok_or_else(|| "Skin image byte array contains an invalid value".to_owned())
                })
                .collect::<Result<Vec<_>, _>>()
                .map(crate::skins::SkinSource::Bytes),
            _ => Err("Skin image must be a URL, data URL, or byte array".into()),
        }
    }

    #[tauri::command]
    pub async fn skin_reload(app: AppHandle, account: Account) -> Result<bool, String> {
        skin_manager(&app, account)?.reload().await?;
        Ok(true)
    }

    #[tauri::command]
    pub async fn skin_get_skin(
        app: AppHandle,
        account: Account,
        active_only: Option<bool>,
    ) -> Result<Vec<crate::skins::SkinInfo>, String> {
        skin_manager(&app, account)?
            .get_skins(active_only.unwrap_or(false))
            .await
    }

    #[tauri::command]
    pub async fn skin_get_cape(
        app: AppHandle,
        account: Account,
        active_only: Option<bool>,
    ) -> Result<Vec<crate::skins::CapeInfo>, String> {
        skin_manager(&app, account)?
            .get_capes(active_only.unwrap_or(false))
            .await
    }

    #[tauri::command]
    pub async fn skin_get_avatar(
        app: AppHandle,
        account: Account,
    ) -> Result<Option<crate::skins::AvatarInfo>, String> {
        skin_manager(&app, account)?.get_avatar().await
    }

    #[tauri::command]
    pub async fn skin_update_skin(
        app: AppHandle,
        account: Account,
        source: Value,
        model: Option<String>,
    ) -> Result<Vec<crate::skins::SkinInfo>, String> {
        let variant = match model.as_deref() {
            Some("slim") => crate::skins::SkinVariant::Slim,
            Some("classic") | None => crate::skins::SkinVariant::Classic,
            Some(other) => return Err(format!("Unsupported skin model: {other}")),
        };
        skin_manager(&app, account)?
            .update_skin(skin_source(source)?, variant)
            .await
    }

    #[tauri::command]
    pub fn skin_delete_skin(
        app: AppHandle,
        account: Account,
        id: String,
    ) -> Result<Vec<crate::skins::SkinInfo>, String> {
        skin_manager(&app, account)?.delete_skin(&id)
    }

    #[tauri::command]
    pub async fn skin_update_cape(
        app: AppHandle,
        account: Account,
        source: Value,
    ) -> Result<Vec<crate::skins::CapeInfo>, String> {
        skin_manager(&app, account)?
            .update_cape(skin_source(source)?)
            .await
    }

    #[tauri::command]
    pub async fn skin_delete_cape(
        app: AppHandle,
        account: Account,
    ) -> Result<Vec<crate::skins::CapeInfo>, String> {
        skin_manager(&app, account)?.delete_cape().await
    }

    #[tauri::command]
    pub async fn skin_switch_cape(
        app: AppHandle,
        account: Account,
        id: String,
    ) -> Result<Vec<crate::skins::CapeInfo>, String> {
        skin_manager(&app, account)?.switch_cape(&id).await
    }

    #[tauri::command]
    pub async fn skin_hide_cape(
        app: AppHandle,
        account: Account,
    ) -> Result<Vec<crate::skins::CapeInfo>, String> {
        skin_manager(&app, account)?.hide_cape().await
    }

    #[tauri::command]
    pub fn system_get_info(window: WebviewWindow) -> Result<Value, String> {
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        let monitor = window
            .primary_monitor()
            .map_err(|error| error.to_string())?;
        let resolution = monitor
            .map(|monitor| {
                json!({
                    "width": monitor.size().width,
                    "height": monitor.size().height
                })
            })
            .unwrap_or_else(|| json!({ "width": 1280, "height": 720 }));
        Ok(json!({
            "totalMem": (system.total_memory() / 1024 / 1024 / 1024).max(1),
            "resolution": resolution,
            "version": env!("CARGO_PKG_VERSION")
        }))
    }

    #[tauri::command]
    pub async fn profiles_get(account: Account) -> Result<Vec<Value>, String> {
        crate::admin::profiles_get(account).await
    }

    #[tauri::command]
    pub async fn profiles_get_protected(
        account: Account,
        slug: String,
    ) -> Result<Vec<Value>, String> {
        crate::admin::profiles_get_protected(account, slug).await
    }

    #[tauri::command]
    pub async fn profiles_auth(slug: String, password: String) -> Result<Value, String> {
        crate::admin::profiles_auth(slug, password).await
    }

    #[tauri::command]
    pub async fn news_get_news() -> Result<Vec<Value>, String> {
        crate::admin::news_get_news().await
    }

    #[tauri::command]
    pub async fn news_get_categories() -> Result<Vec<Value>, String> {
        crate::admin::news_get_categories().await
    }

    #[tauri::command]
    pub async fn background_get() -> Result<Option<Value>, String> {
        crate::admin::background_get().await
    }

    #[tauri::command]
    pub async fn maintenance_get() -> Result<Option<Value>, String> {
        crate::admin::maintenance_get().await
    }

    #[tauri::command]
    pub async fn server_get_status(ip: String, port: Option<u16>) -> Result<Option<Value>, String> {
        let port = port.unwrap_or(25565);
        let address = format!("{ip}:{port}");
        let mut stream = timeout(Duration::from_secs(5), TcpStream::connect(&address))
            .await
            .map_err(|_| "Connection timed out".to_string())?
            .map_err(|error| error.to_string())?;
        stream
            .set_nodelay(true)
            .map_err(|error| error.to_string())?;

        let mut packet = vec![0];
        write_varint(774, &mut packet);
        write_varint(ip.len() as i32, &mut packet);
        packet.extend_from_slice(ip.as_bytes());
        packet.extend_from_slice(&port.to_be_bytes());
        write_varint(1, &mut packet);
        let mut framed = Vec::new();
        write_varint(packet.len() as i32, &mut framed);
        framed.extend(packet);
        framed.extend_from_slice(&[1, 0]);
        timeout(Duration::from_secs(5), stream.write_all(&framed))
            .await
            .map_err(|_| "Connection timed out".to_string())?
            .map_err(|error| error.to_string())?;

        let start = std::time::Instant::now();
        let packet_length = timeout(Duration::from_secs(5), read_varint_async(&mut stream))
            .await
            .map_err(|_| "Connection timed out".to_string())?
            .map_err(|error| error.to_string())?;
        if !(1..=1_048_576).contains(&packet_length) {
            return Err("Invalid server status packet length".into());
        }
        let mut response = vec![0; packet_length as usize];
        timeout(Duration::from_secs(5), stream.read_exact(&mut response))
            .await
            .map_err(|_| "Connection timed out".to_string())?
            .map_err(|error| error.to_string())?;
        let elapsed = start.elapsed().as_millis() as u64;
        let mut cursor = 0;
        if read_varint_slice(&response, &mut cursor)? != 0 {
            return Err("Unexpected server status packet".into());
        }
        let json_length = read_varint_slice(&response, &mut cursor)? as usize;
        let end = cursor
            .checked_add(json_length)
            .filter(|end| *end <= response.len())
            .ok_or_else(|| "Invalid server status response".to_string())?;
        let status: Value =
            serde_json::from_slice(&response[cursor..end]).map_err(|error| error.to_string())?;
        let description = status.get("description").unwrap_or(&Value::Null);
        let motd = description
            .as_str()
            .or_else(|| description.get("text").and_then(Value::as_str))
            .unwrap_or_default();
        Ok(Some(json!({
            "ping": elapsed,
            "version": status.pointer("/version/name").and_then(Value::as_str).unwrap_or_default(),
            "motd": motd,
            "players": {
                "max": status.pointer("/players/max").and_then(Value::as_u64).unwrap_or_default(),
                "online": status.pointer("/players/online").and_then(Value::as_u64).unwrap_or_default()
            }
        })))
    }

    fn write_varint(mut value: i32, output: &mut Vec<u8>) {
        loop {
            if value & !0x7f == 0 {
                output.push(value as u8);
                return;
            }
            output.push(((value & 0x7f) | 0x80) as u8);
            value = ((value as u32) >> 7) as i32;
        }
    }

    fn read_varint_slice(bytes: &[u8], cursor: &mut usize) -> Result<i32, String> {
        let mut result = 0i32;
        for index in 0..5 {
            let byte = *bytes
                .get(*cursor)
                .ok_or_else(|| "Truncated server status packet".to_string())?;
            *cursor += 1;
            result |= ((byte & 0x7f) as i32) << (7 * index);
            if byte & 0x80 == 0 {
                return Ok(result);
            }
        }
        Err("Invalid VarInt in server status packet".into())
    }

    async fn read_varint_async(stream: &mut TcpStream) -> io::Result<i32> {
        let mut result = 0i32;
        for index in 0..5 {
            let byte = stream.read_u8().await?;
            result |= ((byte & 0x7f) as i32) << (7 * index);
            if byte & 0x80 == 0 {
                return Ok(result);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "VarInt exceeds five bytes",
        ))
    }

    #[tauri::command]
    pub async fn bootstraps_check() -> Result<crate::admin::BootstrapInfo, String> {
        crate::admin::bootstraps_check().await
    }

    #[tauri::command]
    pub async fn bootstraps_download(app: AppHandle) -> Result<String, String> {
        let destination = app
            .path()
            .app_cache_dir()
            .map_err(|error| error.to_string())?
            .join("updates");
        match crate::admin::bootstraps_download(destination).await {
            Ok(path) => {
                let path_buf = PathBuf::from(&path);
                let size = fs::metadata(&path_buf)
                    .map_err(|error| format!("Could not inspect downloaded update: {error}"))?
                    .len();
                *BOOTSTRAP_DOWNLOAD
                    .get_or_init(|| Mutex::new(None))
                    .lock()
                    .map_err(|_| "Bootstrap update state is unavailable".to_owned())? =
                    Some(path_buf);
                app.emit(
                    "bootstraps:download_progress",
                    json!({
                        "type": "bootstrap",
                        "total": { "amount": 1, "size": size },
                        "downloaded": { "amount": 1, "size": size }
                    }),
                )
                .map_err(|error| error.to_string())?;
                app.emit(
                    "bootstraps:download_end",
                    json!({ "downloaded": { "amount": 1, "size": size } }),
                )
                .map_err(|error| error.to_string())?;
                Ok(path)
            }
            Err(error) => {
                if let Err(emit_error) = app.emit("bootstraps:error", &error) {
                    eprintln!("Could not emit bootstrap error: {emit_error}");
                }
                Err(error)
            }
        }
    }

    #[tauri::command]
    pub async fn bootstraps_install(app: AppHandle) -> Result<(), String> {
        let downloaded_path = BOOTSTRAP_DOWNLOAD
            .get_or_init(|| Mutex::new(None))
            .lock()
            .map_err(|_| "Bootstrap update state is unavailable".to_owned())?
            .clone()
            .ok_or("No verified bootstrap update has been downloaded")?;
        let install_path = if let Some(appimage) = std::env::var_os("APPIMAGE") {
            PathBuf::from(appimage)
        } else {
            std::env::current_exe()
                .map_err(|error| format!("Could not locate launcher executable: {error}"))?
        };
        crate::admin::bootstraps_install(
            downloaded_path.to_string_lossy().into_owned(),
            install_path.to_string_lossy().into_owned(),
        )?;
        if let Err(error) = crate::admin::stats_record("bootstrap".into(), json!({})).await {
            eprintln!("Could not record bootstrap update statistics: {error}");
        }
        app.exit(0);
        Ok(())
    }

    #[tauri::command]
    pub async fn game_launch(
        app: AppHandle,
        payload: crate::minecraft::GameLaunchPayload,
    ) -> Result<(), String> {
        crate::minecraft::launch(app, payload).await
    }

    #[tauri::command]
    pub async fn crashreports_send(id: String) -> Value {
        match crate::minecraft::send_crash_report(&id).await {
            Ok(response) => response,
            Err(error) => json!({ "success": false, "error": error }),
        }
    }

    #[tauri::command]
    pub fn crashreports_dismiss(id: String) -> Result<(), String> {
        crate::minecraft::dismiss_crash_report(&id)
    }

    #[tauri::command]
    pub async fn stats_record(event: String, data: Value) -> Result<(), String> {
        crate::admin::stats_record(event, data).await
    }

    #[tauri::command]
    pub async fn stats_record_login(account: Account) -> Result<(), String> {
        crate::admin::stats_record_login(account).await
    }

    pub fn run() {
        tauri::Builder::default()
            .plugin(tauri_plugin_dialog::init())
            .plugin(tauri_plugin_opener::init())
            .setup(|_| {
                tauri::async_runtime::spawn(async {
                    if let Err(error) =
                        crate::admin::stats_initialize(Some(env!("CARGO_PKG_VERSION").into())).await
                    {
                        eprintln!("Could not initialize launcher statistics: {error}");
                    }
                });
                Ok(())
            })
            .invoke_handler(tauri::generate_handler![
                settings_get,
                settings_set,
                auth_login,
                auth_refresh,
                auth_logout,
                auth_microsoft_begin,
                auth_microsoft_complete,
                auth_azuriom_login,
                auth_yggdrasil_login,
                auth_yggdrasil_select_profile,
                auth_provider_refresh,
                auth_provider_logout,
                system_get_info,
                profiles_get,
                profiles_get_protected,
                profiles_auth,
                news_get_news,
                news_get_categories,
                background_get,
                maintenance_get,
                server_get_status,
                bootstraps_check,
                bootstraps_download,
                bootstraps_install,
                game_launch,
                crashreports_send,
                crashreports_dismiss,
                stats_record,
                stats_record_login,
                skin_reload,
                skin_get_skin,
                skin_get_cape,
                skin_get_avatar,
                skin_update_skin,
                skin_delete_skin,
                skin_update_cape,
                skin_delete_cape,
                skin_switch_cape,
                skin_hide_cape
            ])
            .run(tauri::generate_context!())
            .expect("error while running MristrLauncher");
    }
}

#[cfg(feature = "desktop")]
pub use desktop::run;

#[cfg(feature = "desktop")]
pub mod minecraft;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_login_generates_expected_minecraft_uuid() {
        let account = offline_account("Notch").expect("valid username");
        assert_eq!(account.uuid, "b50ad385-829d-3141-a216-7e7d7539ba7f");
        assert_eq!(account.access_token, account.uuid);
        assert_eq!(account.meta.account_type, "crack");
    }

    #[test]
    fn offline_login_rejects_bad_usernames() {
        let long_username = "a".repeat(17);
        for username in ["ab", "bad name", "name!", long_username.as_str()] {
            assert!(offline_account(username).is_err(), "{username}");
        }
    }

    #[test]
    fn defaults_match_current_launcher_settings() {
        let settings = GameSettings::default();
        assert_eq!(settings.memory, MemorySettings { min: 1.0, max: 4.0 });
        assert_eq!(
            settings.resolution,
            ResolutionSettings {
                width: 1280,
                height: 720,
                fullscreen: false
            }
        );
    }

    #[test]
    fn missing_settings_fields_keep_the_existing_defaults() {
        let settings: GameSettings = serde_json::from_str("{}").expect("defaulted settings");
        assert_eq!(settings, GameSettings::default());
    }

    #[test]
    fn settings_validation_rejects_invalid_memory_and_actions() {
        let mut settings = GameSettings::default();
        settings.memory.max = f64::NAN;
        assert!(settings.validate().is_err());
        settings.memory.max = 4.0;
        settings.launcher_action = "execute".into();
        assert!(settings.validate().is_err());
    }
}
