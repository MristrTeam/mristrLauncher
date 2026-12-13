use crate::{Account, GameSettings};
use futures_util::StreamExt;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env, fs,
    io::Read,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::Semaphore,
    time::sleep,
};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

const ADMINTOOL_URL: &str = "https://eml.mristr.fun";
const VERSION_MANIFEST_URL: &str =
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const JAVA_RUNTIME_URL: &str =
    "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";
const AUTHLIB_INJECTOR_URL: &str =
    "https://cdn.emlproject.com/authlib-injector/authlib-injector-1.2.8.jar";
static CRASH_REPORT_ID: AtomicU64 = AtomicU64::new(0);
static PENDING_CRASH_REPORTS: OnceLock<Mutex<HashMap<String, crate::admin::CrashReportInput>>> =
    OnceLock::new();

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameLaunchPayload {
    pub account: Account,
    pub settings: GameSettings,
    pub profile_slug: Option<String>,
    pub token: Option<String>,
}

#[derive(Clone, Debug)]
struct GameConfig {
    base_url: String,
    root: PathBuf,
    profile_slug: String,
    profile_token: Option<String>,
    storage: StorageMode,
    version: String,
    loader: String,
    loader_version: String,
    loader_manifest_url: Option<String>,
    modpack_url: Option<String>,
    extra_args: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StorageMode {
    Isolated,
    Shared,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct GameFile {
    name: String,
    path: String,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha1: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    executable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    extra: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct Progress {
    total: FileCount,
    downloaded: FileCount,
    speed: u64,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Clone, Debug, Serialize)]
struct FileCount {
    amount: usize,
    size: u64,
}

#[derive(Clone, Debug)]
struct RuntimeLink {
    path: String,
    target: String,
    base: String,
}

#[derive(Clone, Debug)]
struct InstallerInfo {
    file: GameFile,
    format: String,
}

pub async fn launch(app: AppHandle, payload: GameLaunchPayload) -> Result<(), String> {
    payload.settings.validate()?;
    let slug = payload
        .profile_slug
        .as_deref()
        .filter(|slug| sanitize_slug(slug) == *slug)
        .map(str::to_owned)
        .filter(|slug| !slug.is_empty())
        .unwrap_or_default();
    let mut config = load_game_config(&app, &payload, &slug).await?;
    let client = Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("MristrLauncher/1.0")
        .build()
        .map_err(|error| error.to_string())?;

    emit(&app, "game:launch_compute_download", &())?;
    fs::create_dir_all(&config.root).map_err(|error| error.to_string())?;

    let version = fetch_version_manifest(&client, &config.version).await?;
    config.version = string_at(&version, &["id"])
        .unwrap_or(&config.version)
        .to_owned();
    let installer = get_installer(&client, &config).await?;
    if let Some(installer) = installer.as_ref() {
        let pending = files_to_download(&config.root, std::slice::from_ref(&installer.file))?;
        download_files(&app, &client, &config.root, &pending, "OTHER").await?;
    }
    let install_profile = if let Some(installer) = installer.as_ref() {
        read_installer_json(&config, installer, "install_profile.json")?
    } else {
        Value::Null
    };
    let loader_manifest = fetch_loader_manifest(
        &client,
        &config,
        &version,
        installer.as_ref(),
        &install_profile,
    )
    .await?;
    let patch_manifest =
        fetch_json(&client, "https://cdn.emlproject.com/patches/patches.json").await?;
    let mut files = Vec::new();
    let mut libraries =
        collect_libraries(&client, &version, &config, &patch_manifest, "MINECRAFT").await?;
    if !loader_manifest.is_null() {
        libraries.extend(
            collect_libraries(
                &client,
                &loader_manifest,
                &config,
                &patch_manifest,
                "LOADER",
            )
            .await?,
        );
    }
    let install_libraries =
        collect_install_libraries(&client, &install_profile, &config, &patch_manifest).await?;
    libraries.extend(install_libraries.clone());

    let mut categories: BTreeMap<String, Vec<GameFile>> = BTreeMap::new();
    categories.insert("LIBRARY".into(), libraries.clone());
    categories.insert("INSTALL".into(), install_libraries);
    files.extend(libraries.clone());

    let modpack = fetch_modpack_files(&client, &config).await?;
    categories.insert("MOD".into(), modpack.clone());
    files.extend(modpack.iter().cloned());

    let assets_index = fetch_asset_index(&client, &version, &loader_manifest).await?;
    let asset_files = make_asset_files(&assets_index);
    categories.insert("ASSET".into(), asset_files.clone());
    files.extend(asset_files.clone());

    let mut java_links = Vec::new();
    let java_files = if payload.settings.java == "bundled" {
        fetch_java_files(&client, &version, &config.root).await?
    } else {
        (Vec::new(), Vec::new())
    };
    java_links.extend(java_files.1);
    categories.insert("JAVA".into(), java_files.0.clone());
    files.extend(java_files.0);

    let injector_files = if payload.account.meta.account_type == "yggdrasil" {
        vec![GameFile {
            name: "authlib-injector-1.2.8.jar".into(),
            path: "libraries/moe/yushi/authlibinjector/".into(),
            url: AUTHLIB_INJECTOR_URL.into(),
            sha1: Some("0e0e66d8a4f91a26f33b9c09f5cdffce4a11f0b8".into()),
            size: Some(349_681),
            kind: "LIBRARY".into(),
            executable: false,
            extra: None,
        }]
    } else {
        Vec::new()
    };
    categories.insert("INJECTOR".into(), injector_files.clone());
    files.extend(injector_files.clone());

    let logging_files = get_logging_files(&version);
    categories.insert("CONFIG".into(), logging_files.clone());
    files.extend(logging_files);

    let installer_files = installer
        .as_ref()
        .map(|info| vec![info.file.clone()])
        .unwrap_or_default();
    categories.insert("OTHER".into(), installer_files.clone());
    files.extend(installer_files.clone());

    for (category, category_files) in &categories {
        let needs = files_to_download(&config.root, category_files)?;
        let total_size: u64 = needs.iter().map(|file| file.size.unwrap_or_default()).sum();
        emit(
            &app,
            "game:launch_download",
            &json!({ "total": { "amount": needs.len(), "size": total_size } }),
        )?;
        download_files(&app, &client, &config.root, &needs, category).await?;
    }
    apply_runtime_links(&config.root, &java_links)?;
    files.extend(
        java_links
            .iter()
            .map(|link| game_file_from_relative(&link.path, "JAVA")),
    );

    write_json(
        &config
            .root
            .join("versions")
            .join(&config.version)
            .join(format!("{}.json", config.version)),
        &version,
    )?;
    write_json(
        &config.root.join("assets/indexes").join(format!(
            "{}.json",
            string_at(&version, &["assets"]).unwrap_or("legacy")
        )),
        &assets_index,
    )?;
    if !loader_manifest.is_null() {
        let loader_id = string_at(&loader_manifest, &["id"]).unwrap_or(&config.version);
        write_json(
            &config
                .root
                .join("versions")
                .join(loader_id)
                .join(format!("{loader_id}.json")),
            &loader_manifest,
        )?;
    }
    files.push(GameFile {
        name: format!(
            "{}.json",
            string_at(&version, &["assets"]).unwrap_or("legacy")
        ),
        path: "assets/indexes/".into(),
        url: String::new(),
        size: None,
        sha1: None,
        kind: "OTHER".into(),
        executable: false,
        extra: None,
    });

    emit(
        &app,
        "game:launch_install_loader",
        &json!({
            "version": config.loader_version,
            "loader": { "loader": config.loader, "version": config.loader_version }
        }),
    )?;
    let extracted = install_loader(
        &app,
        &config,
        installer.as_ref(),
        &install_profile,
        &version,
    )?;
    files.extend(extracted);

    emit(&app, "game:launch_patch_loader", &())?;
    let patched = run_loader_processors(&app, &config, &version, &install_profile).await?;
    files.extend(patched);

    emit(&app, "game:launch_extract_natives", &())?;
    let native_files = extract_natives(&app, &config, &version, &loader_manifest, &libraries)?;
    files.extend(native_files);

    emit(&app, "game:launch_copy_assets", &())?;
    let copied_assets = copy_legacy_assets(&app, &config, &version, &assets_index)?;
    files.extend(copied_assets);
    files.extend(make_manifest_file_entries(&version, &config));
    if !loader_manifest.is_null() {
        files.extend(make_manifest_file_entries(&loader_manifest, &config));
    }

    let mods_directory = mods_directory_relative(&config);
    if config.modpack_url.is_some() {
        sync_mod_files(&config.root, &mods_directory, &modpack)?;
    }

    emit(&app, "game:launch_clean", &())?;
    let ignored = vec![
        "config/".to_owned(),
        "saves/".to_owned(),
        "options.txt".to_owned(),
        mods_directory,
    ];
    clean_game_directory(&app, &config.root, &files, &ignored)?;

    emit(&app, "game:launch_check_java", &())?;
    let java_path = get_java_path(&config, &payload.settings.java, &version)?;
    let java_info = check_java(&java_path).await?;
    emit(&app, "game:java_info", &java_info)?;

    let args = make_launch_args(
        &config,
        &payload.account,
        &payload.settings,
        &version,
        &loader_manifest,
        &libraries,
        &injector_files,
    )?;
    let hidden_args = redact_args(&args);
    emit(
        &app,
        "game:launch_debug",
        &format!("Launching Minecraft with args: {}", hidden_args.join(" ")),
    )?;
    emit(
        &app,
        "game:launch_launch",
        &json!({
            "minecraft": {
                "version": &config.version,
                "loader": { "loader": &config.loader, "version": &config.loader_version }
            },
            "profile": { "slug": &config.profile_slug },
            "memory": {
                "min": (payload.settings.memory.min * 1024.0) as u64,
                "max": (payload.settings.memory.max * 1024.0) as u64
            },
            "java": &java_info
        }),
    )?;
    emit(&app, "game:launched", &())?;
    if let Err(error) = crate::admin::stats_record(
        "launch".into(),
        json!({
            "version": &config.version,
            "loader": &config.loader,
            "loaderVersion": &config.loader_version,
            "profile": &config.profile_slug,
            "accountType": &payload.account.meta.account_type
        }),
    )
    .await
    {
        eprintln!("Could not record Minecraft launch statistics: {error}");
    }

    run_java_process(&app, &config, &payload, &java_path, &args, &java_info).await
}

async fn load_game_config(
    app: &AppHandle,
    payload: &GameLaunchPayload,
    slug: &str,
) -> Result<GameConfig, String> {
    let base_url = ADMINTOOL_URL.trim_end_matches('/').to_owned();
    let client = Client::new();
    let loader_url = format!("{base_url}/api/loader/{slug}");
    let mut request = client.get(&loader_url);
    if let Some(token) = payload.token.as_deref().filter(|token| !token.is_empty()) {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("Failed to fetch loader configuration: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "AdminTool returned HTTP {} while resolving the profile",
            response.status()
        ));
    }
    let loader_info: Value = response.json().await.map_err(|error| error.to_string())?;
    let mc_version = string_at(&loader_info, &["minecraftVersion"])
        .ok_or_else(|| {
            "AdminTool loader configuration did not include a Minecraft version".to_owned()
        })?
        .to_owned();
    let loader = string_at(&loader_info, &["type"])
        .unwrap_or("VANILLA")
        .to_ascii_lowercase();
    let loader_version = string_at(&loader_info, &["loaderVersion"])
        .filter(|version| !version.is_empty())
        .unwrap_or(&mc_version)
        .to_owned();
    let manifest_url = loader_info
        .pointer("/file/url")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(PathBuf::from))
        .ok_or_else(|| "Could not locate the user home directory".to_owned())?;
    let platform = env::consts::OS;
    let app_data = if platform == "windows" {
        env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.clone())
    } else if platform == "macos" {
        home.join("Library/Application Support")
    } else {
        home
    };
    let root_name: String = "goldfrite"
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let root_name = if platform == "macos" {
        root_name
    } else {
        format!(".{root_name}")
    };
    let mut root = app_data.join(root_name);
    let storage = StorageMode::Isolated;
    if !slug.is_empty() && storage == StorageMode::Isolated {
        root.push(slug);
    }
    let _ = app; // The game directory follows EML-Lib's per-platform root rather than app config.

    Ok(GameConfig {
        base_url: base_url.clone(),
        root,
        profile_slug: slug.to_owned(),
        profile_token: payload.token.clone(),
        storage,
        version: mc_version,
        loader,
        loader_version,
        loader_manifest_url: manifest_url,
        modpack_url: Some(format!("{base_url}/api/files-updater/{slug}")),
        extra_args: Vec::new(),
    })
}

