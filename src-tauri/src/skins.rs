use crate::{Account, AccountMeta};
use reqwest::{header, Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

const MICROSOFT_PROFILE: &str = "https://api.minecraftservices.com/minecraft/profile";
fn default_skins() -> [SkinInfo; 2] {
    [
        SkinInfo {
            id: "steve".into(),
            url: "http://textures.minecraft.net/texture/31f477eb1a7beee631c2ca64d06f8f68fa93a3386d04452ab27f43acdf1b60cb".into(),
            state: SkinState::Inactive,
            variant: SkinVariant::Classic,
        },
        SkinInfo {
            id: "alex".into(),
            url: "http://textures.minecraft.net/texture/46acd06e8483b176e8ea39fc12fe105eb3a2a4970f5100057e9d84d4b60bdfa7".into(),
            state: SkinState::Inactive,
            variant: SkinVariant::Slim,
        },
    ]
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SkinState {
    Active,
    Inactive,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SkinVariant {
    Classic,
    Slim,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SkinInfo {
    pub id: String,
    pub url: String,
    pub state: SkinState,
    pub variant: SkinVariant,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CapeInfo {
    pub id: String,
    pub url: String,
    pub state: SkinState,
    pub alias: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AvatarInfo {
    pub id: String,
    pub url: Option<String>,
}

#[derive(Clone, Debug)]
pub enum SkinSource {
    Url(String),
    Bytes(Vec<u8>),
}

/// Skin, cape, and skin-cache operations for an account.
///
/// `AccountMeta` currently carries no server URL, so Yggdrasil and Azuriom callers must provide
/// their service URL using `with_server_url`. The cache path is normally the app's config/data
/// directory joined with `skins.json`.
pub struct SkinManager {
    account: Account,
    client: Client,
    cache_path: PathBuf,
    server_url: Option<String>,
    cached: bool,
    skins: Vec<SkinInfo>,
    capes: Vec<CapeInfo>,
    avatar: Option<AvatarInfo>,
}

impl SkinManager {
    pub fn new(account: Account, cache_path: impl Into<PathBuf>) -> Self {
        Self {
            account,
            client: Client::new(),
            cache_path: cache_path.into(),
            server_url: None,
            cached: false,
            skins: Vec::new(),
            capes: Vec::new(),
            avatar: None,
        }
    }

    pub fn with_server_url(mut self, url: impl Into<String>) -> Self {
        self.server_url = Some(url.into().trim_end_matches('/').to_owned());
        self
    }

    pub async fn reload(&mut self) -> Result<(), String> {
        match account_provider(&self.account.meta)? {
            "msa" => self.fetch_microsoft().await?,
            "yggdrasil" => self.fetch_yggdrasil().await?,
            "azuriom" => self.fetch_azuriom().await?,
            "crack" => {
                self.skins.clear();
                self.capes.clear();
                self.avatar = None;
            }
            provider => return Err(format!("Unsupported account type: {provider}")),
        }
        self.cached = true;
        Ok(())
    }

    pub async fn get_skins(&mut self, active_only: bool) -> Result<Vec<SkinInfo>, String> {
        if !self.cached {
            self.reload().await?;
        }
        let cached = read_skin_cache(&self.cache_path)?;
        let defaults = default_skins();
        let merged = merge_skins(&self.skins, &cached, &defaults);
        if !self.cache_path.exists() {
            write_skin_cache(&self.cache_path, &merged)?;
        }
        Ok(merged
            .into_iter()
            .filter(|skin| !active_only || skin.state == SkinState::Active)
            .collect())
    }

    pub async fn get_capes(&mut self, active_only: bool) -> Result<Vec<CapeInfo>, String> {
        if !self.cached {
            self.reload().await?;
        }
        Ok(self
            .capes
            .iter()
            .filter(|cape| !active_only || cape.state == SkinState::Active)
            .cloned()
            .collect())
    }

    pub async fn get_avatar(&mut self) -> Result<Option<AvatarInfo>, String> {
        if !self.cached {
            self.reload().await?;
        }
        Ok(self.avatar.clone())
    }

    pub async fn update_skin(
        &mut self,
        source: SkinSource,
        variant: SkinVariant,
    ) -> Result<Vec<SkinInfo>, String> {
        let image = self.resolve_source(source, "skin").await?;
        match account_provider(&self.account.meta)? {
            "msa" => {
                let body = multipart_body(
                    &[(
                        "variant",
                        match variant {
                            SkinVariant::Classic => "classic",
                            SkinVariant::Slim => "slim",
                        },
                    )],
                    "file",
                    "skin.png",
                    "image/png",
                    &image,
                );
                let response = self
                    .client
                    .post(format!("{MICROSOFT_PROFILE}/skins"))
                    .bearer_auth(&self.account.access_token)
                    .header(header::CONTENT_TYPE, body.0)
                    .body(body.1)
                    .send()
                    .await
                    .map_err(|error| format!("Failed to upload skin to Microsoft: {error}"))?;
                let value = response_json(response, "uploading skin to Microsoft").await?;
                self.skins = parse_skins(&value);
            }
            "yggdrasil" => {
                let endpoint = format!("{}/minecraft/profile/skins", self.server_base()?);
                let body = multipart_body(
                    &[(
                        "variant",
                        match variant {
                            SkinVariant::Classic => "classic",
                            SkinVariant::Slim => "slim",
                        },
                    )],
                    "file",
                    "skin.png",
                    "image/png",
                    &image,
                );
                let response = self
                    .client
                    .post(endpoint)
                    .bearer_auth(&self.account.access_token)
                    .header(header::CONTENT_TYPE, body.0)
                    .body(body.1)
                    .send()
                    .await
                    .map_err(|error| format!("Failed to upload skin to Yggdrasil: {error}"))?;
                let value = response_json(response, "uploading skin to Yggdrasil").await?;
                self.skins = parse_skins(&value);
            }
            "azuriom" => {
                let fields = [("access_token", self.account.access_token.as_str())];
                let body = multipart_body(&fields, "skin", "skin.png", "image/png", &image);
                let response = self
                    .client
                    .post(format!("{}/api/skin-api/skins", self.server_base()?))
                    .header(header::CONTENT_TYPE, body.0)
                    .body(body.1)
                    .send()
                    .await
                    .map_err(|error| format!("Failed to upload skin to Azuriom: {error}"))?;
                response_empty(response, "uploading skin to Azuriom").await?;
                self.fetch_azuriom().await?;
            }
            provider => {
                return Err(format!(
                    "Skin upload is unsupported for account type: {provider}"
                ))
            }
        }
        self.cached = true;
        let merged = merge_skins(&self.skins, &read_skin_cache(&self.cache_path)?, &[]);
        write_skin_cache(&self.cache_path, &merged)?;
        Ok(merged)
    }

    /// Delete an inactive custom skin from the local cache, matching the Electron handler.
    /// Remote skin deletion is not supported by the EML-Lib skin API.
    pub fn delete_skin(&self, id: &str) -> Result<Vec<SkinInfo>, String> {
        let cached = read_skin_cache(&self.cache_path)?;
        let retained: Vec<_> = cached
            .into_iter()
            .filter(|skin| skin.id != id || skin.state == SkinState::Active)
            .collect();
        write_skin_cache(&self.cache_path, &retained)?;
        Ok(merge_skins(&[], &retained, &default_skins()))
    }

    pub async fn update_cape(&mut self, source: SkinSource) -> Result<Vec<CapeInfo>, String> {
        match account_provider(&self.account.meta)? {
            "msa" => {
                return Err(
                    "Microsoft accounts do not allow custom capes; use switch_cape instead".into(),
                )
            }
            "yggdrasil" => {
                return Err(
                    "Yggdrasil accounts do not allow custom capes; change the cape on the server"
                        .into(),
                )
            }
            "azuriom" => {}
            provider => {
                return Err(format!(
                    "Cape upload is unsupported for account type: {provider}"
                ))
            }
        }
        let image = self.resolve_source(source, "cape").await?;
        let fields = [("access_token", self.account.access_token.as_str())];
        let body = multipart_body(&fields, "cape", "cape.png", "image/png", &image);
        let response = self
            .client
            .post(format!("{}/api/skin-api/capes", self.server_base()?))
            .header(header::CONTENT_TYPE, body.0)
            .body(body.1)
            .send()
            .await
            .map_err(|error| format!("Failed to upload cape to Azuriom: {error}"))?;
        response_empty(response, "uploading cape to Azuriom").await?;
        self.fetch_azuriom().await?;
        Ok(self.capes.clone())
    }

    pub async fn delete_cape(&mut self) -> Result<Vec<CapeInfo>, String> {
        match account_provider(&self.account.meta)? {
            "msa" => {
                return Err(
                    "Microsoft accounts do not allow cape deletion; use hide_cape instead".into(),
                )
            }
            "yggdrasil" => {
                let response = self
                    .client
                    .delete(format!(
                        "{}/minecraft/profile/capes/active",
                        self.server_base()?
                    ))
                    .bearer_auth(&self.account.access_token)
                    .send()
                    .await
                    .map_err(|error| format!("Failed to delete Yggdrasil cape: {error}"))?;
                response_empty(response, "deleting Yggdrasil cape").await?;
                self.fetch_yggdrasil().await?;
            }
            "azuriom" => {
                let fields = [("access_token", self.account.access_token.as_str())];
                let body = multipart_body(&fields, "", "", "", &[]);
                let response = self
                    .client
                    .request(
                        Method::DELETE,
                        format!("{}/api/skin-api/capes", self.server_base()?),
                    )
                    .header(header::CONTENT_TYPE, body.0)
                    .body(body.1)
                    .send()
                    .await
                    .map_err(|error| format!("Failed to delete Azuriom cape: {error}"))?;
                response_empty(response, "deleting Azuriom cape").await?;
                self.fetch_azuriom().await?;
            }
            provider => {
                return Err(format!(
                    "Cape deletion is unsupported for account type: {provider}"
                ))
            }
        }
        Ok(self.capes.clone())
    }

    pub async fn switch_cape(&mut self, cape_id: &str) -> Result<Vec<CapeInfo>, String> {
        if account_provider(&self.account.meta)? != "msa" {
            return Err("switch_cape is only supported for Microsoft accounts".into());
        }
        let response = self
            .client
            .put(format!("{MICROSOFT_PROFILE}/capes/active"))
            .bearer_auth(&self.account.access_token)
            .json(&json!({ "capeId": cape_id }))
            .send()
            .await
            .map_err(|error| format!("Failed to switch Microsoft cape: {error}"))?;
        let value = response_json(response, "switching Microsoft cape").await?;
        self.capes = parse_capes(&value);
        self.cached = true;
        Ok(self.capes.clone())
    }

    pub async fn hide_cape(&mut self) -> Result<Vec<CapeInfo>, String> {
        if account_provider(&self.account.meta)? != "msa" {
            return Err("hide_cape is only supported for Microsoft accounts".into());
        }
        let response = self
            .client
            .delete(format!("{MICROSOFT_PROFILE}/capes/active"))
            .bearer_auth(&self.account.access_token)
            .send()
            .await
            .map_err(|error| format!("Failed to hide Microsoft cape: {error}"))?;
        if response.status().is_success() {
            let value = response.json::<Value>().await.unwrap_or(Value::Null);
            if value.get("capes").is_some() {
                self.capes = parse_capes(&value);
            } else {
                self.fetch_microsoft().await?;
            }
        } else {
            return Err(response_error(response, "hiding Microsoft cape").await);
        }
        self.cached = true;
        Ok(self.capes.clone())
    }

    async fn fetch_microsoft(&mut self) -> Result<(), String> {
        let response = self
            .client
            .get(MICROSOFT_PROFILE)
            .bearer_auth(&self.account.access_token)
            .send()
            .await
            .map_err(|error| format!("Failed to fetch Microsoft profile: {error}"))?;
        let value = response_json(response, "fetching Microsoft profile").await?;
        self.skins = parse_skins(&value);
        self.capes = parse_capes(&value);
        self.avatar = if self.skins.is_empty() {
            None
        } else {
            Some(AvatarInfo {
                id: self.account.uuid.clone(),
                url: Some(format!(
                    "https://crafatar.com/avatars/{}?overlay",
                    self.account.uuid
                )),
            })
        };
        Ok(())
    }

    async fn fetch_yggdrasil(&mut self) -> Result<(), String> {
        let endpoint = format!(
            "{}/sessionserver/session/minecraft/profile/{}",
            self.server_base()?,
            self.account.uuid
        );
        let response = self
            .client
            .get(endpoint)
            .send()
            .await
            .map_err(|error| format!("Failed to fetch Yggdrasil profile: {error}"))?;
        let profile = response_json(response, "fetching Yggdrasil profile").await?;
        let encoded = profile
            .get("properties")
            .and_then(Value::as_array)
            .and_then(|properties| properties.iter().find(|p| p["name"] == "textures"))
            .and_then(|property| property["value"].as_str());
        let decoded = match encoded {
            Some(encoded) => {
                let bytes =
                    base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
                        .map_err(|error| format!("Invalid Yggdrasil textures property: {error}"))?;
                serde_json::from_slice::<Value>(&bytes)
                    .map_err(|error| format!("Invalid Yggdrasil texture JSON: {error}"))?
            }
            None => Value::Null,
        };
        let skin = decoded.pointer("/textures/SKIN");
        self.skins = skin
            .and_then(|skin| skin["url"].as_str().map(|url| (skin, url)))
            .map(|(skin, url)| {
                vec![SkinInfo {
                    id: url.to_owned(),
                    url: url.to_owned(),
                    state: SkinState::Active,
                    variant: if skin.pointer("/metadata/model").and_then(Value::as_str)
                        == Some("slim")
                    {
                        SkinVariant::Slim
                    } else {
                        SkinVariant::Classic
                    },
                }]
            })
            .unwrap_or_default();
        self.capes = decoded
            .pointer("/textures/CAPE/url")
            .and_then(Value::as_str)
            .map(|url| {
                vec![CapeInfo {
                    id: url.to_owned(),
                    url: url.to_owned(),
                    state: SkinState::Active,
                    alias: "cape".into(),
                }]
            })
            .unwrap_or_default();
        self.avatar = self.skins.first().map(|_| AvatarInfo {
            id: self.account.uuid.clone(),
            url: Some(format!(
                "https://crafatar.com/avatars/{}?overlay",
                self.account.uuid
            )),
        });
        Ok(())
    }

    async fn fetch_azuriom(&mut self) -> Result<(), String> {
        let base = self.server_base()?.to_owned();
        let skin_url = format!("{base}/api/skin-api/skins/{}", self.account.name);
        let response = self
            .client
            .get(&skin_url)
            .send()
            .await
            .map_err(|error| format!("Failed to fetch Azuriom skin: {error}"))?;
        match response.status() {
            StatusCode::NOT_FOUND => {
                self.skins.clear();
                self.capes.clear();
                self.avatar = None;
                return Ok(());
            }
            status if !status.is_success() => {
                return Err(response_error(response, "fetching Azuriom skin").await)
            }
            _ => {}
        }
        self.skins = vec![SkinInfo {
            id: self.account.uuid.clone(),
            url: skin_url,
            state: SkinState::Active,
            variant: SkinVariant::Classic,
        }];
        let cape_url = format!("{base}/api/skin-api/capes/{}", self.account.name);
        let response = self
            .client
            .get(&cape_url)
            .send()
            .await
            .map_err(|error| format!("Failed to fetch Azuriom cape: {error}"))?;
        if response.status() == StatusCode::NOT_FOUND {
            self.capes.clear();
        } else if response.status().is_success() {
            self.capes = vec![CapeInfo {
                id: self.account.uuid.clone(),
                url: cape_url,
                state: SkinState::Active,
                alias: "cape".into(),
            }];
        } else {
            return Err(response_error(response, "fetching Azuriom cape").await);
        }
        self.avatar = Some(AvatarInfo {
            id: self.account.uuid.clone(),
            url: Some(format!(
                "{base}/api/skin-api/avatars/face/{}",
                self.account.name
            )),
        });
        Ok(())
    }

    async fn resolve_source(&self, source: SkinSource, label: &str) -> Result<Vec<u8>, String> {
        match source {
            SkinSource::Bytes(bytes) if bytes.is_empty() => Err(format!("{label} image is empty")),
            SkinSource::Bytes(bytes) => Ok(bytes),
            SkinSource::Url(url) => {
                let response = self.client.get(&url).send().await.map_err(|error| {
                    format!("Failed to fetch {label} image from {url}: {error}")
                })?;
                if !response.status().is_success() {
                    return Err(response_error(response, &format!("fetching {label} image")).await);
                }
                let bytes = response
                    .bytes()
                    .await
                    .map_err(|error| format!("Failed to read {label} image: {error}"))?;
                if bytes.is_empty() {
                    return Err(format!("{label} image is empty"));
                }
                Ok(bytes.to_vec())
            }
        }
    }

    fn server_base(&self) -> Result<&str, String> {
        self.server_url
            .as_deref()
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                format!(
                    "{} account requires a service URL; AccountMeta does not contain one",
                    self.account.meta.account_type
                )
            })
    }
}

fn account_provider(meta: &AccountMeta) -> Result<&str, String> {
    match meta.account_type.as_str() {
        "msa" | "yggdrasil" | "azuriom" | "crack" => Ok(meta.account_type.as_str()),
        other => Err(format!("Unsupported account type: {other}")),
    }
}

fn parse_skins(value: &Value) -> Vec<SkinInfo> {
    value["skins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|skin| {
            Some(SkinInfo {
                id: skin["id"].as_str()?.to_owned(),
                url: skin["url"].as_str()?.to_owned(),
                state: state_from_api(skin["state"].as_str()),
                variant: if skin["variant"].as_str() == Some("SLIM") {
                    SkinVariant::Slim
                } else {
                    SkinVariant::Classic
                },
            })
        })
        .collect()
}

fn parse_capes(value: &Value) -> Vec<CapeInfo> {
    value["capes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|cape| {
            Some(CapeInfo {
                id: cape["id"].as_str()?.to_owned(),
                url: cape["url"].as_str()?.to_owned(),
                state: state_from_api(cape["state"].as_str()),
                alias: cape["alias"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

fn state_from_api(state: Option<&str>) -> SkinState {
    if state.is_some_and(|state| state.eq_ignore_ascii_case("active")) {
        SkinState::Active
    } else {
        SkinState::Inactive
    }
}

fn same_skin(left: &SkinInfo, right: &SkinInfo) -> bool {
    left.url == right.url && left.variant == right.variant
}

fn merge_skins(remote: &[SkinInfo], cached: &[SkinInfo], defaults: &[SkinInfo]) -> Vec<SkinInfo> {
    let mut result = Vec::new();
    for skin in remote.iter().chain(cached).chain(defaults) {
        if result.iter().any(|existing| same_skin(existing, skin)) {
            continue;
        }
        let mut skin = skin.clone();
        if !remote
            .iter()
            .any(|remote_skin| same_skin(remote_skin, &skin))
        {
            skin.state = SkinState::Inactive;
        }
        result.push(skin);
    }
    result
}

fn read_skin_cache(path: &Path) -> Result<Vec<SkinInfo>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let bytes = fs::read(path).map_err(|error| format!("Failed to read skin cache: {error}"))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("Invalid skin cache: {error}"))
}

fn write_skin_cache(path: &Path, skins: &[SkinInfo]) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create skin cache directory: {error}"))?;
    }
    let bytes = serde_json::to_vec_pretty(skins)
        .map_err(|error| format!("Failed to serialize skin cache: {error}"))?;
    fs::write(path, bytes).map_err(|error| format!("Failed to write skin cache: {error}"))
}

/// Build a standards-compliant multipart body without enabling reqwest's optional multipart
/// feature. The returned content type includes the generated boundary.
fn multipart_body(
    fields: &[(&str, &str)],
    file_field: &str,
    file_name: &str,
    mime: &str,
    file: &[u8],
) -> (String, Vec<u8>) {
    let boundary = format!("----launcher-skin-{}", std::process::id());
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
    }
    if !file_field.is_empty() {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{file_field}\"; filename=\"{file_name}\"\r\nContent-Type: {mime}\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(file);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn response_json(response: reqwest::Response, action: &str) -> Result<Value, String> {
    if !response.status().is_success() {
        return Err(response_error(response, action).await);
    }
    response
        .json()
        .await
        .map_err(|error| format!("Invalid response while {action}: {error}"))
}

async fn response_empty(response: reqwest::Response, action: &str) -> Result<(), String> {
    if response.status().is_success() {
        Ok(())
    } else {
        Err(response_error(response, action).await)
    }
}

async fn response_error(response: reqwest::Response, action: &str) -> String {
    let status = response.status();
    let body = response
        .text()
        .await
        .unwrap_or_else(|error| error.to_string());
    format!("Error while {action}: HTTP {status} {body}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_remote_cached_and_default_skins_without_duplicate_url_variant_pairs() {
        let active = SkinInfo {
            id: "server-id".into(),
            url: "https://textures.example/shared".into(),
            state: SkinState::Active,
            variant: SkinVariant::Classic,
        };
        let duplicate = SkinInfo {
            id: "cache-id".into(),
            url: active.url.clone(),
            state: SkinState::Inactive,
            variant: SkinVariant::Classic,
        };
        let distinct_variant = SkinInfo {
            id: "slim-id".into(),
            url: active.url.clone(),
            state: SkinState::Inactive,
            variant: SkinVariant::Slim,
        };
        let merged = merge_skins(
            &[active.clone()],
            &[duplicate, distinct_variant.clone()],
            &[],
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0], active);
        assert_eq!(merged[1], distinct_variant);
    }

    #[test]
    fn defaults_add_steve_and_alex_as_inactive_only_when_not_already_present() {
        let defaults = default_skins();
        let only_steve = merge_skins(&[], &[defaults[0].clone()], &defaults);
        assert_eq!(only_steve.len(), 2);
        assert_eq!(only_steve[0].id, "steve");
        assert_eq!(only_steve[1].id, "alex");
        assert!(only_steve
            .iter()
            .all(|skin| skin.state == SkinState::Inactive));

        let complete = merge_skins(&[], &[], &defaults);
        assert_eq!(complete, defaults);
    }
}
