#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use futures_util::{stream, StreamExt};
use reqwest::{
    header::{HeaderValue, AUTHORIZATION},
    redirect, Client, RequestBuilder, StatusCode,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{ipc::Channel, AppHandle, Manager, State};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, UpdaterExt};
use tempfile::NamedTempFile;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Repo {
    owner: String,
    name: String,
}

impl Repo {
    fn parse(input: &str) -> Result<Self> {
        let input = input.trim();
        let url = if input.contains("://") {
            Url::parse(input)
        } else {
            Url::parse(&format!(
                "https://{}{}",
                if input.to_ascii_lowercase().starts_with("github.com/") {
                    ""
                } else {
                    "github.com/"
                },
                input
            ))
        }
        .map_err(|_| "errorRepo".to_string())?;
        if !matches!(url.scheme(), "http" | "https")
            || !url
                .host_str()
                .is_some_and(|h| matches!(h, "github.com" | "www.github.com"))
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err("errorRepo".into());
        }

        let mut path = url.path_segments().into_iter().flatten();
        let owner = path.next().unwrap_or_default();
        let name = path.next().unwrap_or_default();
        let name = name.strip_suffix(".git").unwrap_or(name);
        let valid = |value: &str| {
            !value.is_empty()
                && value != "."
                && value != ".."
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        };
        let extra = path.next().unwrap_or_default();
        if !valid(owner) || !valid(name) || !matches!(extra, "" | "releases") {
            return Err("errorRepo".into());
        }
        Ok(Self {
            owner: owner.to_string(),
            name: name.to_string(),
        })
    }

    fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    fn same_as(&self, other: &Self) -> bool {
        self.owner.eq_ignore_ascii_case(&other.owner) && self.name.eq_ignore_ascii_case(&other.name)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    repos: Vec<Repo>,
    #[serde(default)]
    links: Vec<DirectLink>,
    directory: String,
    include_source: bool,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct DirectLink {
    url: String,
    name: String,
}

fn direct_url(input: &str) -> Result<Url> {
    let mut url = Url::parse(input.trim()).map_err(|_| "errorLink")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("errorLink".into());
    }
    url.set_fragment(None);
    Ok(url)
}