async fn fetch_version_manifest(client: &Client, requested: &str) -> Result<Value, String> {
    let index = fetch_json(client, VERSION_MANIFEST_URL).await?;
    let version_id = match requested {
        "latest_release" => string_at(&index, &["latest", "release"])
            .ok_or_else(|| "Version index has no latest release".to_owned())?,
        "latest_snapshot" => string_at(&index, &["latest", "snapshot"])
            .ok_or_else(|| "Version index has no latest snapshot".to_owned())?,
        value => value,
    };
    let version_url = index
        .get("versions")
        .and_then(Value::as_array)
        .and_then(|versions| {
            versions
                .iter()
                .find(|version| string_at(version, &["id"]) == Some(version_id))
        })
        .and_then(|version| version.get("url"))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Minecraft version {version_id} was not found"))?;
    let manifest = fetch_json(client, version_url).await?;
    Ok(manifest)
}

async fn fetch_loader_manifest(
    client: &Client,
    config: &GameConfig,
    minecraft: &Value,
    installer: Option<&InstallerInfo>,
    install_profile: &Value,
) -> Result<Value, String> {
    if let Some(url) = config.loader_manifest_url.as_deref() {
        return fetch_json(client, url).await;
    }
    match config.loader.as_str() {
        "vanilla" => Ok(Value::Null),
        "fabric" | "quilt" => {
            let (base, api) = if config.loader == "fabric" {
                ("https://meta.fabricmc.net", "v2")
            } else {
                ("https://meta.quiltmc.org", "v3")
            };
            let url = format!(
                "{base}/{api}/versions/loader/{}/{}{}",
                string_at(minecraft, &["id"]).unwrap_or_default(),
                config.loader_version,
                "/profile/json"
            );
            fetch_json(client, &url).await
        }
        "forge" | "neoforge" => {
            let installer = installer.ok_or("Forge/NeoForge installer is missing")?;
            if install_profile.get("install").is_some() {
                return Ok(install_profile
                    .get("versionInfo")
                    .cloned()
                    .unwrap_or(Value::Null));
            }
            let manifest_name = string_at(install_profile, &["json"])
                .map(Path::new)
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                .ok_or("Forge install profile did not provide a version JSON path")?;
            read_installer_json(config, installer, manifest_name)
        }
        other => Err(format!("Unsupported Minecraft loader: {other}")),
    }
}

async fn get_installer(
    client: &Client,
    config: &GameConfig,
) -> Result<Option<InstallerInfo>, String> {
    if !matches!(config.loader.as_str(), "forge" | "neoforge") {
        return Ok(None);
    }
    let (name, group, artifact, repository, extension) = if config.loader == "forge" {
        let meta = fetch_json(
            client,
            &format!(
                "https://files.minecraftforge.net/net/minecraftforge/forge/{}/meta.json",
                config.loader_version
            ),
        )
        .await?;
        let classifiers = meta
            .get("classifiers")
            .and_then(Value::as_object)
            .ok_or("Forge artifact metadata did not contain classifiers")?;
        let classifier = if classifiers.contains_key("installer") {
            "installer"
        } else if classifiers.contains_key("client") {
            "client"
        } else {
            "universal"
        };
        let extension = classifiers
            .get(classifier)
            .and_then(Value::as_object)
            .and_then(|entries| entries.keys().next())
            .map(String::as_str)
            .unwrap_or("jar");
        (
            format!("forge-{}-{classifier}.{extension}", config.loader_version),
            "net/minecraftforge",
            "forge",
            "https://maven.minecraftforge.net",
            extension.to_owned(),
        )
    } else {
        (
            format!("neoforge-{}-installer.jar", config.loader_version),
            "net/neoforged",
            "neoforge",
            "https://maven.neoforged.net/releases",
            "jar".to_owned(),
        )
    };
    let path = format!("versions/{}/", config.version);
    let url = format!(
        "{repository}/{group}/{artifact}/{}/{artifact}-{}-{}.{}",
        config.loader_version,
        config.loader_version,
        if extension == "jar" {
            "installer"
        } else {
            extension.as_str()
        },
        extension
    );
    let checksum = fetch_optional_text(client, &format!("{url}.sha1")).await;
    let size = client
        .head(&url)
        .send()
        .await
        .ok()
        .and_then(|response| response.content_length());
    let format = if name.contains("-installer.") {
        "INSTALLER"
    } else if name.contains("-client.") {
        "CLIENT"
    } else {
        "UNIVERSAL"
    };
    Ok(Some(InstallerInfo {
        file: GameFile {
            name,
            path,
            url,
            size,
            sha1: checksum,
            kind: "OTHER".into(),
            executable: false,
            extra: None,
        },
        format: format.into(),
    }))
}

fn read_installer_json(
    config: &GameConfig,
    installer: &InstallerInfo,
    filename: &str,
) -> Result<Value, String> {
    let path = safe_join(
        &config.root,
        &format!("{}{}", installer.file.path, installer.file.name),
    )?;
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|error| error.to_string())?;
    let mut entry = archive
        .by_name(filename)
        .map_err(|error| format!("{filename} was not found in the loader installer: {error}"))?;
    let mut contents = String::new();
    entry
        .read_to_string(&mut contents)
        .map_err(|error| error.to_string())?;
    serde_json::from_str(&contents).map_err(|error| error.to_string())
}

async fn fetch_modpack_files(
    client: &Client,
    config: &GameConfig,
) -> Result<Vec<GameFile>, String> {
    let Some(url) = config.modpack_url.as_deref() else {
        return Ok(Vec::new());
    };
    let mut request = client.get(url);
    if let Some(token) = config.profile_token.as_deref() {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("Failed to fetch modpack file manifest: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Failed to fetch modpack file manifest: HTTP {}",
            response.status()
        ));
    }
    let payload: Value = response.json().await.map_err(|error| error.to_string())?;
    let mut files = payload
        .get("files")
        .and_then(Value::as_array)
        .ok_or("AdminTool file updater did not return a files array")?
        .iter()
        .filter_map(parse_game_file)
        .collect::<Vec<_>>();
    if config.storage == StorageMode::Shared && !config.profile_slug.is_empty() {
        for file in &mut files {
            file.path = format!("{}/{}", config.profile_slug, file.path);
        }
    }
    Ok(files)
}

fn mods_directory_relative(config: &GameConfig) -> String {
    if config.storage == StorageMode::Shared && !config.profile_slug.is_empty() {
        format!("{}/mods", config.profile_slug)
    } else {
        "mods".into()
    }
}

fn sync_mod_files(
    root: &Path,
    mods_directory: &str,
    modpack_files: &[GameFile],
) -> Result<(), String> {
    let directory = safe_join(root, mods_directory)?;
    let metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "Could not inspect mods directory {}: {error}",
                directory.display()
            ))
        }
    };
    if !metadata.file_type().is_dir() {
        return Err(format!(
            "Mods path is not a directory: {}",
            directory.display()
        ));
    }

    let mods_directory = mods_directory.replace('\\', "/");
    let expected = modpack_files
        .iter()
        .filter(|file| {
            file.kind != "FOLDER"
                && file.path.replace('\\', "/").trim_end_matches('/') == mods_directory
                && !file.name.is_empty()
                && !file.name.contains('/')
                && !file.name.contains('\\')
        })
        .map(|file| file.name.as_str())
        .collect::<HashSet<_>>();

    for entry in fs::read_dir(&directory).map_err(|error| {
        format!(
            "Could not read mods directory {}: {error}",
            directory.display()
        )
    })? {
        let entry = entry.map_err(|error| error.to_string())?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            continue;
        }
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| expected.contains(name)) {
            continue;
        }
        fs::remove_file(entry.path()).map_err(|error| {
            format!(
                "Could not remove stale mod file {}: {error}",
                entry.path().display()
            )
        })?;
    }
    Ok(())
}

async fn fetch_asset_index(
    client: &Client,
    minecraft: &Value,
    loader: &Value,
) -> Result<Value, String> {
    let url = loader
        .pointer("/assetIndex/url")
        .or_else(|| minecraft.pointer("/assetIndex/url"))
        .and_then(Value::as_str)
        .ok_or("Minecraft manifest did not include an asset index URL")?;
    fetch_json(client, url).await
}

fn make_asset_files(index: &Value) -> Vec<GameFile> {
    index
        .get("objects")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(_, asset)| {
            let hash = string_at(asset, &["hash"])?;
            let size = asset.get("size").and_then(Value::as_u64);
            Some(GameFile {
                name: hash.to_owned(),
                path: format!("assets/objects/{}/", &hash[..2]),
                url: string_at(asset, &["url"])
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        format!(
                            "https://resources.download.minecraft.net/{}/{}",
                            &hash[..2],
                            hash
                        )
                    }),
                size,
                sha1: Some(hash.to_owned()),
                kind: "ASSET".into(),
                executable: false,
                extra: None,
            })
        })
        .collect()
}

