use crate::{Account, AccountMeta, XboxProfile};
use reqwest::{Client, Response};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fmt,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MICROSOFT_CLIENT_ID: &str = "00000000402b5328";
const MICROSOFT_REDIRECT_URI: &str = "https://login.live.com/oauth20_desktop.srf";
const MICROSOFT_TOKEN_URL: &str = "https://login.live.com/oauth20_token.srf";
pub const YGGDRASIL_AUTH_URL: &str = "https://auth.mristr.fun/api/yggdrasil";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthErrorCode {
    AuthError,
    AuthCancelled,
    TwoFactorCodeRequired,
}

impl AuthErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AuthError => "AUTH_ERROR",
            Self::AuthCancelled => "AUTH_CANCELLED",
            Self::TwoFactorCodeRequired => "TWOFA_CODE_REQUIRED",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthError {
    pub code: AuthErrorCode,
    pub message: String,
}

impl AuthError {
    fn auth(message: impl Into<String>) -> Self {
        Self {
            code: AuthErrorCode::AuthError,
            message: message.into(),
        }
    }

    pub fn cancelled() -> Self {
        Self {
            code: AuthErrorCode::AuthCancelled,
            message: "User cancelled the login".into(),
        }
    }

    fn two_factor_required() -> Self {
        Self {
            code: AuthErrorCode::TwoFactorCodeRequired,
            message: "2FA code required".into(),
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AuthError {}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AuthMeta {
    pub online: bool,
    #[serde(rename = "type")]
    pub account_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AuthAccount {
    pub name: String,
    pub uuid: String,
    pub access_token: String,
    pub client_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub user_properties: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xbox: Option<XboxProfile>,
    pub meta: AuthMeta,
}

impl AuthAccount {
    pub fn account(&self) -> Account {
        Account {
            name: self.name.clone(),
            uuid: self.uuid.clone(),
            access_token: self.access_token.clone(),
            client_token: self.client_token.clone(),
            refresh_token: self.refresh_token.clone(),
            user_properties: Some(self.user_properties.clone()),
            xbox: self.xbox.clone(),
            meta: AccountMeta {
                online: self.meta.online,
                account_type: self.meta.account_type.clone(),
                url: self.meta.url.clone(),
            },
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MultipleProfiles {
    pub needs_profile_selection: bool,
    pub available_profiles: Vec<Profile>,
    #[serde(default)]
    pub user_properties: Value,
    pub access_token: String,
    pub client_token: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum YggdrasilAuthResult {
    Account(AuthAccount),
    ProfileSelection(MultipleProfiles),
}

pub fn crack_auth(username: &str) -> Result<Account, AuthError> {
    if username.len() <= 2
        || !username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(AuthError::auth("Invalid username"));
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

fn normalized_url(url: &str) -> String {
    url.trim_end_matches('/').to_owned()
}

async fn response_error(operation: &str, response: Response) -> AuthError {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    AuthError::auth(format!("{operation}: HTTP {status} {body}"))
}

fn auth_account(
    name: String,
    uuid: String,
    access_token: String,
    client_token: String,
    refresh_token: Option<String>,
    user_properties: Value,
    online: bool,
    account_type: &str,
    url: Option<String>,
) -> AuthAccount {
    AuthAccount {
        name,
        uuid,
        access_token,
        client_token,
        refresh_token,
        user_properties,
        xbox: None,
        meta: AuthMeta {
            online,
            account_type: account_type.into(),
            url,
        },
    }
}

#[derive(Clone, Debug)]
pub struct AzAuth {
    url: String,
    client: Client,
}

impl AzAuth {
    pub fn new(url: impl AsRef<str>) -> Self {
        Self {
            url: normalized_url(url.as_ref()),
            client: Client::new(),
        }
    }

    pub async fn authenticate(
        &self,
        username: &str,
        password: &str,
        two_fa_code: Option<&str>,
    ) -> Result<AuthAccount, AuthError> {
        let response = self
            .client
            .post(format!("{}/api/auth/authenticate", self.url))
            .json(&json!({
                "email": username,
                "password": password,
                "code": two_fa_code
            }))
            .send()
            .await
            .map_err(|error| AuthError::auth(format!("AzAuth authentication failed: {error}")))?;
        if !response.status().is_success() {
            return Err(response_error("AzAuth authentication failed", response).await);
        }
        let data: Value = response
            .json()
            .await
            .map_err(|error| AuthError::auth(format!("AzAuth authentication failed: {error}")))?;

        if data.get("status").and_then(Value::as_str) == Some("pending")
            && data.get("reason").and_then(Value::as_str) == Some("2fa")
        {
            return Err(AuthError::two_factor_required());
        }
        if data.get("status").and_then(Value::as_str) == Some("error") {
            let reason = data
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            return Err(AuthError::auth(format!(
                "AzAuth authentication failed: {reason}"
            )));
        }
        Ok(auth_account(
            required_string(&data, "username", "AzAuth authentication")?,
            required_string(&data, "uuid", "AzAuth authentication")?,
            required_string(&data, "access_token", "AzAuth authentication")?,
            required_string(&data, "uuid", "AzAuth authentication")?,
            None,
            json!({}),
            false,
            "azuriom",
            Some(self.url.clone()),
        ))
    }

    pub async fn verify(&self, account: &AuthAccount) -> Result<AuthAccount, AuthError> {
        let response = self
            .client
            .post(format!("{}/api/auth/verify", self.url))
            .json(&json!({ "access_token": account.access_token }))
            .send()
            .await
            .map_err(|error| AuthError::auth(format!("AzAuth verify failed: {error}")))?;
        if !response.status().is_success() {
            return Err(response_error("AzAuth verify failed", response).await);
        }
        let data: Value = response
            .json()
            .await
            .map_err(|error| AuthError::auth(format!("AzAuth verify failed: {error}")))?;
        if data.get("status").and_then(Value::as_str) == Some("error") {
            let reason = data
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            return Err(AuthError::auth(format!("AzAuth verify failed: {reason}")));
        }
        Ok(auth_account(
            required_string(&data, "username", "AzAuth verify")?,
            required_string(&data, "uuid", "AzAuth verify")?,
            required_string(&data, "accessToken", "AzAuth verify")?,
            required_string(&data, "clientToken", "AzAuth verify")?,
            None,
            json!({}),
            false,
            "azuriom",
            Some(self.url.clone()),
        ))
    }

    pub async fn logout(&self, account: &AuthAccount) -> Result<(), AuthError> {
        let response = self
            .client
            .post(format!("{}/api/auth/logout", self.url))
            .json(&json!({ "access_token": account.access_token }))
            .send()
            .await
            .map_err(|error| AuthError::auth(format!("AzAuth logout failed: {error}")))?;
        if !response.status().is_success() {
            return Err(response_error("AzAuth logout failed", response).await);
        }
        Ok(())
    }
}

fn required_string(data: &Value, key: &str, context: &str) -> Result<String, AuthError> {
    data.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| AuthError::auth(format!("{context} failed: missing {key}")))
}

#[derive(Clone, Debug)]
pub struct YggdrasilAuth {
    url: String,
    client: Client,
}

impl YggdrasilAuth {
    pub fn new(url: impl AsRef<str>) -> Self {
        Self {
            url: normalized_url(url.as_ref()),
            client: Client::new(),
        }
    }

    fn auth_endpoint(&self, action: &str) -> String {
        format!("{}/authserver/{action}", self.url)
    }

    pub async fn authenticate(
        &self,
        username: &str,
        password: &str,
    ) -> Result<YggdrasilAuthResult, AuthError> {
        let response = self
            .client
            .post(self.auth_endpoint("authenticate"))
            .json(&json!({
                "agent": { "name": "Minecraft", "version": 1 },
                "username": username,
                "password": password,
                "requestUser": true
            }))
            .send()
            .await
            .map_err(|error| {
                AuthError::auth(format!("Yggdrasil authentication failed: {error}"))
            })?;
        if !response.status().is_success() {
            return Err(response_error("Yggdrasil authentication failed", response).await);
        }
        let data: Value = response.json().await.map_err(|error| {
            AuthError::auth(format!("Yggdrasil authentication failed: {error}"))
        })?;
        let access_token = required_string(&data, "accessToken", "Yggdrasil authentication")?;
        let client_token = required_string(&data, "clientToken", "Yggdrasil authentication")?;
        let user_properties = data
            .pointer("/user/properties")
            .cloned()
            .unwrap_or_else(|| json!({}));

        if data.get("selectedProfile").is_none_or(Value::is_null) {
            return Ok(YggdrasilAuthResult::ProfileSelection(MultipleProfiles {
                needs_profile_selection: true,
                available_profiles: parse_profiles(&data)?,
                user_properties,
                access_token,
                client_token,
                url: self.url.clone(),
            }));
        }
        let profile =
            parse_profile(data.get("selectedProfile").ok_or_else(|| {
                AuthError::auth("Yggdrasil authentication failed: missing profile")
            })?)?;
        Ok(YggdrasilAuthResult::Account(auth_account(
            profile.name,
            profile.id,
            access_token,
            client_token,
            None,
            user_properties,
            false,
            "yggdrasil",
            Some(self.url.clone()),
        )))
    }

    pub fn select_profile(
        &self,
        profiles: &MultipleProfiles,
        id: Option<&str>,
        name: Option<&str>,
    ) -> Result<AuthAccount, AuthError> {
        if id.is_none() && name.is_none() {
            return Err(AuthError::auth(
                "Yggdrasil profile selection failed: no profile ID or name provided",
            ));
        }
        let selected = if let Some(id) = id {
            profiles
                .available_profiles
                .iter()
                .find(|profile| profile.id == id)
        } else {
            profiles
                .available_profiles
                .iter()
                .find(|profile| Some(profile.name.as_str()) == name)
        }
        .ok_or_else(|| {
            AuthError::auth(format!(
                "Yggdrasil profile selection failed: profile with ID/name {} not found",
                id.or(name).unwrap_or_default()
            ))
        })?;
        Ok(auth_account(
            selected.name.clone(),
            selected.id.clone(),
            profiles.access_token.clone(),
            profiles.client_token.clone(),
            None,
            profiles.user_properties.clone(),
            false,
            "yggdrasil",
            Some(profiles.url.clone()),
        ))
    }

    pub async fn validate(&self, account: &AuthAccount) -> Result<bool, AuthError> {
        let response = self
            .client
            .post(self.auth_endpoint("validate"))
            .json(&json!({
                "accessToken": account.access_token,
                "clientToken": account.client_token
            }))
            .send()
            .await
            .map_err(|_| AuthError::auth("Yggdrasil token validation failed: network error"))?;
        if response.status().is_success() {
            Ok(true)
        } else {
            Err(response_error("Yggdrasil token validation failed", response).await)
        }
    }

    pub async fn refresh(&self, account: &AuthAccount) -> Result<AuthAccount, AuthError> {
        let response = self
            .client
            .post(self.auth_endpoint("refresh"))
            .json(&json!({
                "accessToken": account.access_token,
                "clientToken": account.client_token,
                "requestUser": true
            }))
            .send()
            .await
            .map_err(|error| AuthError::auth(format!("Yggdrasil refresh failed: {error}")))?;
        if !response.status().is_success() {
            return Err(response_error("Yggdrasil refresh failed", response).await);
        }
        let data: Value = response
            .json()
            .await
            .map_err(|error| AuthError::auth(format!("Yggdrasil refresh failed: {error}")))?;
        let profile =
            if let Some(profile) = data.get("selectedProfile").filter(|value| !value.is_null()) {
                parse_profile(profile)?
            } else {
                let selection = MultipleProfiles {
                    needs_profile_selection: true,
                    available_profiles: parse_profiles(&data)?,
                    user_properties: data
                        .pointer("/user/properties")
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                    access_token: required_string(&data, "accessToken", "Yggdrasil refresh")?,
                    client_token: required_string(&data, "clientToken", "Yggdrasil refresh")?,
                    url: self.url.clone(),
                };
                let selected =
                    self.select_profile(&selection, Some(&account.uuid), Some(&account.name))?;
                Profile {
                    id: selected.uuid,
                    name: selected.name,
                }
            };
        Ok(auth_account(
            profile.name,
            profile.id,
            required_string(&data, "accessToken", "Yggdrasil refresh")?,
            required_string(&data, "clientToken", "Yggdrasil refresh")?,
            None,
            data.pointer("/user/properties")
                .cloned()
                .unwrap_or_else(|| json!({})),
            false,
            "yggdrasil",
            Some(self.url.clone()),
        ))
    }

    pub async fn logout(&self, account: &AuthAccount) -> Result<(), AuthError> {
        let response = self
            .client
            .post(self.auth_endpoint("invalidate"))
            .json(&json!({ "accessToken": account.access_token }))
            .send()
            .await
            .map_err(|error| AuthError::auth(format!("Yggdrasil logout failed: {error}")))?;
        if !response.status().is_success() {
            return Err(response_error("Yggdrasil logout failed", response).await);
        }
        Ok(())
    }
}

fn parse_profile(value: &Value) -> Result<Profile, AuthError> {
    Ok(Profile {
        id: required_string(value, "id", "Yggdrasil profile")?,
        name: required_string(value, "name", "Yggdrasil profile")?,
    })
}

fn parse_profiles(data: &Value) -> Result<Vec<Profile>, AuthError> {
    data.get("availableProfiles")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AuthError::auth("Yggdrasil authentication failed: missing availableProfiles")
        })?
        .iter()
        .map(parse_profile)
        .collect()
}

#[derive(Clone, Debug)]
pub struct MicrosoftAuth {
    client_id: String,
    client: Client,
}

impl MicrosoftAuth {
    pub fn new(client_id: Option<&str>) -> Self {
        Self {
            client_id: client_id.unwrap_or(MICROSOFT_CLIENT_ID).to_owned(),
            client: Client::new(),
        }
    }

    pub fn authorization_url(&self) -> String {
        format!(
            "https://login.live.com/oauth20_authorize.srf?client_id={}&response_type=code&redirect_uri={}&scope=XboxLive.signin%20offline_access&cobrandid=8058f65d-ce06-4c30-9559-473c9275a65d&prompt=select_account",
            form_url_encode(&self.client_id),
            form_url_encode(MICROSOFT_REDIRECT_URI)
        )
    }

    pub async fn authenticate_code(&self, code: Option<&str>) -> Result<AuthAccount, AuthError> {
        let code = code.ok_or_else(AuthError::cancelled)?;
        let response = self
            .client
            .post(MICROSOFT_TOKEN_URL)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encode_form_fields(&[
                ("client_id", self.client_id.as_str()),
                ("code", code),
                ("grant_type", "authorization_code"),
                ("redirect_uri", MICROSOFT_REDIRECT_URI),
            ]))
            .send()
            .await
            .map_err(|error| {
                AuthError::auth(format!("Microsoft authentication failed: {error}"))
            })?;
        if !response.status().is_success() {
            return Err(response_error("Microsoft auth failed", response).await);
        }
        let token_data: Value = response.json().await.map_err(|error| {
            AuthError::auth(format!("Microsoft authentication failed: {error}"))
        })?;
        self.get_account(&token_data).await
    }

    pub async fn validate(&self, account: &AuthAccount) -> Result<bool, AuthError> {
        let response = self
            .client
            .get("https://api.minecraftservices.com/minecraft/profile")
            .bearer_auth(&account.access_token)
            .send()
            .await
            .map_err(|_| AuthError::auth("Microsoft token validation failed: network error"))?;
        if response.status().is_success() {
            Ok(true)
        } else {
            Err(response_error("Microsoft token validation failed", response).await)
        }
    }

    pub async fn refresh(&self, account: &AuthAccount) -> Result<AuthAccount, AuthError> {
        let refresh_token = account.refresh_token.as_deref().ok_or_else(|| {
            AuthError::auth("Microsoft auth refresh failed: missing refresh token")
        })?;
        let response = self
            .client
            .post(MICROSOFT_TOKEN_URL)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encode_form_fields(&[
                ("client_id", self.client_id.as_str()),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
            ]))
            .send()
            .await
            .map_err(|error| AuthError::auth(format!("Microsoft auth refresh failed: {error}")))?;
        if !response.status().is_success() {
            return Err(response_error("Microsoft auth refresh failed", response).await);
        }
        let token_data: Value = response
            .json()
            .await
            .map_err(|error| AuthError::auth(format!("Microsoft auth refresh failed: {error}")))?;
        self.get_account(&token_data).await
    }

    pub async fn logout(&self, _account: &AuthAccount) {}

    async fn get_account(&self, microsoft_tokens: &Value) -> Result<AuthAccount, AuthError> {
        let access_token =
            required_string(microsoft_tokens, "access_token", "Microsoft authentication")?;
        let xbl_response = self
            .client
            .post("https://user.auth.xboxlive.com/user/authenticate")
            .header("Accept", "application/json")
            .json(&json!({
                "Properties": {
                    "AuthMethod": "RPS",
                    "SiteName": "user.auth.xboxlive.com",
                    "RpsTicket": format!("d={access_token}")
                },
                "RelyingParty": "http://auth.xboxlive.com",
                "TokenType": "JWT"
            }))
            .send()
            .await
            .map_err(|error| {
                AuthError::auth(format!("Microsoft authentication failed: {error}"))
            })?;
        if !xbl_response.status().is_success() {
            return Err(response_error("Xbox Live authentication failed", xbl_response).await);
        }
        let xbl: Value = xbl_response.json().await.map_err(|error| {
            AuthError::auth(format!("Xbox Live authentication failed: {error}"))
        })?;
        let xbl_token = required_string(&xbl, "Token", "Xbox Live authentication")?;
        let user_hash = xbl
            .pointer("/DisplayClaims/xui/0/uhs")
            .and_then(Value::as_str)
            .ok_or_else(|| AuthError::auth("Xbox Live authentication failed: missing user hash"))?;

        let xsts_response = self
            .client
            .post("https://xsts.auth.xboxlive.com/xsts/authorize")
            .header("Accept", "application/json")
            .json(&json!({
                "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl_token] },
                "RelyingParty": "rp://api.minecraftservices.com/",
                "TokenType": "JWT"
            }))
            .send()
            .await
            .map_err(|error| {
                AuthError::auth(format!("Microsoft authentication failed: {error}"))
            })?;
        if !xsts_response.status().is_success() {
            let status = xsts_response.status();
            let body = xsts_response.text().await.unwrap_or_default();
            return Err(AuthError::auth(format!(
                "XSTS authentication failed: HTTP {status} {body}. Check Xbox privacy settings."
            )));
        }
        let xsts: Value = xsts_response
            .json()
            .await
            .map_err(|error| AuthError::auth(format!("XSTS authentication failed: {error}")))?;
        let xsts_token = required_string(&xsts, "Token", "XSTS authentication")?;

        let minecraft_response = self
            .client
            .post("https://api.minecraftservices.com/authentication/login_with_xbox")
            .json(&json!({ "identityToken": format!("XBL3.0 x={user_hash};{xsts_token}") }))
            .send()
            .await
            .map_err(|error| {
                AuthError::auth(format!("Microsoft authentication failed: {error}"))
            })?;
        if !minecraft_response.status().is_success() {
            return Err(response_error(
                "Minecraft authentication with Xbox failed",
                minecraft_response,
            )
            .await);
        }
        let minecraft: Value = minecraft_response.json().await.map_err(|error| {
            AuthError::auth(format!(
                "Minecraft authentication with Xbox failed: {error}"
            ))
        })?;
        let minecraft_token =
            required_string(&minecraft, "access_token", "Minecraft authentication")?;

        let entitlements_response = self
            .client
            .get("https://api.minecraftservices.com/entitlements/mcstore")
            .bearer_auth(&minecraft_token)
            .send()
            .await
            .map_err(|error| {
                AuthError::auth(format!("Minecraft game ownership check failed: {error}"))
            })?;
        if !entitlements_response.status().is_success() {
            return Err(response_error(
                "Minecraft game ownership check failed",
                entitlements_response,
            )
            .await);
        }
        let entitlements: Value = entitlements_response.json().await.map_err(|error| {
            AuthError::auth(format!("Minecraft game ownership check failed: {error}"))
        })?;
        if !has_minecraft_entitlement(&entitlements) {
            return Err(AuthError::auth("Minecraft not owned"));
        }

        let profile_response = self
            .client
            .get("https://api.minecraftservices.com/minecraft/profile")
            .bearer_auth(&minecraft_token)
            .send()
            .await
            .map_err(|error| AuthError::auth(format!("Getting profile failed: {error}")))?;
        if !profile_response.status().is_success() {
            return Err(response_error("Profile request failed", profile_response).await);
        }
        let profile: Value = profile_response
            .json()
            .await
            .map_err(|error| AuthError::auth(format!("Getting profile failed: {error}")))?;
        if profile
            .get("error")
            .is_some_and(|error| !error.is_null() && error != &Value::Bool(false))
        {
            let message = profile
                .get("errorMessage")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            return Err(AuthError::auth(format!("Profile error: {message}")));
        }

        let mut account = auth_account(
            required_string(&profile, "name", "Minecraft profile")?,
            required_string(&profile, "id", "Minecraft profile")?,
            minecraft_token,
            random_client_token(),
            microsoft_tokens
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::to_owned),
            json!({}),
            true,
            "msa",
            None,
        );
        account.xbox = Some(XboxProfile {
            xuid: xsts
                .pointer("/DisplayClaims/xui/0/xid")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            gamertag: xbl
                .pointer("/DisplayClaims/xui/0/gtg")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            age_group: "Adult".into(),
        });
        Ok(account)
    }
}

fn form_url_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                encoded.push(byte as char)
            }
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn encode_form_fields(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(key, value)| format!("{}={}", form_url_encode(key), form_url_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn has_minecraft_entitlement(data: &Value) -> bool {
    data.get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                matches!(
                    item.get("name").and_then(Value::as_str),
                    Some("product_minecraft" | "game_minecraft")
                )
            })
        })
}