#[tauri::command]
fn parse_link(input: String, name: String) -> Result<DirectLink> {
    let url = direct_url(&input)?;
    Ok(DirectLink {
        url: url.into(),
        name: name.trim().to_string(),
    })
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Asset {
    id: u64,
    name: String,
    size: Option<u64>,
    digest: Option<String>,
    url: String,
    api_url: Option<String>,
}

#[derive(Deserialize)]
struct GithubAsset {
    id: u64,
    name: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
    url: String,
}

#[derive(Deserialize)]
struct GithubRelease {
    id: u64,
    tag_name: String,
    name: Option<String>,
    published_at: Option<String>,
    updated_at: Option<String>,
    html_url: String,
    zipball_url: String,
    tarball_url: String,
    assets_url: String,
    assets: Vec<GithubAsset>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    id: u64,
    tag: String,
    name: String,
    published_at: Option<String>,
    updated_at: Option<String>,
    url: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssetSelection {
    release_id: u64,
    asset_id: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    id: u64,
    name: String,
    status: &'static str,
    received: u64,
    total: Option<u64>,
    error: Option<String>,
}

impl Progress {
    fn send(&self, channel: &Channel<Self>) {
        let _ = channel.send(self.clone());
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadResult {
    directory: String,
    succeeded: usize,
    failed: usize,
    release: Release,
}

fn normalized_repo(repo: Repo) -> Result<Repo> {
    Repo::parse(&repo.slug())
}

fn settings_file(app: &AppHandle) -> Result<PathBuf> {
    Ok(app
        .path()
        .app_config_dir()
        .map_err(|e| e.to_string())?
        .join("settings.json"))
}

fn default_directory(app: &AppHandle) -> Result<PathBuf> {
    Ok(app
        .path()
        .download_dir()
        .map_err(|e| e.to_string())?
        .join("GitHub Releases"))
}

#[tauri::command]
fn parse_repo(input: String) -> Result<Repo> {
    Repo::parse(&input)
}

#[tauri::command]
fn load_settings(app: AppHandle) -> Result<Settings> {
    match fs::read(settings_file(&app)?) {
        Ok(contents) => serde_json::from_slice(&contents).map_err(|e| format!("errorSettings|{e}")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Settings {
            repos: Vec::new(),
            links: Vec::new(),
            directory: default_directory(&app)?.to_string_lossy().into_owned(),
            include_source: false,
            language: None,
        }),
        Err(e) => Err(format!("errorSettings|{e}")),
    }
}

#[tauri::command]
fn save_settings(app: AppHandle, mut settings: Settings) -> Result<()> {
    let mut repos = Vec::new();
    for value in settings.repos {
        let repo = normalized_repo(value)?;
        if !repos.iter().any(|item: &Repo| item.same_as(&repo)) {
            repos.push(repo);
        }
    }
    settings.repos = repos;
    let mut links = Vec::new();
    for value in settings.links {
        let link = parse_link(value.url, value.name)?;
        if !links.iter().any(|item: &DirectLink| item.url == link.url) {
            links.push(link);
        }
    }
    settings.links = links;
    if !Path::new(&settings.directory).is_absolute() {
        return Err("errorFolder".into());
    }
    let path = settings_file(&app)?;
    let parent = path.parent().ok_or("errorSettings")?;
    fs::create_dir_all(parent).map_err(|e| format!("errorSettings|{e}"))?;
    let mut file = NamedTempFile::new_in(parent).map_err(|e| format!("errorSettings|{e}"))?;
    let json = serde_json::to_vec_pretty(&settings).map_err(|e| format!("errorSettings|{e}"))?;
    file.write_all(&json)
        .map_err(|e| format!("errorSettings|{e}"))?;
    file.persist(path)
        .map_err(|e| format!("errorSettings|{e}"))?;
    Ok(())
}

#[derive(Default)]
struct SessionToken(Mutex<Option<HeaderValue>>);

impl SessionToken {
    fn value(&self) -> Result<Option<HeaderValue>> {
        self.0
            .lock()
            .map(|value| value.clone())
            .map_err(|_| "errorToken".into())
    }
}

#[tauri::command]
fn set_session_token(session: State<'_, SessionToken>, token: Option<String>) -> Result<()> {
    let value = token
        .map(|token| {
            let token = token.trim();
            if token.is_empty()
                || token.len() > 1024
                || !token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            {
                return Err("errorToken".to_string());
            }
            let mut header =
                HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| "errorToken")?;
            header.set_sensitive(true);
            Ok(header)
        })
        .transpose()?;
    *session.0.lock().map_err(|_| "errorToken")? = value;
    Ok(())
}

fn github_request(client: &Client, url: Url, token: Option<&HeaderValue>) -> RequestBuilder {
    let request = client.get(url.clone());
    if let Some(token) =
        token.filter(|_| url.scheme() == "https" && url.host_str() == Some("api.github.com"))
    {
        return request.header(AUTHORIZATION, token.clone());
    }
    request
}

async fn fetch_release(
    client: &Client,
    repo: &Repo,
    release_id: Option<u64>,
    include_source: bool,
    token: Option<&HeaderValue>,
) -> Result<Release> {
    let mut url = Url::parse("https://api.github.com/repos/").map_err(|e| e.to_string())?;
    let release_path = release_id.map_or_else(|| "latest".into(), |id| id.to_string());
    url.path_segments_mut()
        .map_err(|_| "errorGithub")?
        .pop_if_empty()
        .extend([&repo.owner, &repo.name, "releases", &release_path]);
    let response = github_request(client, url, token)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .map_err(|e| format!("errorGithub|{e}"))?;
    let status = response.status();
    if status == StatusCode::NOT_FOUND {
        return Err(if release_id.is_some() {
            "errorAssetMissing"
        } else {
            "errorRelease"
        }
        .into());
    }
    if status == StatusCode::UNAUTHORIZED {
        return Err("errorToken".into());
    }
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|item| item == "0"))
    {
        return Err("errorRate".into());
    }
    let data: GithubRelease = response
        .error_for_status()
        .map_err(|e| format!("errorGithub|{e}"))?
        .json()
        .await
        .map_err(|e| format!("errorGithub|{e}"))?;
    let github_assets = if data.assets.len() >= 30 {
        let mut page = 1;
        let mut assets = Vec::new();
        loop {
            let url = Url::parse(&data.assets_url).map_err(|_| "errorGithub")?;
            let values = github_request(client, url, token)
                .header("Accept", "application/vnd.github+json")
                .query(&[("per_page", 100), ("page", page)])
                .timeout(Duration::from_secs(25))
                .send()
                .await
                .map_err(|e| format!("errorGithub|{e}"))?
                .error_for_status()
                .map_err(|e| format!("errorGithub|{e}"))?
                .json::<Vec<GithubAsset>>()
                .await
                .map_err(|e| format!("errorGithub|{e}"))?;
            let has_more = values.len() == 100;
            assets.extend(values);
            if !has_more {
                break;
            }
            page += 1;
        }
        assets
    } else {
        data.assets
    };
    let mut assets: Vec<Asset> = github_assets
        .into_iter()
        .map(|asset| Asset {
            id: asset.id,
            name: asset.name,
            size: Some(asset.size),
            digest: asset.digest,
            url: asset.browser_download_url,
            api_url: Some(asset.url),
        })
        .collect();
    if include_source {
        assets.extend([
            Asset {
                id: 0,
                name: "Source code.zip".into(),
                size: None,
                digest: None,
                url: data.zipball_url,
                api_url: None,
            },
            Asset {
                id: 1,
                name: "Source code.tar.gz".into(),
                size: None,
                digest: None,
                url: data.tarball_url,
                api_url: None,
            },
        ]);
    }
    Ok(Release {
        id: data.id,
        name: data
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| data.tag_name.clone()),
        tag: data.tag_name,
        published_at: data.published_at,
        updated_at: data.updated_at,
        url: data.html_url,
        assets,
    })
}