async fn collect_libraries(
    client: &Client,
    manifest: &Value,
    config: &GameConfig,
    patches: &Value,
    extra: &str,
) -> Result<Vec<GameFile>, String> {
    let mut files = Vec::new();
    let libraries = manifest
        .get("libraries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for library in libraries {
        if !is_library_allowed(&library) {
            continue;
        }
        let native_spec = library.get("natives").and_then(Value::as_object);
        let (kind, artifact) = if let Some(natives) = native_spec {
            let os_name = minecraft_os();
            let Some(template) = natives.get(os_name).and_then(Value::as_str) else {
                continue;
            };
            let classifier = template.replace("${arch}", &runtime_arch());
            let artifact = library
                .pointer("/downloads/classifiers")
                .and_then(|classifiers| classifiers.get(&classifier))
                .cloned();
            let coord = string_at(&library, &["name"]).unwrap_or_default();
            let patch = find_patch(patches, coord, "NATIVE", Some(template));
            if patch.as_ref().is_some_and(Value::is_null) {
                continue;
            }
            ("NATIVE", patch.or(artifact))
        } else {
            let coord = string_at(&library, &["name"]).unwrap_or_default();
            let patch = find_patch(patches, coord, "LIBRARY", None);
            if patch.as_ref().is_some_and(Value::is_null) {
                continue;
            }
            (
                "LIBRARY",
                patch.or_else(|| library.pointer("/downloads/artifact").cloned()),
            )
        };
        let Some(name) = string_at(&library, &["name"]) else {
            continue;
        };
        let resolved = resolve_library_file(client, &library, config, artifact).await?;
        if let Some(mut file) = resolved {
            file.kind = kind.into();
            file.extra = Some(extra.to_owned());
            files.push(file);
        } else {
            let _ = name;
        }
    }

    if extra == "MINECRAFT" {
        let client_download = manifest
            .pointer("/downloads/client")
            .ok_or("Minecraft version manifest has no client jar")?;
        files.push(GameFile {
            name: format!("{}.jar", config.version),
            path: format!("versions/{}/", config.version),
            url: string_at(client_download, &["url"])
                .ok_or("Minecraft client jar URL is missing")?
                .to_owned(),
            size: client_download.get("size").and_then(Value::as_u64),
            sha1: string_at(client_download, &["sha1"]).map(str::to_owned),
            kind: "LIBRARY".into(),
            executable: false,
            extra: Some(extra.to_owned()),
        });
        files.push(GameFile {
            name: format!("{}.json", config.version),
            path: format!("versions/{}/", config.version),
            url: String::new(),
            size: None,
            sha1: None,
            kind: "OTHER".into(),
            executable: false,
            extra: Some(extra.to_owned()),
        });
    } else {
        let id = string_at(manifest, &["id"]).unwrap_or_default();
        if !id.is_empty() {
            files.push(GameFile {
                name: format!("{id}.json"),
                path: format!("versions/{id}/"),
                url: String::new(),
                size: None,
                sha1: None,
                kind: "OTHER".into(),
                executable: false,
                extra: Some(extra.to_owned()),
            });
        }
    }
    Ok(files)
}

async fn collect_install_libraries(
    client: &Client,
    install_profile: &Value,
    config: &GameConfig,
    patches: &Value,
) -> Result<Vec<GameFile>, String> {
    let Some(libraries) = install_profile.get("libraries").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut files = Vec::new();
    for library in libraries {
        if !is_library_allowed(library) {
            continue;
        }
        let Some(coord) = string_at(library, &["name"]) else {
            continue;
        };
        let patch = find_patch(patches, coord, "LIBRARY", None);
        if patch.as_ref().is_some_and(Value::is_null) {
            continue;
        }
        let artifact = patch.or_else(|| library.pointer("/downloads/artifact").cloned());
        if let Some(mut file) = resolve_library_file(client, library, config, artifact).await? {
            file.extra = Some("INSTALL".into());
            files.push(file);
        }
    }
    Ok(files)
}

async fn resolve_library_file(
    client: &Client,
    library: &Value,
    config: &GameConfig,
    artifact: Option<Value>,
) -> Result<Option<GameFile>, String> {
    let name = string_at(library, &["name"]).unwrap_or_default();
    let Some((group, artifact_name, version, extension, classifier)) = maven_parts(name) else {
        if let Some(artifact) = artifact {
            let path = string_at(&artifact, &["path"])
                .unwrap_or_default()
                .to_owned();
            let url = string_at(&artifact, &["url"])
                .unwrap_or_default()
                .to_owned();
            if path.is_empty() || url.is_empty() {
                return Ok(None);
            }
            let (path, filename) = split_relative_file(&path);
            return Ok(Some(GameFile {
                name: filename,
                path,
                url,
                size: artifact.get("size").and_then(Value::as_u64),
                sha1: string_at(&artifact, &["sha1"]).map(str::to_owned),
                kind: "LIBRARY".into(),
                executable: false,
                extra: None,
            }));
        }
        return Ok(None);
    };

    let mut relative = format!(
        "{}/{}/{}/{}-{}",
        group.replace('.', "/"),
        artifact_name,
        version,
        artifact_name,
        version
    );
    if !classifier.is_empty() {
        relative.push('-');
        relative.push_str(&classifier);
    }
    relative.push('.');
    relative.push_str(&extension);
    let fallback_name = Path::new(&relative)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();

    if let Some(artifact) = artifact {
        let raw_path = string_at(&artifact, &["path"])
            .unwrap_or(&relative)
            .to_owned();
        let (path, filename) = split_relative_file(&raw_path);
        let mut url = string_at(&artifact, &["url"])
            .unwrap_or_default()
            .to_owned();
        if url.is_empty() {
            if let Some(base) = string_at(library, &["url"]) {
                url = format!("{}/{}", base.trim_end_matches('/'), raw_path);
            }
        }
        return Ok(Some(GameFile {
            name: if filename.is_empty() {
                fallback_name
            } else {
                filename
            },
            path: if path.is_empty() {
                format!(
                    "libraries/{}/",
                    relative.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
                )
            } else {
                format!("libraries/{path}/")
            },
            url,
            size: artifact.get("size").and_then(Value::as_u64),
            sha1: string_at(&artifact, &["sha1"]).map(str::to_owned),
            kind: "LIBRARY".into(),
            executable: false,
            extra: None,
        }));
    }

    let direct_url = string_at(library, &["url"]);
    let (path, filename) = split_relative_file(&relative);
    let mut mirrors = Vec::new();
    if let Some(url) = direct_url {
        if url.ends_with(".jar") || url.ends_with(".zip") || url.ends_with(".lzma") {
            mirrors.push(url.to_owned());
        } else {
            mirrors.push(format!("{}/{}", url.trim_end_matches('/'), relative));
        }
    }
    let base_mirrors: &[&str] = match config.loader.as_str() {
        "forge" => &[
            "https://libraries.minecraft.net",
            "https://maven.minecraftforge.net",
            "https://files.minecraftforge.net/maven",
            "https://maven.creeperhost.net",
        ],
        "neoforge" => &[
            "https://libraries.minecraft.net",
            "https://maven.neoforged.net/releases",
            "https://repo1.maven.org/maven2",
        ],
        "fabric" => &["https://maven.fabricmc.net"],
        "quilt" => &["https://maven.quiltmc.org/repository/release"],
        _ => &["https://libraries.minecraft.net"],
    };
    mirrors.extend(base_mirrors.iter().map(|base| format!("{base}/{relative}")));
    let mut last_error = None;
    for url in mirrors {
        let size = client
            .head(&url)
            .send()
            .await
            .ok()
            .and_then(|response| response.content_length())
            .or_else(|| library.get("size").and_then(Value::as_u64));
        let sha1 = if let Some(checksum) = library
            .get("checksums")
            .and_then(Value::as_array)
            .and_then(|checksums| checksums.first())
            .and_then(Value::as_str)
        {
            Some(checksum.to_owned())
        } else if let Some(checksum) = fetch_optional_text(client, &format!("{url}.sha1")).await {
            Some(checksum)
        } else {
            None
        };
        if size.is_some() || sha1.is_some() {
            return Ok(Some(GameFile {
                name: filename,
                path: format!("libraries/{path}/"),
                url,
                size,
                sha1,
                kind: "LIBRARY".into(),
                executable: false,
                extra: None,
            }));
        }
        last_error = Some(format!("Could not retrieve metadata for library {name}"));
    }
    if let Some(error) = last_error {
        return Err(error);
    }
    Ok(None)
}

fn maven_parts(name: &str) -> Option<(String, String, String, String, String)> {
    let mut parts = name.split(':');
    let group = parts.next()?.to_owned();
    let artifact = parts.next()?.to_owned();
    let version_ext = parts.next()?;
    let classifier = parts.next().unwrap_or_default().to_owned();
    let (version, extension) = version_ext
        .split_once('@')
        .map(|(version, extension)| (version, extension))
        .unwrap_or((version_ext, "jar"));
    Some((
        group,
        artifact,
        version.to_owned(),
        extension.to_owned(),
        classifier,
    ))
}

fn split_relative_file(value: &str) -> (String, String) {
    let path = value.replace('\\', "/");
    match path.rsplit_once('/') {
        Some((directory, filename)) => (directory.to_owned(), filename.to_owned()),
        None => (String::new(), path),
    }
}

fn find_patch(
    patches: &Value,
    maven_name: &str,
    kind: &str,
    native_suffix: Option<&str>,
) -> Option<Value> {
    let (group, name, version, _, _) = maven_parts(maven_name)?;
    let version = version
        .split_once("-nightly-")
        .map(|(prefix, _)| format!("{prefix}-nightly-*"))
        .unwrap_or(version);
    let os = minecraft_os();
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86") {
        "ia32"
    } else {
        "x64"
    };
    let key = if kind == "NATIVE" {
        format!(
            "{os}:{arch}:{group}:{name}:{version}:{}",
            native_suffix.unwrap_or_default()
        )
    } else {
        format!("{os}:{arch}:{group}:{name}:{version}")
    };
    patches.get(key.as_str()).cloned()
}

fn minecraft_os() -> &'static str {
    match env::consts::OS {
        "windows" => "windows",
        "macos" => "osx",
        _ => "linux",
    }
}

fn runtime_arch() -> String {
    if cfg!(target_pointer_width = "32") {
        "32".into()
    } else {
        "64".into()
    }
}

fn is_library_allowed(library: &Value) -> bool {
    let Some(rules) = library.get("rules").and_then(Value::as_array) else {
        return true;
    };
    let mut allowed = false;
    for rule in rules {
        if rule_matches(rule) {
            allowed = string_at(rule, &["action"]) == Some("allow");
        }
    }
    allowed
}

fn rule_matches(rule: &Value) -> bool {
    let Some(os) = rule.get("os").and_then(Value::as_object) else {
        return true;
    };
    let os_name = os.get("name").and_then(Value::as_str);
    if os_name.is_some_and(|name| name != minecraft_os()) {
        return false;
    }
    let arch = os.get("arch").and_then(Value::as_str);
    if arch.is_some_and(|arch| arch != minecraft_arch()) {
        return false;
    }
    if let Some(regex) = os.get("version").and_then(Value::as_str) {
        let current = if env::consts::OS == "windows" {
            env::var("OS").unwrap_or_default()
        } else {
            String::new()
        };
        if !current.contains(regex) {
            return false;
        }
    }
    true
}