static CLIENT_TOKEN_COUNTER: AtomicU64 = AtomicU64::new(0);

fn random_client_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let mut state = nanos ^ CLIENT_TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut parts = Vec::with_capacity(5);
    for _ in 0..5 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        parts.push(format!("{:x}", (state as u32 & 0x00ff_ffff) + 0x0010_0000));
    }
    parts.join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crack_auth_matches_offline_uuid_and_tokens() {
        let account = crack_auth("Notch").expect("valid offline account");
        assert_eq!(account.uuid, "b50ad385-829d-3141-a216-7e7d7539ba7f");
        assert_eq!(account.access_token, account.uuid);
        assert_eq!(account.client_token, account.uuid);
        assert_eq!(account.meta.account_type, "crack");
        assert!(!account.meta.online);
    }

    #[test]
    fn crack_auth_rejects_non_ascii_or_short_names() {
        for username in ["ab", "bad name", "name!", "ééé"] {
            assert_eq!(
                crack_auth(username).unwrap_err().message,
                "Invalid username"
            );
        }
    }

    #[test]
    fn source_server_urls_drop_trailing_slashes() {
        assert_eq!(
            normalized_url("https://example.test///"),
            "https://example.test"
        );
    }

    #[test]
    fn auth_account_preserves_extended_properties_and_converts_to_crate_account() {
        let account = auth_account(
            "Steve".into(),
            "id".into(),
            "access".into(),
            "client".into(),
            Some("refresh".into()),
            json!({ "skin": "value" }),
            true,
            "msa",
            None,
        );
        assert_eq!(account.refresh_token.as_deref(), Some("refresh"));
        assert_eq!(account.user_properties["skin"], "value");
        assert_eq!(
            account.account().meta,
            AccountMeta {
                online: true,
                account_type: "msa".into(),
                url: None,
            }
        );
        let serialized = serde_json::to_value(&account).unwrap();
        assert_eq!(serialized["refreshToken"], "refresh");
        assert_eq!(serialized["userProperties"]["skin"], "value");
        assert_eq!(serialized["meta"]["type"], "msa");
    }

    #[test]
    fn two_factor_and_cancel_errors_keep_distinct_codes() {
        assert_eq!(
            AuthError::two_factor_required().code,
            AuthErrorCode::TwoFactorCodeRequired
        );
        assert_eq!(AuthError::cancelled().code, AuthErrorCode::AuthCancelled);
    }

    #[test]
    fn yggdrasil_profile_selection_prefers_id_and_reports_missing_profiles() {
        let auth = YggdrasilAuth::new("https://example.test/");
        let profiles = MultipleProfiles {
            needs_profile_selection: true,
            available_profiles: vec![
                Profile {
                    id: "one".into(),
                    name: "Alex".into(),
                },
                Profile {
                    id: "two".into(),
                    name: "Steve".into(),
                },
            ],
            user_properties: json!({ "textures": [] }),
            access_token: "access".into(),
            client_token: "client".into(),
            url: "https://example.test".into(),
        };
        let selected = auth
            .select_profile(&profiles, Some("two"), Some("Alex"))
            .unwrap();
        assert_eq!(selected.name, "Steve");
        assert_eq!(selected.meta.url.as_deref(), Some("https://example.test"));
        assert!(auth.select_profile(&profiles, None, None).is_err());
        assert!(auth
            .select_profile(&profiles, Some("missing"), None)
            .is_err());
    }

    #[test]
    fn yggdrasil_auth_actions_use_the_authserver_route() {
        let auth = YggdrasilAuth::new(YGGDRASIL_AUTH_URL);
        assert_eq!(
            auth.auth_endpoint("authenticate"),
            "https://auth.mristr.fun/api/yggdrasil/authserver/authenticate"
        );
    }

    #[test]
    fn microsoft_oauth_url_and_client_tokens_are_well_formed() {
        let auth = MicrosoftAuth::new(Some("custom client"));
        let url = auth.authorization_url();
        assert!(url.contains("client_id=custom+client"));
        assert!(url.contains("redirect_uri=https%3A%2F%2Flogin.live.com%2Foauth20_desktop.srf"));
        let token = random_client_token();
        assert_eq!(token.split('-').count(), 5);
        assert!(token.split('-').all(|part| !part.is_empty()));
    }

    #[test]
    fn microsoft_token_form_fields_are_encoded() {
        assert_eq!(
            encode_form_fields(&[("client_id", "client id"), ("code", "a+b/c")]),
            "client_id=client+id&code=a%2Bb%2Fc"
        );
    }

    #[test]
    fn minecraft_entitlement_names_are_checked_case_sensitively() {
        assert!(has_minecraft_entitlement(
            &json!({"items":[{"name":"product_minecraft"}]})
        ));
        assert!(has_minecraft_entitlement(
            &json!({"items":[{"name":"game_minecraft"}]})
        ));
        assert!(!has_minecraft_entitlement(
            &json!({"items":[{"name":"Product_Minecraft"}]})
        ));
        assert!(!has_minecraft_entitlement(&json!({"items":[]})));
    }
}