#[tauri::command]
async fn latest_release(
    client: State<'_, Client>,
    session: State<'_, SessionToken>,
    repo: Repo,
    include_source: bool,
) -> Result<Release> {
    let token = session.value()?;
    fetch_release(
        &client,
        &normalized_repo(repo)?,
        None,
        include_source,
        token.as_ref(),
    )
    .await
}

fn file_component(value: &str) -> String {
    let text: String = value
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let boundary = text
        .char_indices()
        .find(|(index, _)| *index > 180)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    let text = &text[..boundary];
    let trimmed = text.trim_matches([' ', '.']);
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    if trimmed.is_empty() {
        return "release".into();
    }
    if reserved {
        return format!("_{trimmed}");
    }
    trimmed.to_string()
}

fn bundle_directory(root: &str, repo: &Repo, tag: &str) -> Result<PathBuf> {
    let root = Path::new(root);
    if !root.is_absolute() {
        return Err("errorFolder".into());
    }
    Ok(root
        .join(file_component(&repo.owner))
        .join(file_component(&repo.name))
        .join(file_component(tag)))
}

async fn verified_file(path: &Path, asset: &Asset) -> Result<bool> {
    let Some(digest) = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
    else {
        return Ok(false);
    };
    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("errorWrite|{e}")),
    };
    if let Some(size) = asset.size {
        if file.metadata().await.map(|m| m.len()).ok() != Some(size) {
            return Ok(false);
        }
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|e| format!("errorWrite|{e}"))?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hash.finalize()).eq_ignore_ascii_case(digest))
}

async fn download_asset(
    client: &Client,
    folder: &Path,
    asset: &Asset,
    progress: &mut Progress,
    channel: &Channel<Progress>,
    token: Option<&HeaderValue>,
) -> Result<()> {
    let filename = file_component(&asset.name);
    let primary = folder.join(&filename);
    if verified_file(&primary, asset).await? {
        progress.status = "skipped";
        progress.received = asset.size.unwrap_or(0);
        return Ok(());
    }
    let authenticated_asset = token.and(asset.api_url.as_deref());
    let url = Url::parse(authenticated_asset.unwrap_or(&asset.url)).map_err(|_| "errorDownload")?;
    if url.scheme() != "https" || !matches!(url.host_str(), Some("github.com" | "api.github.com")) {
        return Err("errorDownload".into());
    }
    let mut request = github_request(client, url, token);
    if authenticated_asset.is_some() {
        request = request.header("Accept", "application/octet-stream");
    }
    let response = request
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("errorDownload|{}", e.without_url()))?;
    let digest = asset
        .digest
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"));
    progress.total = asset.size.or_else(|| response.content_length());
    write_download(response, folder, &filename, digest, progress, channel).await
}