fn minecraft_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_pointer_width = "32") {
        "x86"
    } else {
        "x64"
    }
}

fn string_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    current.as_str()
}

async fn fetch_json(client: &Client, url: &str) -> Result<Value, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("GET {url} failed: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("GET {url} returned HTTP {status}: {body}"));
    }
    response
        .json()
        .await
        .map_err(|error| format!("Invalid JSON from {url}: {error}"))
}

async fn fetch_optional_text(client: &Client, url: &str) -> Option<String> {
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response
        .text()
        .await
        .ok()
        .map(|text| text.trim().to_owned())
}

fn safe_join(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative_path = Path::new(relative);
    if relative_path.is_absolute()
        || relative_path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(format!("Unsafe relative game path: {relative}"));
    }
    Ok(root.join(relative_path))
}

fn files_to_download(root: &Path, files: &[GameFile]) -> Result<Vec<GameFile>, String> {
    let mut result = Vec::new();
    for file in files {
        if file.url.is_empty() || file.kind == "FOLDER" {
            continue;
        }
        let relative = format!("{}{}", file.path, file.name);
        let target = safe_join(root, &relative)?;
        let needs_download = match fs::metadata(&target) {
            Ok(metadata) if metadata.is_file() => {
                if let Some(expected_hash) = file.sha1.as_deref().filter(|hash| !hash.is_empty()) {
                    sha1_file(&target)? != expected_hash
                } else {
                    false
                }
            }
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(format!("Could not inspect {}: {error}", target.display())),
        };
        if needs_download {
            result.push(file.clone());
        }
    }
    Ok(result)
}

fn sha1_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    let mut hasher = Sha1::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| format!("Could not hash {}: {error}", path.display()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(sha1_hex(hasher.finalize()))
}

fn sha1_hex(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

async fn download_files(
    app: &AppHandle,
    client: &Client,
    root: &Path,
    files: &[GameFile],
    download_type: &str,
) -> Result<(), String> {
    if files.is_empty() {
        emit(
            app,
            "game:download_end",
            &json!({ "downloaded": { "amount": 0, "size": 0 } }),
        )?;
        return Ok(());
    }
    let total = FileCount {
        amount: files.len(),
        size: files.iter().map(|file| file.size.unwrap_or_default()).sum(),
    };
    let downloaded = Arc::new(tokio::sync::Mutex::new(FileCount { amount: 0, size: 0 }));
    let semaphore = Arc::new(Semaphore::new(8));
    let mut tasks = tokio::task::JoinSet::new();
    for file in files.iter().cloned() {
        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|error| error.to_string())?;
        let client = client.clone();
        let root = root.to_path_buf();
        let app = app.clone();
        let downloaded = downloaded.clone();
        let total = total.clone();
        let kind = download_type.to_owned();
        tasks.spawn(async move {
            let _permit = permit;
            let mut last_error = String::new();
            for attempt in 0..=5 {
                match download_one(&client, &root, &file).await {
                    Ok(bytes) => {
                        let mut progress = downloaded.lock().await;
                        progress.amount += 1;
                        progress.size += bytes;
                        emit(
                            &app,
                            "game:download_progress",
                            &Progress {
                                total: total.clone(),
                                downloaded: progress.clone(),
                                speed: 0,
                                kind: kind.clone(),
                            },
                        )?;
                        return Ok::<(), String>(());
                    }
                    Err(error) => {
                        last_error = error;
                        if attempt < 5 {
                            sleep(Duration::from_secs((attempt + 1) as u64)).await;
                        }
                    }
                }
            }
            emit(
                &app,
                "game:download_error",
                &json!({
                    "filename": file.name,
                    "type": file.kind,
                    "message": last_error
                }),
            )?;
            Err(format!("Failed to download {}: {last_error}", file.name))
        });
    }
    while let Some(task) = tasks.join_next().await {
        match task {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tasks.abort_all();
                return Err(error);
            }
            Err(error) => {
                tasks.abort_all();
                return Err(format!("Download worker failed: {error}"));
            }
        }
    }
    let final_progress = downloaded.lock().await.clone();
    emit(
        app,
        "game:download_end",
        &json!({ "downloaded": final_progress }),
    )
}

async fn download_one(client: &Client, root: &Path, file: &GameFile) -> Result<u64, String> {
    let relative = format!("{}{}", file.path, file.name);
    let target = safe_join(root, &relative)?;
    let parent = target
        .parent()
        .ok_or_else(|| format!("Invalid destination path: {}", target.display()))?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|error| error.to_string())?;
    let response = client
        .get(&file.url)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(format!("Authentication rejected: HTTP {status} {body}"));
        }
        return Err(format!("HTTP {status}: {body}"));
    }
    let temp_path = target.with_extension("download-part");
    let mut output = tokio::fs::File::create(&temp_path)
        .await
        .map_err(|error| error.to_string())?;
    let mut stream = response.bytes_stream();
    let mut hasher = Sha1::new();
    let mut byte_count = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| error.to_string())?;
        hasher.update(&chunk);
        byte_count += chunk.len() as u64;
        tokio::io::AsyncWriteExt::write_all(&mut output, &chunk)
            .await
            .map_err(|error| error.to_string())?;
    }
    tokio::io::AsyncWriteExt::flush(&mut output)
        .await
        .map_err(|error| error.to_string())?;
    drop(output);
    if let Some(expected_hash) = file.sha1.as_deref().filter(|hash| !hash.is_empty()) {
        let actual = sha1_hex(hasher.finalize());
        if actual != expected_hash {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(format!(
                "SHA-1 mismatch for {} (expected {expected_hash}, got {actual})",
                file.name
            ));
        }
    }
    if target.exists() {
        tokio::fs::remove_file(&target)
            .await
            .map_err(|error| error.to_string())?;
    }
    tokio::fs::rename(&temp_path, &target)
        .await
        .map_err(|error| error.to_string())?;
    if file.executable {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = tokio::fs::metadata(&target)
                .await
                .map_err(|error| error.to_string())?;
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o755);
            tokio::fs::set_permissions(&target, permissions)
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(byte_count)
}

async fn fetch_java_files(
    client: &Client,
    minecraft: &Value,
    root: &Path,
) -> Result<(Vec<GameFile>, Vec<RuntimeLink>), String> {
    let java_version = string_at(minecraft, &["javaVersion", "component"]).unwrap_or("jre-legacy");
    let major_version = minecraft
        .pointer("/javaVersion/majorVersion")
        .and_then(Value::as_u64)
        .unwrap_or(8);
    let runtime_manifest = fetch_json(client, JAVA_RUNTIME_URL).await?;
    let platform_key = match (env::consts::OS, env::consts::ARCH) {
        ("windows", "x86_64") => "windows-x64",
        ("windows", "x86") => "windows-x86",
        ("windows", "aarch64") => "windows-arm64",
        ("macos", "x86_64") => "mac-os",
        ("macos", "aarch64") => "mac-os-arm64",
        ("linux", "x86_64") => "linux",
        ("linux", "x86") => "linux-i386",
        _ => {
            return Err(format!(
                "Unsupported platform for bundled Java: {}-{}",
                env::consts::OS,
                env::consts::ARCH
            ))
        }
    };
    let platform = runtime_manifest
        .get(platform_key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("Java runtime manifest does not support {platform_key}"))?;
    let runtime = platform
        .get(java_version)
        .and_then(Value::as_array)
        .and_then(|entries| entries.first())
        .or_else(|| {
            platform.iter().find_map(|(name, entries)| {
                let version_matches = name
                    .split('.')
                    .next()
                    .and_then(|major| major.parse::<u64>().ok())
                    == Some(major_version);
                if version_matches {
                    entries.as_array().and_then(|entries| entries.first())
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| {
            format!("Java runtime {java_version} for Java {major_version} was not found")
        })?;
    let url =
        string_at(runtime, &["manifest", "url"]).ok_or("Java runtime manifest URL is missing")?;
    let manifest = fetch_json(client, url).await?;
    let manifest_files = manifest
        .get("files")
        .and_then(Value::as_object)
        .ok_or("Java runtime manifest has no files list")?;
    let mut files = Vec::new();
    let mut links = Vec::new();
    for (relative, info) in manifest_files {
        let file_type = string_at(info, &["type"]).unwrap_or_default();
        match file_type {
            "directory" => {
                let directory =
                    safe_join(root, &format!("runtime/jre-{major_version}/{relative}"))?;
                tokio::fs::create_dir_all(directory)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            "link" => {
                if let Some(target) = string_at(info, &["target"]) {
                    links.push(RuntimeLink {
                        path: format!("runtime/jre-{major_version}/{relative}"),
                        target: target.into(),
                        base: format!("runtime/jre-{major_version}"),
                    });
                }
            }
            "file" => {
                let raw = info.pointer("/downloads/raw");
                let Some(raw) = raw else {
                    continue;
                };
                let (path, name) = split_relative_file(relative);
                files.push(GameFile {
                    name,
                    path: format!("runtime/jre-{major_version}/{path}/"),
                    url: string_at(raw, &["url"]).unwrap_or_default().into(),
                    size: raw.get("size").and_then(Value::as_u64),
                    sha1: string_at(raw, &["sha1"]).map(str::to_owned),
                    kind: "JAVA".into(),
                    executable: info
                        .get("executable")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    extra: None,
                });
            }
            _ => {}
        }
    }
    Ok((files, links))
}

fn apply_runtime_links(root: &Path, links: &[RuntimeLink]) -> Result<(), String> {
    for link in links {
        let link_path = safe_join(root, &link.path)?;
        if let Some(parent) = link_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let target_path = safe_join(root, &format!("{}/{}", link.base, link.target))?;
        if link_path.exists() {
            fs::remove_file(&link_path).map_err(|error| error.to_string())?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target_path, &link_path)
            .map_err(|error| format!("Could not create runtime symlink: {error}"))?;
        #[cfg(windows)]
        fs::copy(&target_path, &link_path)
            .map_err(|error| format!("Could not copy runtime link target: {error}"))?;
    }
    Ok(())
}

fn get_logging_files(version: &Value) -> Vec<GameFile> {
    let Some(file) = version.pointer("/logging/client/file") else {
        return Vec::new();
    };
    let Some(name) = string_at(file, &["id"]) else {
        return Vec::new();
    };
    vec![GameFile {
        name: name.into(),
        path: String::new(),
        url: string_at(file, &["url"]).unwrap_or_default().into(),
        size: file.get("size").and_then(Value::as_u64),
        sha1: string_at(file, &["sha1"]).map(str::to_owned),
        kind: "CONFIG".into(),
        executable: false,
        extra: None,
    }]
}

fn parse_game_file(value: &Value) -> Option<GameFile> {
    let file: GameFile = serde_json::from_value(value.clone()).ok()?;
    Some(file)
}

fn make_manifest_file_entries(manifest: &Value, config: &GameConfig) -> Vec<GameFile> {
    let id = string_at(manifest, &["id"]).unwrap_or(&config.version);
    vec![GameFile {
        name: format!("{id}.json"),
        path: format!("versions/{id}/"),
        url: String::new(),
        size: None,
        sha1: None,
        kind: "OTHER".into(),
        executable: false,
        extra: None,
    }]
}

fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Invalid manifest path: {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let contents = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    fs::write(path, contents)
        .map_err(|error| format!("Could not write {}: {error}", path.display()))
}

fn emit<T: Serialize>(app: &AppHandle, event: &str, payload: &T) -> Result<(), String> {
    app.emit(event, payload)
        .map_err(|error| format!("Could not emit {event}: {error}"))
}

fn get_java_path(
    config: &GameConfig,
    java_setting: &str,
    minecraft: &Value,
) -> Result<PathBuf, String> {
    if java_setting == "system" {
        return Ok(PathBuf::from("java"));
    }
    if java_setting != "bundled" {
        return Ok(PathBuf::from(java_setting));
    }
    let major = minecraft
        .pointer("/javaVersion/majorVersion")
        .and_then(Value::as_u64)
        .unwrap_or(8);
    let executable = if env::consts::OS == "windows" {
        "java.exe"
    } else {
        "java"
    };
    Ok(config
        .root
        .join("runtime")
        .join(format!("jre-{major}"))
        .join("bin")
        .join(executable))
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct JavaInfo {
    version: String,
    arch: String,
}

async fn check_java(path: &Path) -> Result<JavaInfo, String> {
    let output = Command::new(path)
        .arg("-version")
        .output()
        .await
        .map_err(|error| {
            format!(
                "Java executable could not be started ({}): {error}",
                path.display()
            )
        })?;
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if !output.status.success() && text.is_empty() {
        return Err(format!("Java exited with status {}", output.status));
    }
    let version = text
        .split('"')
        .nth(1)
        .map(str::to_owned)
        .unwrap_or_else(|| "unknown".into());
    let arch = if text.contains("64-Bit") || text.contains("64-bit") {
        "64-bit"
    } else {
        "32-bit"
    };
    Ok(JavaInfo {
        version,
        arch: arch.into(),
    })
}

fn make_launch_args(
    config: &GameConfig,
    account: &Account,
    settings: &GameSettings,
    minecraft: &Value,
    loader_manifest: &Value,
    libraries: &[GameFile],
    injectors: &[GameFile],
) -> Result<Vec<String>, String> {
    let version_id = string_at(minecraft, &["id"]).unwrap_or(&config.version);
    let assets_id = string_at(minecraft, &["assets"]).unwrap_or("legacy");
    let assets_root = if assets_id == "legacy" || assets_id == "pre-1.6" {
        config.root.join("resources")
    } else {
        config.root.join("assets")
    };
    let game_dir = if config.storage == StorageMode::Shared && !config.profile_slug.is_empty() {
        config.root.join(&config.profile_slug)
    } else {
        config.root.clone()
    };
    let native_dir = config.root.join("bin").join(version_id);
    let classpath = make_classpath(&config.root, libraries);
    let jar_path = config
        .root
        .join("versions")
        .join(version_id)
        .join(format!("{version_id}.jar"));
    let mut args = Vec::new();
    let user_type = if version_id.starts_with("1.16") && account.meta.account_type == "msa" {
        "Xbox"
    } else if account.meta.account_type == "yggdrasil" {
        "Mojang"
    } else if account.meta.account_type == "crack" {
        "legacy"
    } else {
        &account.meta.account_type
    };
    if let Some(injector) = injectors.first() {
        args.push("-Djava.net.preferIPv4Stack=true".into());
        args.push(format!(
            "-javaagent:{}={}",
            config
                .root
                .join(&injector.path)
                .join(&injector.name)
                .display(),
            account.meta.url.as_deref().unwrap_or_default()
        ));
    }
    let jvm_arguments = combined_arguments(minecraft, loader_manifest, "jvm");
    if !jvm_arguments.is_empty() {
        for value in jvm_arguments {
            append_argument_value(&mut args, &value);
        }
    } else {
        args.extend([
            format!("-Djava.library.path={}", native_dir.display()),
            format!(
                "-Dminecraft.launcher.brand={}-launcher",
                config.root.display()
            ),
            "-Dminecraft.launcher.version=2".into(),
            format!(
                "-Dminecraft.client.jar={}",
                config
                    .root
                    .join("versions")
                    .join(version_id)
                    .join(format!("{version_id}.jar"))
                    .display()
            ),
            "-cp".into(),
            classpath.clone(),
        ]);
        if env::consts::OS == "windows" {
            args.extend([
                "-Dos.name=Windows 10".into(),
                "-Dos.version=10.0".into(),
                "-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump".into(),
            ]);
        }
        if cfg!(target_pointer_width = "32") {
            args.push("-Xss1M".into());
        }
    }
    if matches!(
        minecraft
            .pointer("/javaVersion/majorVersion")
            .and_then(Value::as_u64),
        Some(16 | 17)
    ) {
        args.push("-Dlog4j2.formatMsgNoLookups=true".into());
    }
    if let Some(logging) = string_at(minecraft, &["logging", "client", "argument"]) {
        if let Some(file_id) = string_at(minecraft, &["logging", "client", "file", "id"]) {
            args.push(logging.replace("${path}", file_id));
        }
    }
    args.extend([
        format!("-Xmx{}M", (settings.memory.max * 1024.0) as u64),
        format!("-Xms{}M", (settings.memory.min * 1024.0) as u64),
        "-Dfml.ignoreInvalidMinecraftCertificates=true".into(),
    ]);
    let jvm_substitutions = [
        (
            "${natives_directory}",
            native_dir.to_string_lossy().to_string(),
        ),
        (
            "${library_directory}",
            config.root.join("libraries").to_string_lossy().to_string(),
        ),
        (
            "${root_directory}",
            config.root.to_string_lossy().to_string(),
        ),
        (
            "${launcher_name}",
            format!("{}-launcher", config.root.display()),
        ),
        ("${launcher_version}", "2".to_owned()),
        ("${version_name}", version_id.to_owned()),
        ("${jar_path}", jar_path.to_string_lossy().to_string()),
        ("${classpath}", classpath.clone()),
        (
            "${max_memory}",
            ((settings.memory.max * 1024.0) as u64).to_string(),
        ),
        (
            "${min_memory}",
            ((settings.memory.min * 1024.0) as u64).to_string(),
        ),
        (
            "${classpath_separator}",
            if cfg!(windows) {
                ";".into()
            } else {
                ":".into()
            },
        ),
        (
            "${clientid}",
            if account.client_token.is_empty() {
                account.access_token.clone()
            } else {
                account.client_token.clone()
            },
        ),
        ("${auth_player_name}", account.name.clone()),
        ("${auth_uuid}", account.uuid.clone()),
        ("${auth_access_token}", account.access_token.clone()),
        ("${auth_session}", account.access_token.clone()),
        ("${user_type}", user_type.to_owned()),
        (
            "${auth_xuid}",
            account
                .xbox
                .as_ref()
                .filter(|xbox| !xbox.xuid.is_empty())
                .map(|xbox| xbox.xuid.clone())
                .unwrap_or_else(|| account.access_token.clone()),
        ),
        (
            "${user_properties}",
            serde_json::to_string(account.user_properties.as_ref().unwrap_or(&Value::Null))
                .map_err(|error| error.to_string())?,
        ),
        (
            "${game_directory}",
            game_dir
                .to_str()
                .ok_or("Invalid game directory")?
                .to_owned(),
        ),
        (
            "${assets_root}",
            assets_root
                .to_str()
                .ok_or("Invalid asset directory")?
                .to_owned(),
        ),
        ("${assets_index_name}", assets_id.to_owned()),
        ("${game_assets}", assets_root.to_string_lossy().to_string()),
        (
            "${version_type}",
            string_at(minecraft, &["type"])
                .unwrap_or("release")
                .to_owned(),
        ),
        ("${resolution_width}", settings.resolution.width.to_string()),
        (
            "${resolution_height}",
            settings.resolution.height.to_string(),
        ),
    ];
    for argument in &mut args {
        for (placeholder, value) in jvm_substitutions.iter() {
            *argument = argument.replace(placeholder, value);
        }
    }

    let mut game_args = config.extra_args.clone();
    for argument in combined_arguments(minecraft, loader_manifest, "game") {
        append_argument_value(&mut game_args, &argument);
    }
    if settings.resolution.fullscreen {
        game_args.push("--fullscreen".into());
    } else {
        game_args.extend([
            "--width".into(),
            settings.resolution.width.to_string(),
            "--height".into(),
            settings.resolution.height.to_string(),
        ]);
    }
    let substitutions = [
        (
            "${clientid}",
            if account.client_token.is_empty() {
                account.access_token.clone()
            } else {
                account.client_token.clone()
            },
        ),
        (
            "${auth_xuid}",
            account
                .xbox
                .as_ref()
                .filter(|xbox| !xbox.xuid.is_empty())
                .map(|xbox| xbox.xuid.clone())
                .unwrap_or_else(|| account.access_token.clone()),
        ),
        ("${auth_player_name}", account.name.clone()),
        ("${auth_uuid}", account.uuid.clone()),
        ("${auth_access_token}", account.access_token.clone()),
        ("${user_type}", user_type.to_owned()),
        ("${version_name}", version_id.to_owned()),
        (
            "${game_directory}",
            game_dir
                .to_str()
                .ok_or("Invalid game directory")?
                .to_owned(),
        ),
        (
            "${assets_root}",
            assets_root
                .to_str()
                .ok_or("Invalid asset directory")?
                .to_owned(),
        ),
        ("${assets_index_name}", assets_id.to_owned()),
        (
            "${version_type}",
            string_at(minecraft, &["type"])
                .unwrap_or("release")
                .to_owned(),
        ),
        ("${resolution_width}", settings.resolution.width.to_string()),
        (
            "${resolution_height}",
            settings.resolution.height.to_string(),
        ),
        ("${auth_session}", account.access_token.clone()),
        (
            "${user_properties}",
            serde_json::to_string(account.user_properties.as_ref().unwrap_or(&Value::Null))
                .map_err(|error| error.to_string())?,
        ),
        ("${game_assets}", assets_root.to_string_lossy().to_string()),
    ];
    for argument in &mut game_args {
        for (placeholder, value) in substitutions.iter() {
            *argument = argument.replace(placeholder, value);
        }
    }
    if let Some(main_class) =
        string_at(loader_manifest, &["mainClass"]).or_else(|| string_at(minecraft, &["mainClass"]))
    {
        args.push(main_class.into());
    } else {
        return Err("Minecraft launch manifest did not contain a main class".into());
    }
    args.extend(dedupe_game_args(game_args));
    Ok(args)
}

fn combined_arguments(minecraft: &Value, loader: &Value, kind: &str) -> Vec<Value> {
    let mut result = Vec::new();
    for manifest in [minecraft, loader] {
        if let Some(arguments) = manifest
            .pointer(&format!("/arguments/{kind}"))
            .and_then(Value::as_array)
        {
            for argument in arguments {
                if argument_allowed(argument) {
                    if let Some(value) = argument.get("value") {
                        match value {
                            Value::Array(values) => result.extend(values.iter().cloned()),
                            value => result.push(value.clone()),
                        }
                    } else {
                        result.push(argument.clone());
                    }
                }
            }
        } else if kind == "game" {
            if let Some(arguments) = string_at(manifest, &["minecraftArguments"]) {
                result.extend(
                    arguments
                        .split_whitespace()
                        .map(|part| Value::String(part.to_owned())),
                );
            }
        }
    }
    result
}

fn argument_allowed(argument: &Value) -> bool {
    let Some(rules) = argument.get("rules").and_then(Value::as_array) else {
        return true;
    };
    let mut allowed = false;
    for rule in rules {
        if rule_matches(rule) {
            if rule.get("features").is_some() {
                allowed = false;
            } else {
                allowed = string_at(rule, &["action"]) == Some("allow");
            }
        }
    }
    allowed
}

fn append_argument_value(args: &mut Vec<String>, value: &Value) {
    match value {
        Value::String(value) => args.push(value.clone()),
        Value::Number(value) => args.push(value.to_string()),
        Value::Bool(value) => args.push(value.to_string()),
        Value::Array(values) => {
            for value in values {
                append_argument_value(args, value);
            }
        }
        _ => {}
    }
}

fn make_classpath(root: &Path, libraries: &[GameFile]) -> String {
    let mut libraries = libraries
        .iter()
        .filter(|file| file.kind == "LIBRARY" && file.extra.as_deref() != Some("INSTALL"))
        .cloned()
        .collect::<Vec<_>>();
    libraries.sort_by(|left, right| {
        let group_left = library_group_key(left);
        let group_right = library_group_key(right);
        group_left
            .cmp(&group_right)
            .then_with(|| version_order(&left.name, &right.name))
    });
    let mut classpath = Vec::new();
    let mut seen = HashSet::new();
    for library in libraries {
        let path = root.join(&library.path).join(&library.name);
        if seen.insert(path.clone()) {
            classpath.push(path.to_string_lossy().to_string());
        }
    }
    if cfg!(windows) {
        classpath.join(";")
    } else {
        classpath.join(":")
    }
}

fn library_group_key(file: &GameFile) -> String {
    let path = file.path.replace('\\', "/");
    path.rsplit_once('/')
        .map(|(directory, _)| directory.to_owned())
        .unwrap_or(path)
}

fn version_order(left: &str, right: &str) -> std::cmp::Ordering {
    let parse = |value: &str| {
        value
            .split(|character: char| !character.is_ascii_digit())
            .filter_map(|part| part.parse::<u64>().ok())
            .collect::<Vec<_>>()
    };
    parse(left).cmp(&parse(right))
}

fn dedupe_game_args(args: Vec<String>) -> Vec<String> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let next = args.get(index + 1);
        let is_flag = arg.starts_with("--") || arg.starts_with("-D");
        let key = if is_flag {
            next.filter(|value| !value.starts_with('-'))
                .map(|value| format!("{arg}={value}"))
                .unwrap_or_else(|| arg.clone())
        } else {
            arg.clone()
        };
        if seen.insert(key) {
            result.push(arg.clone());
            if is_flag && next.is_some_and(|value| !value.starts_with('-')) {
                index += 1;
                result.push(args[index].clone());
            }
        } else if is_flag && next.is_some_and(|value| !value.starts_with('-')) {
            index += 1;
        }
        index += 1;
    }
    result
}

fn redact_args(args: &[String]) -> Vec<String> {
    let mut redacted = args.to_vec();
    for flag in ["--accessToken", "--clientId", "--uuid", "--auth_xuid"] {
        if let Some(index) = redacted.iter().position(|arg| arg == flag) {
            if let Some(value) = redacted.get_mut(index + 1) {
                *value = "**********".into();
            }
        }
    }
    redacted
}

fn install_loader(
    app: &AppHandle,
    config: &GameConfig,
    installer: Option<&InstallerInfo>,
    install_profile: &Value,
    minecraft: &Value,
) -> Result<Vec<GameFile>, String> {
    let Some(installer) = installer else {
        return Ok(Vec::new());
    };
    if installer.format != "INSTALLER" {
        return merge_loader_jar(app, config, installer, minecraft);
    }

    let profile = install_profile.get("install").unwrap_or(install_profile);
    let mut created = Vec::new();
    let installer_path = safe_join(
        &config.root,
        &format!("{}{}", installer.file.path, installer.file.name),
    )?;
    let file = fs::File::open(&installer_path).map_err(|error| error.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|error| error.to_string())?;
    let path_coordinate =
        string_at(profile, &["path"]).or_else(|| string_at(install_profile, &["path"]));

    if let Some(file_path) = string_at(profile, &["filePath"]) {
        if let Some(coordinate) = path_coordinate {
            if let Some(entry) = archive.by_name(file_path).ok() {
                let relative = format!(
                    "libraries/{}/{}",
                    maven_path(coordinate),
                    maven_name(coordinate)
                );
                let target = safe_join(&config.root, &relative)?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                }
                let mut entry = entry;
                let mut output = fs::File::create(&target).map_err(|error| error.to_string())?;
                std::io::copy(&mut entry, &mut output).map_err(|error| error.to_string())?;
                let (path, name) = split_relative_file(&relative);
                created.push(GameFile {
                    name,
                    path: format!("{path}/"),
                    url: String::new(),
                    size: fs::metadata(&target).ok().map(|metadata| metadata.len()),
                    sha1: None,
                    kind: "LIBRARY".into(),
                    executable: false,
                    extra: Some("LOADER".into()),
                });
                emit(
                    app,
                    "game:extract_progress",
                    &json!({ "filename": file_path }),
                )?;
            }
        }
    } else if let Some(coordinate) = path_coordinate {
        let wanted = maven_path(coordinate);
        let mut entries_to_extract = Vec::new();
        for index in 0..archive.len() {
            let entry = archive.by_index(index).map_err(|error| error.to_string())?;
            let name = entry.name().to_owned();
            if name.contains(&format!("maven/{wanted}/"))
                && (name.ends_with(".jar") || name.ends_with(".lzma"))
            {
                entries_to_extract.push(name);
            }
        }
        for entry_name in entries_to_extract {
            let mut entry = archive
                .by_name(&entry_name)
                .map_err(|error| error.to_string())?;
            let filename = Path::new(&entry_name)
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("Invalid installer entry name")?
                .to_owned();
            let relative = format!("libraries/{wanted}/{filename}");
            let target = safe_join(&config.root, &relative)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            let mut output = fs::File::create(&target).map_err(|error| error.to_string())?;
            std::io::copy(&mut entry, &mut output).map_err(|error| error.to_string())?;
            let (path, name) = split_relative_file(&relative);
            created.push(GameFile {
                name,
                path: format!("{path}/"),
                url: String::new(),
                size: fs::metadata(&target).ok().map(|metadata| metadata.len()),
                sha1: None,
                kind: "LIBRARY".into(),
                executable: false,
                extra: Some(
                    if entry_name.ends_with(".lzma") {
                        "INSTALL"
                    } else {
                        "LOADER"
                    }
                    .into(),
                ),
            });
            emit(
                app,
                "game:extract_progress",
                &json!({ "filename": Path::new(&entry_name).file_name().unwrap_or_default().to_string_lossy() }),
            )?;
        }
    }

    if install_profile.get("processors").is_some() {
        if let Some(coordinate) = path_coordinate.or_else(|| string_at(install_profile, &["path"]))
        {
            let relative = format!(
                "libraries/{}/{}",
                maven_path(coordinate),
                maven_name(coordinate).replace(".jar", "-clientdata.lzma")
            );
            if let Ok(mut entry) = archive.by_name("data/client.lzma") {
                let target = safe_join(&config.root, &relative)?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                }
                let mut output = fs::File::create(&target).map_err(|error| error.to_string())?;
                std::io::copy(&mut entry, &mut output).map_err(|error| error.to_string())?;
                let (path, name) = split_relative_file(&relative);
                created.push(GameFile {
                    name,
                    path: format!("{path}/"),
                    url: String::new(),
                    size: fs::metadata(&target).ok().map(|metadata| metadata.len()),
                    sha1: None,
                    kind: "OTHER".into(),
                    executable: false,
                    extra: None,
                });
            }
        }
    }

    if let Some(raw) = install_profile
        .pointer("/data/PATCHED/client")
        .and_then(Value::as_str)
    {
        if raw.starts_with('[') && raw.ends_with(']') {
            let coordinate = &raw[1..raw.len() - 1];
            created.push(GameFile {
                name: maven_name(coordinate),
                path: format!("libraries/{}/", maven_path(coordinate)),
                url: String::new(),
                size: None,
                sha1: None,
                kind: "LIBRARY".into(),
                executable: false,
                extra: Some("INSTALL".into()),
            });
        }
    }
    emit(app, "game:extract_end", &json!({ "amount": created.len() }))?;
    Ok(created)
}

fn merge_loader_jar(
    app: &AppHandle,
    config: &GameConfig,
    installer: &InstallerInfo,
    minecraft: &Value,
) -> Result<Vec<GameFile>, String> {
    let version = string_at(minecraft, &["id"]).unwrap_or(&config.version);
    let base_jar = config
        .root
        .join("versions")
        .join(version)
        .join(format!("{version}.jar"));
    let installer_path = safe_join(
        &config.root,
        &format!("{}{}", installer.file.path, installer.file.name),
    )?;
    let temp_path = base_jar.with_extension("patched.jar");
    let base_file = fs::File::open(&base_jar).map_err(|error| error.to_string())?;
    let mut base_archive = ZipArchive::new(base_file).map_err(|error| error.to_string())?;
    let installer_file = fs::File::open(&installer_path).map_err(|error| error.to_string())?;
    let mut installer_archive =
        ZipArchive::new(installer_file).map_err(|error| error.to_string())?;
    let installer_names = (0..installer_archive.len())
        .filter_map(|index| {
            installer_archive
                .by_index(index)
                .ok()
                .map(|entry| entry.name().to_owned())
        })
        .collect::<HashSet<_>>();
    let mut writer =
        ZipWriter::new(fs::File::create(&temp_path).map_err(|error| error.to_string())?);
    let options = SimpleFileOptions::default();
    let mut extracted = 0usize;
    for index in 0..base_archive.len() {
        let mut entry = base_archive
            .by_index(index)
            .map_err(|error| error.to_string())?;
        let name = entry.name().to_owned();
        if name.starts_with("META-INF/") || name.ends_with('/') || installer_names.contains(&name) {
            continue;
        }
        writer
            .start_file(name, options)
            .map_err(|error| error.to_string())?;
        std::io::copy(&mut entry, &mut writer).map_err(|error| error.to_string())?;
    }
    for index in 0..installer_archive.len() {
        let mut entry = installer_archive
            .by_index(index)
            .map_err(|error| error.to_string())?;
        let name = entry.name().to_owned();
        if name.ends_with('/') {
            continue;
        }
        writer
            .start_file(name.clone(), options)
            .map_err(|error| error.to_string())?;
        std::io::copy(&mut entry, &mut writer).map_err(|error| error.to_string())?;
        extracted += 1;
        emit(
            app,
            "game:extract_progress",
            &json!({ "filename": Path::new(&name).file_name().unwrap_or_default().to_string_lossy() }),
        )?;
    }
    writer.finish().map_err(|error| error.to_string())?;
    fs::remove_file(&base_jar).map_err(|error| error.to_string())?;
    fs::rename(&temp_path, &base_jar).map_err(|error| error.to_string())?;
    emit(app, "game:extract_end", &json!({ "amount": extracted }))?;
    Ok(Vec::new())
}

async fn run_loader_processors(
    app: &AppHandle,
    config: &GameConfig,
    minecraft: &Value,
    install_profile: &Value,
) -> Result<Vec<GameFile>, String> {
    let profile = install_profile.get("install").unwrap_or(install_profile);
    let Some(processors) = install_profile
        .get("processors")
        .or_else(|| profile.get("processors"))
        .and_then(Value::as_array)
    else {
        emit(app, "game:patch_end", &json!({ "amount": 0 }))?;
        return Ok(Vec::new());
    };
    let data = install_profile
        .get("data")
        .or_else(|| profile.get("data"))
        .cloned()
        .unwrap_or(Value::Null);
    let outputs = processor_outputs(processors, &data, config, minecraft)?;
    if !outputs.is_empty()
        && outputs
            .iter()
            .all(|path| safe_join(&config.root, path).is_ok_and(|path| path.exists()))
    {
        emit(app, "game:patch_end", &json!({ "amount": 0 }))?;
        return Ok(outputs
            .into_iter()
            .map(|path| game_file_from_relative(&path, "LIBRARY"))
            .collect());
    }

    let java = get_java_path(config, "bundled", minecraft)?;
    let mut count = 0usize;
    for processor in processors {
        if processor
            .get("sides")
            .and_then(Value::as_array)
            .is_some_and(|sides| !sides.iter().any(|side| side.as_str() == Some("client")))
        {
            continue;
        }
        if let Some(path) = processor_path(processor, &data, config, minecraft)? {
            if safe_join(&config.root, &path)?.exists() {
                continue;
            }
        }
        let jar_coord =
            string_at(processor, &["jar"]).ok_or("Forge processor has no jar coordinate")?;
        let jar_path = safe_join(
            &config.root,
            &format!(
                "libraries/{}/{}",
                maven_path(jar_coord),
                maven_name(jar_coord)
            ),
        )?;
        let main_class = jar_main_class(&jar_path)?;
        let mut classpath = vec![jar_path.to_string_lossy().to_string()];
        if let Some(paths) = processor.get("classpath").and_then(Value::as_array) {
            for path in paths {
                if let Some(coord) = path.as_str() {
                    classpath.push(
                        config
                            .root
                            .join("libraries")
                            .join(maven_path(coord))
                            .join(maven_name(coord))
                            .to_string_lossy()
                            .to_string(),
                    );
                }
            }
        }
        let mut args = vec![
            "-Xmx2G".into(),
            "-classpath".into(),
            classpath.join(if cfg!(windows) { ";" } else { ":" }),
            main_class,
        ];
        if let Some(processor_args) = processor.get("args").and_then(Value::as_array) {
            for arg in processor_args {
                let value = arg.as_str().ok_or("Invalid Forge processor argument")?;
                args.push(map_processor_arg(value, &data, config, minecraft)?);
            }
        }
        let output = Command::new(&java)
            .args(&args)
            .current_dir(&config.root)
            .output()
            .await
            .map_err(|error| format!("Failed to start Forge processor: {error}"))?;
        for line in String::from_utf8_lossy(&output.stdout)
            .lines()
            .chain(String::from_utf8_lossy(&output.stderr).lines())
        {
            emit(app, "game:patch_debug", &line)?;
        }
        if !output.status.success() {
            let message = format!("Forge processor exited with status {}", output.status);
            emit(
                app,
                "game:patch_error",
                &json!({ "filename": jar_path.file_name().unwrap_or_default().to_string_lossy(), "message": message }),
            )?;
            return Err(message);
        }
        count += 1;
        emit(
            app,
            "game:patch_progress",
            &json!({ "filename": jar_path.file_name().unwrap_or_default().to_string_lossy() }),
        )?;
    }
    emit(app, "game:patch_end", &json!({ "amount": count }))?;
    Ok(outputs
        .into_iter()
        .map(|path| game_file_from_relative(&path, "LIBRARY"))
        .collect())
}

fn processor_outputs(
    processors: &[Value],
    data: &Value,
    config: &GameConfig,
    minecraft: &Value,
) -> Result<Vec<String>, String> {
    let mut result = Vec::new();
    for processor in processors {
        if processor
            .get("sides")
            .and_then(Value::as_array)
            .is_some_and(|sides| !sides.iter().any(|side| side.as_str() == Some("client")))
        {
            continue;
        }
        if let Some(path) = processor_path(processor, data, config, minecraft)? {
            result.push(path);
        }
    }
    result.sort();
    result.dedup();
    Ok(result)
}

fn processor_path(
    processor: &Value,
    data: &Value,
    config: &GameConfig,
    minecraft: &Value,
) -> Result<Option<String>, String> {
    let Some(args) = processor.get("args").and_then(Value::as_array) else {
        return Ok(None);
    };
    for arg in args.iter().filter_map(Value::as_str) {
        let key = arg.trim_matches(|character| character == '{' || character == '}');
        if let Some(value) = data.get(key) {
            let path = value
                .get("client")
                .or_else(|| value.get("path"))
                .and_then(Value::as_str)
                .or_else(|| value.as_str());
            if let Some(path) = path {
                let clean = path.trim_start_matches('[').trim_end_matches(']');
                if clean.contains(':') {
                    return Ok(Some(format!(
                        "libraries/{}/{}",
                        maven_path(clean),
                        maven_name(clean)
                    )));
                }
                return Ok(Some(
                    map_processor_arg(path, data, config, minecraft)?
                        .trim_matches('"')
                        .to_owned(),
                ));
            }
        }
    }
    Ok(None)
}

fn map_processor_arg(
    arg: &str,
    data: &Value,
    config: &GameConfig,
    minecraft: &Value,
) -> Result<String, String> {
    let key = arg.trim_matches(|character| character == '{' || character == '}');
    if let Some(value) = data.get(key) {
        let mapped = value
            .get("client")
            .or_else(|| value.get("path"))
            .and_then(Value::as_str)
            .or_else(|| value.as_str());
        if let Some(mapped) = mapped {
            if key == "BINPATCH" {
                if let Some(coordinate) = string_at(value, &["client"])
                    .or_else(|| string_at(value, &["path"]))
                    .or_else(|| value.as_str())
                {
                    return Ok(format!(
                        "{}-clientdata.lzma",
                        config
                            .root
                            .join("libraries")
                            .join(maven_path(coordinate))
                            .join(maven_name(coordinate).trim_end_matches(".jar"))
                            .display()
                    ));
                }
            }
            if mapped.starts_with('[') && mapped.ends_with(']') {
                let coordinate = &mapped[1..mapped.len() - 1];
                return Ok(config
                    .root
                    .join("libraries")
                    .join(maven_path(coordinate))
                    .join(maven_name(coordinate))
                    .to_string_lossy()
                    .to_string());
            }
            return Ok(mapped.to_owned());
        }
    }
    let version_id = string_at(minecraft, &["id"]).unwrap_or(&config.version);
    let mapped = arg
        .replace("{SIDE}", "client")
        .replace(
            "{MINECRAFT_JAR}",
            &config
                .root
                .join("versions")
                .join(version_id)
                .join(format!("{version_id}.jar"))
                .to_string_lossy(),
        )
        .replace(
            "{MINECRAFT_VERSION}",
            &config
                .root
                .join("versions")
                .join(version_id)
                .join(format!("{version_id}.json"))
                .to_string_lossy(),
        )
        .replace(
            "{INSTALLER}",
            &config.root.join("libraries").to_string_lossy(),
        )
        .replace(
            "{LIBRARY_DIR}",
            &config.root.join("libraries").to_string_lossy(),
        );
    Ok(mapped.replace("{ROOT}", &config.root.to_string_lossy()))
}

fn jar_main_class(path: &Path) -> Result<String, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("Could not open processor jar {}: {error}", path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|error| error.to_string())?;
    let mut manifest = String::new();
    archive
        .by_name("META-INF/MANIFEST.MF")
        .map_err(|error| {
            format!(
                "Processor manifest missing from {}: {error}",
                path.display()
            )
        })?
        .read_to_string(&mut manifest)
        .map_err(|error| error.to_string())?;
    manifest
        .lines()
        .find_map(|line| {
            line.strip_prefix("Main-Class: ")
                .map(str::trim)
                .map(str::to_owned)
        })
        .ok_or_else(|| format!("Processor jar {} has no Main-Class", path.display()))
}

fn maven_path(coordinate: &str) -> String {
    let (group, artifact, version, _, _) = maven_parts(coordinate).unwrap_or_default();
    format!("{}/{}/{}/", group.replace('.', "/"), artifact, version)
}

fn maven_name(coordinate: &str) -> String {
    let (_, artifact, version, extension, classifier) = maven_parts(coordinate).unwrap_or_default();
    if classifier.is_empty() {
        format!("{artifact}-{version}.{extension}")
    } else {
        format!("{artifact}-{version}-{classifier}.{extension}")
    }
}

fn game_file_from_relative(path: &str, kind: &str) -> GameFile {
    let (directory, name) = split_relative_file(path);
    GameFile {
        name,
        path: format!("{directory}/"),
        url: String::new(),
        size: None,
        sha1: None,
        kind: kind.into(),
        executable: false,
        extra: None,
    }
}

fn extract_natives(
    app: &AppHandle,
    config: &GameConfig,
    minecraft: &Value,
    _loader_manifest: &Value,
    libraries: &[GameFile],
) -> Result<Vec<GameFile>, String> {
    let version = string_at(minecraft, &["id"]).unwrap_or(&config.version);
    let native_root = config.root.join("bin").join(version);
    fs::create_dir_all(&native_root).map_err(|error| error.to_string())?;
    let native_files = libraries
        .iter()
        .filter(|file| file.kind == "NATIVE" && file.extra.as_deref() != Some("INSTALL"))
        .collect::<Vec<_>>();
    let mut created = Vec::new();
    for native in native_files {
        let archive_path = safe_join(&config.root, &format!("{}{}", native.path, native.name))?;
        if !archive_path.exists() {
            continue;
        }
        let source = fs::File::open(&archive_path).map_err(|error| error.to_string())?;
        let mut archive = ZipArchive::new(source).map_err(|error| {
            format!(
                "Could not open native archive {}: {error}",
                archive_path.display()
            )
        })?;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).map_err(|error| error.to_string())?;
            let name = entry.name().replace('\\', "/");
            if name.starts_with("META-INF/") || name.is_empty() {
                continue;
            }
            let relative = format!("bin/{version}/{name}");
            let target = safe_join(&config.root, &relative)?;
            if entry.is_dir() {
                fs::create_dir_all(&target).map_err(|error| error.to_string())?;
                created.push(game_file_from_relative(&relative, "FOLDER"));
                continue;
            }
            let parent = target
                .parent()
                .ok_or_else(|| format!("Invalid native path {}", target.display()))?;
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            let mut output = fs::File::create(&target).map_err(|error| error.to_string())?;
            std::io::copy(&mut entry, &mut output).map_err(|error| error.to_string())?;
            created.push(game_file_from_relative(&relative, "NATIVE"));
        }
        emit(
            app,
            "game:extract_progress",
            &json!({ "filename": native.name }),
        )?;
    }
    emit(app, "game:extract_end", &json!({ "amount": created.len() }))?;
    Ok(created)
}