async fn write_download(
    response: reqwest::Response,
    folder: &Path,
    filename: &str,
    digest: Option<&str>,
    progress: &mut Progress,
    channel: &Channel<Progress>,
) -> Result<()> {
    let primary = folder.join(filename);
    progress.send(channel);

    let temporary = NamedTempFile::new_in(folder).map_err(|e| format!("errorWrite|{e}"))?;
    let mut file =
        tokio::fs::File::from_std(temporary.reopen().map_err(|e| format!("errorWrite|{e}"))?);
    let mut bytes = response.bytes_stream();
    let mut sha = Sha256::new();
    let mut update = Instant::now();
    while let Some(item) = bytes.next().await {
        let chunk = item.map_err(|e| format!("errorDownload|{}", e.without_url()))?;
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("errorWrite|{e}"))?;
        sha.update(&chunk);
        progress.received += chunk.len() as u64;
        if update.elapsed() >= Duration::from_millis(125) {
            progress.send(channel);
            update = Instant::now();
        }
    }
    if progress
        .total
        .is_some_and(|expected| expected != progress.received)
    {
        return Err("errorSize".into());
    }
    if let Some(digest) = digest {
        if !format!("{:x}", sha.finalize()).eq_ignore_ascii_case(digest) {
            return Err("errorDigest".into());
        }
    }
    file.flush().await.map_err(|e| format!("errorWrite|{e}"))?;
    drop(file);
    let mut temporary = temporary;
    let original = Path::new(filename);
    let stem = original
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
    let extension = original
        .extension()
        .and_then(|s| s.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    for index in 0..1000 {
        let target = if index == 0 {
            primary.clone()
        } else {
            folder.join(format!("{stem} ({index}){extension}"))
        };
        match temporary.persist_noclobber(target) {
            Ok(_) => return Ok(()),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => temporary = e.file,
            Err(e) => return Err(format!("errorWrite|{}", e.error)),
        }
    }
    Err("errorWrite".into())
}

fn select_assets(release: &Release, selection: Option<&AssetSelection>) -> Result<Vec<Asset>> {
    if let Some(selection) = selection {
        if selection.release_id != release.id {
            return Err("errorAssetMissing".into());
        }
        let asset = release
            .assets
            .iter()
            .find(|asset| asset.id == selection.asset_id)
            .ok_or("errorAssetMissing")?;
        return Ok(vec![asset.clone()]);
    }
    if release.assets.is_empty() {
        return Err("errorNoAssets".into());
    }
    Ok(release.assets.clone())
}

#[tauri::command]
async fn download_release(
    client: State<'_, Client>,
    session: State<'_, SessionToken>,
    repo: Repo,
    directory: String,
    include_source: bool,
    on_progress: Channel<Progress>,
    selection: Option<AssetSelection>,
) -> Result<DownloadResult> {
    let repo = normalized_repo(repo)?;
    let token = session.value()?;
    let release = fetch_release(
        &client,
        &repo,
        selection.as_ref().map(|selection| selection.release_id),
        include_source,
        token.as_ref(),
    )
    .await?;
    let assets = select_assets(&release, selection.as_ref())?;
    let folder = bundle_directory(&directory, &repo, &release.tag)?;
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|e| format!("errorWrite|{e}"))?;
    let total = assets.len();
    let results = stream::iter(assets.into_iter().map(|asset| {
        let client = &*client;
        let folder = &folder;
        let channel = &on_progress;
        let token = token.as_ref();
        async move {
            let mut progress = Progress {
                id: asset.id,
                name: asset.name.clone(),
                status: "running",
                received: 0,
                total: asset.size,
                error: None,
            };
            progress.send(channel);
            let result =
                download_asset(client, folder, &asset, &mut progress, channel, token).await;
            match result {
                Ok(()) if progress.status != "skipped" => progress.status = "done",
                Ok(()) => {}
                Err(ref error) => {
                    progress.status = "failed";
                    progress.error = Some(error.clone());
                }
            }
            progress.send(channel);
            result.is_ok()
        }
    }))
    .buffer_unordered(3)
    .collect::<Vec<_>>()
    .await;
    let succeeded = results.iter().filter(|result| **result).count();
    Ok(DownloadResult {
        directory: folder.to_string_lossy().into_owned(),
        succeeded,
        failed: total - succeeded,
        release,
    })
}