fn copy_legacy_assets(
    app: &AppHandle,
    config: &GameConfig,
    minecraft: &Value,
    assets_index: &Value,
) -> Result<Vec<GameFile>, String> {
    let assets_id = string_at(minecraft, &["assets"]).unwrap_or("legacy");
    if assets_id != "legacy" && assets_id != "pre-1.6" {
        emit(app, "game:copy_end", &json!({ "amount": 0 }))?;
        return Ok(Vec::new());
    }
    let mut created = Vec::new();
    if let Some(objects) = assets_index.get("objects").and_then(Value::as_object) {
        for (object_path, object) in objects {
            let Some(hash) = string_at(object, &["hash"]) else {
                continue;
            };
            if hash.len() < 2 {
                return Err("Invalid asset hash in Minecraft asset index".into());
            }
            let filename = Path::new(object_path)
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("Invalid virtual asset path: {object_path}"))?;
            let directory = Path::new(object_path)
                .parent()
                .and_then(Path::to_str)
                .unwrap_or_default();
            let destination_rel = format!("resources/{directory}/{filename}");
            let destination = safe_join(&config.root, &destination_rel)?;
            if !destination.exists() {
                let source = config
                    .root
                    .join("assets/objects")
                    .join(&hash[..2])
                    .join(hash);
                let parent = destination
                    .parent()
                    .ok_or("Virtual asset destination has no parent")?;
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                fs::copy(&source, &destination).map_err(|error| {
                    format!("Could not copy legacy asset {}: {error}", source.display())
                })?;
            }
            created.push(GameFile {
                name: filename.into(),
                path: format!("resources/{directory}/"),
                url: String::new(),
                size: object.get("size").and_then(Value::as_u64),
                sha1: Some(hash.to_owned()),
                kind: "ASSET".into(),
                executable: false,
                extra: None,
            });
            emit(
                app,
                "game:copy_progress",
                &json!({ "filename": hash, "dest": destination_rel }),
            )?;
        }
    }
    emit(app, "game:copy_end", &json!({ "amount": created.len() }))?;
    Ok(created)
}

fn clean_game_directory(
    app: &AppHandle,
    root: &Path,
    files: &[GameFile],
    ignored: &[String],
) -> Result<(), String> {
    let expected = files
        .iter()
        .map(|file| format!("{}{}", file.path, file.name).replace('\\', "/"))
        .collect::<HashSet<_>>();
    let ignored = ignored
        .iter()
        .map(|path| path.replace('\\', "/").trim_matches('/').to_owned())
        .collect::<Vec<_>>();
    let mut candidates = Vec::new();
    collect_files(root, root, &mut candidates)?;
    let mut deleted = 0usize;
    for path in candidates {
        let relative = path
            .strip_prefix(root)
            .map_err(|error| error.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        let is_ignored = ignored
            .iter()
            .any(|prefix| relative == *prefix || relative.starts_with(&format!("{prefix}/")));
        if expected.contains(&relative) || is_ignored {
            continue;
        }
        fs::remove_file(&path)
            .map_err(|error| format!("Could not clean {}: {error}", path.display()))?;
        deleted += 1;
        emit(
            app,
            "game:clean_progress",
            &json!({ "filename": path.file_name().unwrap_or_default().to_string_lossy() }),
        )?;
    }
    emit(app, "game:clean_end", &json!({ "amount": deleted }))?;
    Ok(())
}

fn collect_files(root: &Path, directory: &Path, result: &mut Vec<PathBuf>) -> Result<(), String> {
    if !directory.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        if metadata.is_dir() {
            collect_files(root, &path, result)?;
        } else if metadata.is_file() || metadata.file_type().is_symlink() {
            if path.starts_with(root) {
                result.push(path);
            }
        }
    }
    Ok(())
}