fn direct_filename(response: &reqwest::Response, name: &str, original: &Url) -> String {
    fn decode(raw: &str) -> String {
        percent_encoding::percent_decode_str(raw)
            .decode_utf8_lossy()
            .into_owned()
    }
    fn basename(url: &Url) -> Option<String> {
        url.path_segments()?
            .next_back()
            .filter(|part| !part.is_empty())
            .map(decode)
    }
    if !name.is_empty() {
        return file_component(name);
    }
    let disposition = response
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| format!("application/{value}").parse::<mime::Mime>().ok());
    let server_name = disposition.as_ref().and_then(|value| {
        value
            .get_param("filename*")
            .and_then(|item| item.as_str().splitn(3, '\'').nth(2))
            .map(decode)
            .or_else(|| {
                value
                    .get_param("filename")
                    .map(|item| item.as_str().to_string())
            })
    });
    file_component(
        &server_name
            .or_else(|| basename(response.url()))
            .or_else(|| basename(original))
            .unwrap_or_else(|| "download".into()),
    )
}

async fn download_direct_file(
    client: &Client,
    link: &DirectLink,
    root: &Path,
    channel: &Channel<Progress>,
) -> Result<String> {
    let url = direct_url(&link.url)?;
    if !root.is_absolute() {
        return Err("errorFolder".into());
    }
    let folder = root.join("Direct Downloads");
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|e| format!("errorWrite|{e}"))?;
    let response = client
        .get(url.clone())
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("errorDownload|{}", e.without_url()))?;
    let name = direct_filename(&response, &link.name, &url);
    let mut progress = Progress {
        id: 0,
        name: name.clone(),
        status: "running",
        received: 0,
        total: response.content_length(),
        error: None,
    };
    let result = write_download(response, &folder, &name, None, &mut progress, channel).await;
    match result {
        Ok(()) => progress.status = "done",
        Err(ref error) => {
            progress.status = "failed";
            progress.error = Some(error.clone());
        }
    }
    progress.send(channel);
    result.map(|()| folder.to_string_lossy().into_owned())
}

#[tauri::command]
async fn download_link(
    client: State<'_, DirectClient>,
    link: DirectLink,
    directory: String,
    on_progress: Channel<Progress>,
) -> Result<String> {
    download_direct_file(&client.0, &link, Path::new(&directory), &on_progress).await
}

#[tauri::command]
fn open_directory(app: AppHandle, directory: String) -> Result<()> {
    let path = Path::new(&directory);
    if !path.is_absolute() || !path.is_dir() {
        return Err("errorOpen".into());
    }
    app.opener()
        .open_path(directory, None::<&str>)
        .map_err(|e| format!("errorOpen|{e}"))
}

#[tauri::command]
fn open_release(app: AppHandle, url: String) -> Result<()> {
    let parsed = Url::parse(&url).map_err(|_| "errorOpen")?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("github.com") {
        return Err("errorOpen".into());
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| format!("errorOpen|{e}"))
}

#[derive(Default)]
struct PendingUpdate(Mutex<Option<Update>>);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AvailableUpdate {
    version: String,
    release_url: String,
    can_install: bool,
}

const UPDATE_OWNER: &str = "sliencio";
const UPDATE_REPO: &str = "fetchdock";

#[tauri::command]
async fn check_app_update(
    app: AppHandle,
    client: State<'_, Client>,
    pending: State<'_, PendingUpdate>,
) -> Result<Option<AvailableUpdate>> {
    pending.0.lock().map_err(|_| "errorUpdateCheck")?.take();
    let release = fetch_release(
        &client,
        &Repo {
            owner: UPDATE_OWNER.into(),
            name: UPDATE_REPO.into(),
        },
        None,
        false,
        None,
    )
    .await?;
    let version = semver::Version::parse(release.tag.strip_prefix('v').unwrap_or(&release.tag))
        .map_err(|_| "errorUpdateCheck")?;
    if version <= app.package_info().version || !version.pre.is_empty() {
        return Ok(None);
    }

    let mut available = AvailableUpdate {
        version: version.to_string(),
        release_url: release.url,
        can_install: false,
    };
    if !cfg!(any(
        target_os = "macos",
        all(target_os = "windows", target_arch = "x86_64")
    )) || !release
        .assets
        .iter()
        .any(|asset| asset.name == "latest.json")
    {
        return Ok(Some(available));
    }
    let mut endpoint = Url::parse("https://github.com/").map_err(|_| "errorUpdateCheck")?;
    endpoint
        .path_segments_mut()
        .map_err(|_| "errorUpdateCheck")?
        .pop_if_empty()
        .extend([
            UPDATE_OWNER,
            UPDATE_REPO,
            "releases",
            "download",
            &release.tag,
            "latest.json",
        ]);
    let updater = app
        .updater_builder()
        .endpoints(vec![endpoint])
        .map_err(|_| "errorUpdateCheck")?
        .timeout(Duration::from_secs(40))
        .build()
        .map_err(|error| format!("errorUpdateCheck|{error}"))?;
    let update = updater
        .check()
        .await
        .map_err(|error| format!("errorUpdateCheck|{error}"))?
        .ok_or("errorUpdateCheck")?;
    if update.version != available.version
        || update.download_url.scheme() != "https"
        || update.download_url.host_str() != Some("github.com")
        || !update.download_url.path().starts_with(&format!(
            "/{UPDATE_OWNER}/{UPDATE_REPO}/releases/download/{}/",
            release.tag
        ))
    {
        return Err("errorUpdateCheck".into());
    }
    *pending.0.lock().map_err(|_| "errorUpdateCheck")? = Some(update);
    available.can_install = true;
    Ok(Some(available))
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct UpdateProgress {
    received: u64,
    total: Option<u64>,
}

#[tauri::command]
async fn install_app_update(
    app: AppHandle,
    pending: State<'_, PendingUpdate>,
    on_progress: Channel<UpdateProgress>,
) -> Result<()> {
    let update = pending
        .0
        .lock()
        .map_err(|_| "errorUpdateInstall")?
        .take()
        .ok_or("errorUpdateInstall")?;
    let mut received = 0;
    let mut last_update = Instant::now();
    let download_progress = on_progress.clone();
    if let Err(error) = update
        .download_and_install(
            |bytes, total| {
                received += bytes as u64;
                if last_update.elapsed() >= Duration::from_millis(125) {
                    last_update = Instant::now();
                    let _ = download_progress.send(UpdateProgress { received, total });
                }
            },
            || {
                let _ = on_progress.send(UpdateProgress {
                    received: 0,
                    total: Some(0),
                });
            },
        )
        .await
    {
        *pending.0.lock().map_err(|_| "errorUpdateInstall")? = Some(update);
        return Err(format!("errorUpdateInstall|{error}"));
    }
    app.restart();
}

fn http_client() -> reqwest::Result<Client> {
    Client::builder()
        .user_agent(concat!(
            "GitHubReleaseDownloader/",
            env!("CARGO_PKG_VERSION")
        ))
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(45))
        .redirect(redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 8 || attempt.url().scheme() != "https" {
                attempt.error("Unsupported GitHub redirect")
            } else {
                attempt.follow()
            }
        }))
        .build()
}

struct DirectClient(Client);

fn direct_client() -> reqwest::Result<Client> {
    Client::builder()
        .user_agent(concat!(
            "GitHubReleaseDownloader/",
            env!("CARGO_PKG_VERSION")
        ))
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(45))
        .redirect(redirect::Policy::limited(8))
        .build()
}