async fn run_java_process(
    app: &AppHandle,
    config: &GameConfig,
    payload: &GameLaunchPayload,
    java_path: &Path,
    args: &[String],
    _java_info: &JavaInfo,
) -> Result<(), String> {
    let game_dir = if config.storage == StorageMode::Shared && !config.profile_slug.is_empty() {
        config.root.join(&config.profile_slug)
    } else {
        config.root.clone()
    };
    let mut command = Command::new(java_path);
    command
        .args(args)
        .current_dir(&game_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        format!(
            "Could not start Java process {}: {error}",
            java_path.display()
        )
    })?;
    let stdout = child.stdout.take().ok_or("Java stdout was not captured")?;
    let stderr = child.stderr.take().ok_or("Java stderr was not captured")?;
    let app_stdout = app.clone();
    let app_stderr = app.clone();
    let stdout_task = tokio::spawn(forward_java_output(stdout, app_stdout));
    let stderr_task = tokio::spawn(forward_java_output(stderr, app_stderr));

    match payload.settings.launcher_action.as_str() {
        "close" => {
            let app = app.clone();
            tokio::spawn(async move {
                sleep(Duration::from_secs(5)).await;
                app.exit(0);
            });
        }
        "hide" => {
            let app = app.clone();
            tokio::spawn(async move {
                sleep(Duration::from_secs(5)).await;
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.minimize();
                }
            });
        }
        _ => {}
    }

    let status = child
        .wait()
        .await
        .map_err(|error| format!("Could not wait for Minecraft process: {error}"))?;
    stdout_task
        .await
        .map_err(|error| format!("Minecraft stdout handler failed: {error}"))??;
    stderr_task
        .await
        .map_err(|error| format!("Minecraft stderr handler failed: {error}"))??;
    let exit_code = status.code().unwrap_or(-1);
    if exit_code != 0 {
        let report_id = format!(
            "{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            CRASH_REPORT_ID.fetch_add(1, Ordering::Relaxed)
        );
        let date = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|error| error.to_string())?;
        let report = crate::admin::CrashReportInput {
            consent: false,
            exit_code,
            date: date.clone(),
            java_path: java_path.to_string_lossy().to_string(),
            logs_path: config
                .root
                .join("logs/latest.log")
                .to_string_lossy()
                .to_string(),
            crash_reports_dir: config
                .root
                .join("crash-reports")
                .to_string_lossy()
                .to_string(),
            launcher_logs: Vec::new(),
            launch_args: args.to_vec(),
            account: payload.account.clone(),
            profile: (!config.profile_slug.is_empty()).then(|| config.profile_slug.clone()),
            minecraft_version: Some(config.version.clone()),
            loader: Some(config.loader.clone()),
            loader_version: Some(config.loader_version.clone()),
            min_ram: Some(payload.settings.memory.min),
            max_ram: Some(payload.settings.memory.max),
        };
        PENDING_CRASH_REPORTS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .map_err(|_| "Crash report storage is unavailable".to_owned())?
            .insert(report_id.clone(), report);
        emit(
            app,
            "crashreports:detected",
            &json!({
                "id": report_id,
                "exitCode": exit_code,
                "date": date,
                "profile": config.profile_slug,
                "minecraftVersion": config.version
            }),
        )?;
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
    emit(app, "game:launch_close", &exit_code)?;
    Ok(())
}

pub async fn send_crash_report(id: &str) -> Result<Value, String> {
    let mut report = PENDING_CRASH_REPORTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| "Crash report storage is unavailable".to_owned())?
        .get(id)
        .cloned()
        .ok_or_else(|| "This crash report is no longer available.".to_owned())?;
    report.consent = true;
    let response = crate::admin::crashreports_send(report).await?;
    PENDING_CRASH_REPORTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| "Crash report storage is unavailable".to_owned())?
        .remove(id);
    Ok(response)
}

pub fn dismiss_crash_report(id: &str) -> Result<(), String> {
    PENDING_CRASH_REPORTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| "Crash report storage is unavailable".to_owned())?
        .remove(id);
    Ok(())
}

async fn forward_java_output<R>(output: R, app: AppHandle) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut lines = BufReader::new(output).lines();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|error| format!("Could not read Minecraft output: {error}"))?
    {
        emit(&app, "game:launch_data", &line)?;
        emit(&app, "game:launch_debug", &line)?;
    }
    Ok(())
}

fn sanitize_slug(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_whitespace() {
                '-'
            } else {
                character
            }
        })
        .filter(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || *character == '-'
        })
        .collect()
}

#[cfg(test)]
mod mods_sync_tests {
    use super::*;

    fn mod_file(name: &str, path: &str, kind: &str) -> GameFile {
        GameFile {
            name: name.into(),
            path: path.into(),
            url: "https://example.test/mod.jar".into(),
            size: None,
            sha1: None,
            kind: kind.into(),
            executable: false,
            extra: None,
        }
    }

    #[test]
    fn sync_removes_only_unlisted_files_directly_in_mods() {
        let temp = tempfile::tempdir().unwrap();
        let mods = temp.path().join("mods");
        let nested = mods.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(mods.join("keep.jar"), b"server version").unwrap();
        fs::write(mods.join("stale.jar"), b"old mod").unwrap();
        fs::write(nested.join("nested.jar"), b"keep nested files").unwrap();
        fs::write(temp.path().join("other.jar"), b"unrelated file").unwrap();

        let files = [
            mod_file("keep.jar", "mods/", "MOD"),
            mod_file("remote-nested.jar", "mods/nested/", "MOD"),
            mod_file("folder", "mods/", "FOLDER"),
        ];
        sync_mod_files(temp.path(), "mods", &files).unwrap();

        assert!(mods.join("keep.jar").is_file());
        assert!(!mods.join("stale.jar").exists());
        assert!(nested.join("nested.jar").is_file());
        assert!(temp.path().join("other.jar").is_file());
    }
}