fn main() {
    let client = http_client().expect("Could not initialize HTTP client");
    tauri::Builder::default()
        .manage(client)
        .manage(PendingUpdate::default())
        .manage(DirectClient(
            direct_client().expect("Could not initialize direct downloads"),
        ))
        .manage(SessionToken::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            parse_repo,
            parse_link,
            download_link,
            load_settings,
            save_settings,
            set_session_token,
            check_app_update,
            install_app_update,
            latest_release,
            download_release,
            open_directory,
            open_release
        ])
        .run(tauri::generate_context!())
        .expect("Could not run FetchDock");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_repo_and_release_links() {
        let full = Repo::parse("https://github.com/sliencio/croon_client/releases/latest").unwrap();
        assert!(full.same_as(&Repo::parse("SLIENCIO/croon_client.git").unwrap()));
        assert!(Repo::parse("https://example.org/sliencio/croon_client").is_err());
        assert!(Repo::parse("https://example.org@github.com/owner/repo").is_err());
        assert!(Repo::parse("owner/repo/issues").is_err());
    }

    #[test]
    fn sanitizes_release_tags_and_windows_reserved_names() {
        assert_eq!(file_component("release/v1:beta"), "release_v1_beta");
        assert_eq!(file_component("NUL.zip"), "_NUL.zip");
        assert_eq!(file_component("../../"), "_.._");
        assert_eq!(file_component(".."), "release");
    }

    #[test]
    #[ignore = "requires access to github.com"]
    fn retrieves_and_downloads_a_real_release_asset() {
        tauri::async_runtime::block_on(async {
            let client = http_client().unwrap();
            let custom_repo = std::env::var("RELEASE_DOWNLOADER_TEST_REPO").ok();
            let token = std::env::var("RELEASE_DOWNLOADER_TEST_TOKEN")
                .ok()
                .map(|value| {
                    let mut header = HeaderValue::from_str(&format!("Bearer {value}")).unwrap();
                    header.set_sensitive(true);
                    header
                });
            let repo = Repo::parse(custom_repo.as_deref().unwrap_or("cli/cli")).unwrap();
            let release = fetch_release(&client, &repo, None, false, token.as_ref())
                .await
                .unwrap();
            let asset_id = if custom_repo.is_some() {
                release
                    .assets
                    .iter()
                    .min_by_key(|item| item.size.unwrap_or(u64::MAX))
            } else {
                release
                    .assets
                    .iter()
                    .find(|item| item.name.ends_with("checksums.txt"))
            }
            .unwrap()
            .id;
            let selection = AssetSelection {
                release_id: release.id,
                asset_id,
            };
            let selected_release = fetch_release(
                &client,
                &repo,
                Some(selection.release_id),
                false,
                token.as_ref(),
            )
            .await
            .unwrap();
            let selected = select_assets(&selected_release, Some(&selection)).unwrap();
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].id, asset_id);
            assert!(select_assets(
                &selected_release,
                Some(&AssetSelection {
                    release_id: selected_release.id,
                    asset_id: u64::MAX,
                })
            )
            .is_err());
            assert_eq!(
                select_assets(&selected_release, None).unwrap().len(),
                selected_release.assets.len()
            );
            let asset = &selected[0];
            let directory = tempfile::tempdir().unwrap();
            let channel = Channel::<Progress>::new(|_| Ok(()));
            let mut progress = Progress {
                id: asset.id,
                name: asset.name.clone(),
                status: "running",
                received: 0,
                total: asset.size,
                error: None,
            };
            download_asset(
                &client,
                directory.path(),
                asset,
                &mut progress,
                &channel,
                token.as_ref(),
            )
            .await
            .unwrap();
            assert_eq!(Some(progress.received), asset.size);
            assert!(directory.path().join(file_component(&asset.name)).is_file());
            if asset.digest.is_some() {
                download_asset(
                    &client,
                    directory.path(),
                    asset,
                    &mut progress,
                    &channel,
                    token.as_ref(),
                )
                .await
                .unwrap();
                assert_eq!(progress.status, "skipped");
            }
        });
    }

    #[test]
    fn follows_a_direct_redirect_and_saves_the_server_filename() {
        use std::io::Read;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let mut answers = [
            ("GET /start?ticket=example HTTP/1.1", "HTTP/1.1 302 Found\r\nLocation: /payload\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            ("GET /payload HTTP/1.1", "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Disposition: attachment; filename=backup.bin; filename*=UTF-8''%E6%96%87%E4%BB%B6.bin\r\nConnection: close\r\n\r\ndata"),
        ].into_iter();
        let server = std::thread::spawn(move || {
            for (expected, response) in &mut answers {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with(expected), "{request}");
                assert!(!request.to_ascii_lowercase().contains("authorization:"));
                socket.write_all(response.as_bytes()).unwrap();
            }
        });

        let link = parse_link(
            format!("http://{address}/start?ticket=example#fragment"),
            String::new(),
        )
        .unwrap();
        assert!(link.url.ends_with("?ticket=example"));
        assert!(parse_link("file:///tmp/local".into(), String::new()).is_err());
        let directory = tempfile::tempdir().unwrap();
        tauri::async_runtime::block_on(async {
            let channel = Channel::<Progress>::new(|_| Ok(()));
            let path =
                download_direct_file(&direct_client().unwrap(), &link, directory.path(), &channel)
                    .await
                    .unwrap();
            assert_eq!(
                fs::read(Path::new(&path).join("文件.bin")).unwrap(),
                b"data"
            );
        });
        server.join().unwrap();
    }
}
