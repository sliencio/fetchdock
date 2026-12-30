#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod token_store;

use futures_util::{stream, StreamExt};
use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
use reqwest::{
    header::{ACCEPT, RANGE},
    redirect, Client, RequestBuilder, StatusCode,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    hash::{Hash, Hasher},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{ipc::Channel, AppHandle, Manager, State};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, UpdaterExt};
use tempfile::NamedTempFile;
use token_store::SessionTokens;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;
use url::Url;

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Provider {
    #[default]
    Github,
    Gitee,
    Gitlab,
    Gitcode,
    Gitea,
}

impl Provider {
    const ALL: [Provider; 5] = [
        Provider::Github,
        Provider::Gitee,
        Provider::Gitlab,
        Provider::Gitcode,
        Provider::Gitea,
    ];

    fn key(self) -> &'static str {
        match self {
            Provider::Github => "github",
            Provider::Gitee => "gitee",
            Provider::Gitlab => "gitlab",
            Provider::Gitcode => "gitcode",
            Provider::Gitea => "gitea",
        }
    }

    fn from_host(host: &str) -> Option<Self> {
        match host {
            "github.com" => Some(Provider::Github),
            "gitee.com" => Some(Provider::Gitee),
            "gitlab.com" => Some(Provider::Gitlab),
            "gitcode.com" => Some(Provider::Gitcode),
            _ => None,
        }
    }
}

/// GitLab expects the whole namespace to be percent-encoded as one path segment.
const PROJECT_ENCODE: &AsciiSet = &CONTROLS.add(b'/').add(b' ').add(b'#').add(b'?').add(b'%');

fn default_host() -> String {
    "github.com".into()
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Repo {
    #[serde(default)]
    provider: Provider,
    #[serde(default = "default_host")]
    host: String,
    owner: String,
    name: String,
}

fn valid_segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~')
        })
}

impl Repo {
    fn parse(input: &str, provider: Option<Provider>) -> Result<Self> {
        let input = input.trim();
        let url = if input.contains("://") {
            Url::parse(input)
        } else {
            let first = input.split('/').next().unwrap_or_default();
            let prefix = if first.contains('.') && !first.contains(' ') {
                ""
            } else {
                "github.com/"
            };
            Url::parse(&format!("https://{prefix}{input}"))
        }
        .map_err(|_| "errorRepo".to_string())?;
        if !matches!(url.scheme(), "http" | "https")
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("errorRepo".into());
        }

        let raw_host = url.host_str().ok_or("errorRepo")?.to_ascii_lowercase();
        let host = raw_host.strip_prefix("www.").unwrap_or(&raw_host).to_string();
        if host.is_empty()
            || !host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
        {
            return Err("errorRepo".into());
        }
        let provider = Provider::from_host(&host).or(provider).ok_or("errorProvider")?;

        let mut segments: Vec<&str> = url
            .path_segments()
            .into_iter()
            .flatten()
            .filter(|segment| !segment.is_empty())
            .collect();
        // Drop trailing pages such as `/releases`, `/-/releases` or `/releases/tag/v1`.
        if segments.len() > 2 {
            if let Some(index) = segments
                .iter()
                .enumerate()
                .skip(2)
                .find(|(_, segment)| matches!(**segment, "releases" | "tags" | "-"))
                .map(|(index, _)| index)
            {
                segments.truncate(index);
            }
        }
        let last = segments.last().copied().unwrap_or_default();
        let name = last.strip_suffix(".git").unwrap_or(last);
        let owner = match provider {
            Provider::Gitlab => {
                if segments.len() < 2 {
                    return Err("errorRepo".into());
                }
                segments[..segments.len() - 1].join("/")
            }
            _ => {
                if segments.len() != 2 {
                    return Err("errorRepo".into());
                }
                segments[0].to_string()
            }
        };
        if !valid_segment(name) || !owner.split('/').all(valid_segment) {
            return Err("errorRepo".into());
        }
        Ok(Self {
            provider,
            host,
            owner,
            name: name.to_string(),
        })
    }

    fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    fn same_as(&self, other: &Self) -> bool {
        self.provider == other.provider
            && self.host.eq_ignore_ascii_case(&other.host)
            && self.owner.eq_ignore_ascii_case(&other.owner)
            && self.name.eq_ignore_ascii_case(&other.name)
    }

    fn api_base(&self) -> String {
        match self.provider {
            Provider::Github if self.host == "github.com" => "https://api.github.com".into(),
            Provider::Github => format!("https://{}/api/v3", self.host),
            Provider::Gitee => "https://gitee.com/api/v5".into(),
            Provider::Gitlab => format!("https://{}/api/v4", self.host),
            Provider::Gitcode => "https://api.gitcode.com/api/v5".into(),
            Provider::Gitea => format!("https://{}/api/v1", self.host),
        }
    }

    fn project(&self) -> String {
        match self.provider {
            Provider::Gitlab => utf8_percent_encode(&self.slug(), PROJECT_ENCODE).to_string(),
            _ => self.slug(),
        }
    }

    fn release_url(&self, tag: &str) -> String {
        let mut url = Url::parse(&format!("https://{}/", self.host)).expect("valid provider host");
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop_if_empty();
            for part in self.slug().split('/') {
                segments.push(part);
            }
            if self.provider == Provider::Gitlab {
                segments.push("-");
            }
            segments.push("releases");
            if self.provider != Provider::Gitlab {
                segments.push("tag");
            }
            segments.push(tag);
        }
        url.into()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum CloseBehavior {
    #[default]
    Quit,
    Minimize,
}

#[derive(Default)]
struct WindowBehavior(Mutex<CloseBehavior>);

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
    #[serde(default)]
    close_behavior: CloseBehavior,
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
    /// Resume a single asset inside the folder of a whole-release download.
    #[serde(default)]
    in_release_folder: bool,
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
    paused: usize,
    cancelled: usize,
    release: Release,
}

fn normalized_repo(repo: Repo) -> Result<Repo> {
    Repo::parse(
        &format!("https://{}/{}", repo.host, repo.slug()),
        Some(repo.provider),
    )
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
        .join("FetchDock Releases"))
}

fn settings_default(app: &AppHandle) -> Result<Settings> {
    Ok(Settings {
        repos: Vec::new(),
        links: Vec::new(),
        directory: default_directory(app)?.to_string_lossy().into_owned(),
        include_source: false,
        language: None,
        close_behavior: CloseBehavior::default(),
    })
}

fn read_settings(app: &AppHandle) -> Result<Settings> {
    match fs::read(settings_file(app)?) {
        Ok(contents) => serde_json::from_slice(&contents).map_err(|e| format!("errorSettings|{e}")),
        Err(e) if e.kind() == ErrorKind::NotFound => settings_default(app),
        Err(e) => Err(format!("errorSettings|{e}")),
    }
}

#[tauri::command]
fn parse_repo(input: String, provider: Option<Provider>) -> Result<Repo> {
    Repo::parse(&input, provider)
}

#[tauri::command]
fn load_settings(app: AppHandle) -> Result<Settings> {
    read_settings(&app)
}

#[tauri::command]
fn save_settings(
    app: AppHandle,
    behavior: State<'_, WindowBehavior>,
    mut settings: Settings,
) -> Result<()> {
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
    if let Ok(mut value) = behavior.0.lock() {
        *value = settings.close_behavior;
    }
    Ok(())
}

/// Services without numeric asset ids get one derived from a URL or tag. The
/// value must stay below 2^53 so the frontend can round-trip it as a JavaScript
/// number without losing precision.
const MAX_SAFE_ID: u64 = (1 << 53) - 1;

fn stable_id(value: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish() & MAX_SAFE_ID
}

const JOB_RUNNING: u8 = 0;
const JOB_PAUSED: u8 = 1;
const JOB_CANCELLED: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Outcome {
    Done,
    Paused,
    Cancelled,
}

/// Controls one running download command. A whole job can be paused or
/// cancelled, and individual assets can override the job-wide state.
struct Job {
    paused: AtomicBool,
    cancelled: AtomicBool,
    assets: Mutex<HashMap<u64, u8>>,
    revision: watch::Sender<u64>,
}

impl Job {
    fn new() -> Arc<Self> {
        let (revision, _) = watch::channel(0);
        Arc::new(Self {
            paused: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            assets: Mutex::new(HashMap::new()),
            revision,
        })
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    fn notify(&self) {
        self.revision.send_modify(|value| *value = value.wrapping_add(1));
    }

    fn state(&self, asset: u64) -> u8 {
        if self.cancelled.load(Ordering::SeqCst) {
            return JOB_CANCELLED;
        }
        if let Ok(map) = self.assets.lock() {
            if let Some(&state) = map.get(&asset) {
                return state;
            }
        }
        if self.paused.load(Ordering::SeqCst) {
            JOB_PAUSED
        } else {
            JOB_RUNNING
        }
    }

    fn stop(&self, asset: u64) -> Option<Outcome> {
        match self.state(asset) {
            JOB_PAUSED => Some(Outcome::Paused),
            JOB_CANCELLED => Some(Outcome::Cancelled),
            _ => None,
        }
    }

    fn control(&self, action: &str, assets: Option<&[u64]>) -> Result<()> {
        let state = match action {
            "pause" => JOB_PAUSED,
            "resume" => JOB_RUNNING,
            "cancel" => JOB_CANCELLED,
            _ => return Err("errorDownload".into()),
        };
        if let Some(assets) = assets {
            let mut map = self.assets.lock().map_err(|_| "errorDownload")?;
            for &asset in assets {
                map.insert(asset, state);
            }
        } else {
            match action {
                "pause" => self.paused.store(true, Ordering::SeqCst),
                "resume" => self.paused.store(false, Ordering::SeqCst),
                _ => self.cancelled.store(true, Ordering::SeqCst),
            }
            if let Ok(mut map) = self.assets.lock() {
                map.clear();
            }
        }
        self.notify();
        Ok(())
    }
}

#[derive(Default)]
struct DownloadJobs(Mutex<HashMap<String, Arc<Job>>>);

struct JobGuard<'a> {
    jobs: &'a DownloadJobs,
    id: String,
}

impl Drop for JobGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut jobs) = self.jobs.0.lock() {
            jobs.remove(&self.id);
        }
    }
}

impl DownloadJobs {
    fn register(&self, id: String) -> Result<Arc<Job>> {
        let job = Job::new();
        let mut jobs = self.0.lock().map_err(|_| "errorDownload")?;
        jobs.insert(id, job.clone());
        Ok(job)
    }

    fn guard(&self, id: String) -> JobGuard<'_> {
        JobGuard { jobs: self, id }
    }

    fn control(&self, id: &str, action: &str, assets: Option<Vec<u64>>) -> Result<()> {
        let job = self.0.lock().ok().and_then(|jobs| jobs.get(id).cloned());
        match job {
            Some(job) => job.control(action, assets.as_deref()),
            None => Ok(()),
        }
    }
}

#[tauri::command]
fn control_download(
    jobs: State<'_, DownloadJobs>,
    job: String,
    action: String,
    assets: Option<Vec<u64>>,
) -> Result<()> {
    jobs.control(&job, &action, assets)
}

fn asset_part_key(repo: &Repo, asset: u64) -> String {
    format!(
        "asset|{}|{}|{}|{}",
        repo.provider.key(),
        repo.host,
        repo.project(),
        asset
    )
}

fn direct_part_key(link: &DirectLink) -> String {
    format!("direct|{}|{}", link.url, link.name)
}

fn part_path(folder: &Path, key: &str) -> PathBuf {
    folder.join(format!(".fetchdock-{:016x}.part", stable_id(key)))
}

#[tauri::command]
async fn discard_partial(
    directory: String,
    repo: Option<Repo>,
    asset_id: Option<u64>,
    link: Option<DirectLink>,
) -> Result<()> {
    let folder = Path::new(&directory);
    if !folder.is_absolute() {
        return Err("errorFolder".into());
    }
    let part = if let Some(link) = link {
        direct_url(&link.url)?;
        part_path(&folder.join("Direct Downloads"), &direct_part_key(&link))
    } else if let (Some(repo), Some(asset_id)) = (repo, asset_id) {
        let repo = normalized_repo(repo)?;
        part_path(folder, &asset_part_key(&repo, asset_id))
    } else {
        return Err("errorDownload".into());
    };
    match tokio::fs::remove_file(&part).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("errorWrite|{e}")),
    }
}

fn missing_error(release_id: Option<u64>) -> &'static str {
    if release_id.is_some() {
        "errorAssetMissing"
    } else {
        "errorRelease"
    }
}

fn token_auth(
    provider: Provider,
    host: &str,
    url: &mut Url,
    token: &str,
) -> Option<(&'static str, String)> {
    let same_host = url.host_str() == Some(host);
    match provider {
        Provider::Github => {
            let allowed = same_host
                || (host == "github.com"
                    && matches!(url.host_str(), Some("github.com" | "api.github.com")));
            allowed.then(|| ("authorization", format!("Bearer {token}")))
        }
        Provider::Gitee => {
            if same_host {
                url.query_pairs_mut().append_pair("access_token", token);
            }
            None
        }
        Provider::Gitlab => same_host.then(|| ("PRIVATE-TOKEN", token.to_string())),
        Provider::Gitcode => {
            if matches!(url.host_str(), Some("gitcode.com" | "api.gitcode.com")) {
                url.query_pairs_mut().append_pair("access_token", token);
            }
            None
        }
        Provider::Gitea => same_host.then(|| ("authorization", format!("token {token}"))),
    }
}

fn provider_request(
    client: &Client,
    repo: &Repo,
    url: Url,
    token: Option<&str>,
    accept: Option<&str>,
) -> RequestBuilder {
    let mut url = url;
    let header = token.and_then(|token| token_auth(repo.provider, &repo.host, &mut url, token));
    let mut request = client.get(url);
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    if let Some(accept) = accept {
        request = request.header(ACCEPT, accept);
    }
    request
}

fn download_host_allowed(repo: &Repo, url: &Url) -> bool {
    match repo.provider {
        Provider::Github => {
            url.host_str() == Some(repo.host.as_str())
                || (repo.host == "github.com"
                    && matches!(url.host_str(), Some("github.com" | "api.github.com")))
        }
        // GitLab release links may point at an external file host; credentials stay
        // limited to the GitLab host itself (see `token_auth`).
        Provider::Gitlab => true,
        Provider::Gitcode => matches!(url.host_str(), Some("gitcode.com" | "api.gitcode.com")),
        _ => url.host_str() == Some(repo.host.as_str()),
    }
}

async fn fetch_json<T: DeserializeOwned>(
    request: RequestBuilder,
    missing: &'static str,
) -> Result<T> {
    let response = request
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .map_err(|e| format!("errorApi|{}", e.without_url()))?;
    let status = response.status();
    if status == StatusCode::NOT_FOUND {
        return Err(missing.into());
    }
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        if response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|item| item == "0")
        {
            return Err("errorRate".into());
        }
        return Err("errorToken".into());
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err("errorRate".into());
    }
    response
        .error_for_status()
        .map_err(|e| format!("errorApi|{}", e.without_url()))?
        .json()
        .await
        .map_err(|e| format!("errorApi|{e}"))
}

async fn fetch_github_release(
    client: &Client,
    repo: &Repo,
    release_id: Option<u64>,
    include_source: bool,
    token: Option<&str>,
) -> Result<Release> {
    let release_path = release_id.map_or_else(|| "latest".into(), |id| id.to_string());
    let url = Url::parse(&format!(
        "{}/repos/{}/{}/releases/{release_path}",
        repo.api_base(),
        repo.owner,
        repo.name
    ))
    .map_err(|_| "errorApi")?;
    let request = provider_request(client, repo, url, token, Some("application/vnd.github+json"))
        .header("X-GitHub-Api-Version", "2022-11-28");
    let data: GithubRelease = fetch_json(request, missing_error(release_id)).await?;
    let github_assets = if data.assets.len() >= 30 {
        let mut page = 1;
        let mut assets = Vec::new();
        loop {
            let url = Url::parse(&data.assets_url).map_err(|_| "errorApi")?;
            let request = provider_request(
                client,
                repo,
                url,
                token,
                Some("application/vnd.github+json"),
            )
            .query(&[("per_page", 100), ("page", page)]);
            let values: Vec<GithubAsset> = fetch_json(request, "errorApi").await?;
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

#[derive(Deserialize)]
struct GiteeRelease {
    id: u64,
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GiteeAsset>,
}

#[derive(Deserialize)]
struct GiteeAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    browser_download_url: Option<String>,
}

#[derive(Deserialize)]
struct GiteeAttachFile {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    browser_download_url: Option<String>,
}

fn gitee_archive_url(repo: &Repo, tag: &str, tarball: bool) -> Option<String> {
    let kind = if tarball { "tarball" } else { "zipball" };
    let mut url = Url::parse(&format!(
        "{}/repos/{}/{}/{kind}",
        repo.api_base(),
        repo.owner,
        repo.name
    ))
    .ok()?;
    url.query_pairs_mut().append_pair("ref", tag);
    Some(url.into())
}

fn gitee_asset(repo: &Repo, tag: &str, asset: GiteeAsset, authenticated: bool) -> Option<Asset> {
    let url = asset.browser_download_url?;
    let name = if asset.name.trim().is_empty() {
        url.rsplit('/').next().unwrap_or("file").to_string()
    } else {
        asset.name
    };
    // Gitee web download URLs ignore access tokens, so private repos use the
    // archive endpoints, which accept `access_token`.
    let archive = url.contains("/archive/refs/") || url.contains("/repository/archive/");
    let api_url = if authenticated && archive {
        if url.ends_with(".tar.gz") {
            gitee_archive_url(repo, tag, true)
        } else if url.ends_with(".zip") {
            gitee_archive_url(repo, tag, false)
        } else {
            None
        }
    } else {
        None
    };
    Some(Asset {
        id: stable_id(&url),
        name,
        size: asset.size,
        digest: None,
        url,
        api_url,
    })
}

fn gitee_attachment_asset(repo: &Repo, release_id: u64, file: &GiteeAttachFile) -> Asset {
    let api_url = format!(
        "{}/repos/{}/{}/releases/{release_id}/attach_files/{}/download",
        repo.api_base(),
        repo.owner,
        repo.name,
        file.id
    );
    let url = file
        .browser_download_url
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| api_url.clone());
    Asset {
        id: file.id,
        name: if file.name.trim().is_empty() {
            url.rsplit('/').next().unwrap_or("file").to_string()
        } else {
            file.name.clone()
        },
        size: file.size,
        digest: None,
        url,
        api_url: Some(api_url),
    }
}

async fn fetch_gitee_attachments(
    client: &Client,
    repo: &Repo,
    release_id: u64,
    token: Option<&str>,
) -> Vec<GiteeAttachFile> {
    let mut files = Vec::new();
    for page in 1..=10 {
        let Ok(url) = Url::parse(&format!(
            "{}/repos/{}/{}/releases/{release_id}/attach_files",
            repo.api_base(),
            repo.owner,
            repo.name
        )) else {
            break;
        };
        let request = provider_request(client, repo, url, token, None)
            .query(&[("per_page", 100), ("page", page)]);
        let Ok(values) = fetch_json::<Vec<GiteeAttachFile>>(request, "errorApi").await else {
            break;
        };
        let has_more = values.len() == 100;
        files.extend(values);
        if !has_more {
            break;
        }
    }
    files
}

async fn fetch_gitee_release(
    client: &Client,
    repo: &Repo,
    release_id: Option<u64>,
    token: Option<&str>,
) -> Result<Release> {
    let release_path = release_id.map_or_else(|| "latest".into(), |id| id.to_string());
    let url = Url::parse(&format!(
        "{}/repos/{}/{}/releases/{release_path}",
        repo.api_base(),
        repo.owner,
        repo.name
    ))
    .map_err(|_| "errorApi")?;
    let data: GiteeRelease =
        fetch_json(provider_request(client, repo, url, token, None), missing_error(release_id))
            .await?;
    let id = data.id;
    let tag = data.tag_name;
    let attachments = if token.is_some() {
        fetch_gitee_attachments(client, repo, id, token).await
    } else {
        Vec::new()
    };
    let attached: HashMap<&str, &GiteeAttachFile> = attachments
        .iter()
        .map(|file| (file.name.as_str(), file))
        .collect();
    let known: HashSet<String> = data
        .assets
        .iter()
        .map(|asset| asset.name.clone())
        .collect();
    let authenticated = token.is_some();
    let mut assets: Vec<Asset> = data
        .assets
        .into_iter()
        .filter_map(|asset| match attached.get(asset.name.as_str()) {
            Some(file) => Some(gitee_attachment_asset(repo, id, file)),
            None => gitee_asset(repo, &tag, asset, authenticated),
        })
        .collect();
    for file in &attachments {
        if !known.contains(&file.name) {
            assets.push(gitee_attachment_asset(repo, id, file));
        }
    }
    Ok(Release {
        id,
        name: data
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| tag.clone()),
        url: repo.release_url(&tag),
        tag,
        published_at: data.published_at.or(data.created_at),
        updated_at: None,
        assets,
    })
}

#[derive(Deserialize)]
struct GitcodeRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    assets: Option<Vec<GitcodeAsset>>,
}

#[derive(Deserialize)]
struct GitcodeAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    digest: Option<String>,
    #[serde(default)]
    browser_download_url: Option<String>,
}

async fn fetch_gitcode_release(
    client: &Client,
    repo: &Repo,
    token: Option<&str>,
) -> Result<Release> {
    let url = Url::parse(&format!(
        "{}/repos/{}/{}/releases/latest",
        repo.api_base(),
        repo.owner,
        repo.name
    ))
    .map_err(|_| "errorApi")?;
    let data: GitcodeRelease =
        fetch_json(provider_request(client, repo, url, token, None), "errorRelease").await?;
    let assets = data
        .assets
        .unwrap_or_default()
        .into_iter()
        .filter_map(|asset| {
            let url = asset.browser_download_url?;
            let name = if asset.name.trim().is_empty() {
                url.rsplit('/').next().unwrap_or("file").to_string()
            } else {
                asset.name
            };
            Some(Asset {
                id: stable_id(&url),
                name,
                size: asset.size,
                // Only GitHub-style `sha256:` digests can be verified.
                digest: asset.digest.filter(|value| value.starts_with("sha256:")),
                url,
                api_url: None,
            })
        })
        .collect();
    let tag = data.tag_name;
    Ok(Release {
        id: stable_id(&format!("{}@{tag}", repo.slug())),
        name: data
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| tag.clone()),
        url: repo.release_url(&tag),
        tag,
        published_at: data.created_at,
        updated_at: None,
        assets,
    })
}

#[derive(Deserialize)]
struct GiteaRelease {
    id: u64,
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GiteaAsset>,
}

#[derive(Deserialize)]
struct GiteaAsset {
    id: u64,
    name: String,
    #[serde(default)]
    size: Option<u64>,
    browser_download_url: String,
}

async fn fetch_gitea_release(
    client: &Client,
    repo: &Repo,
    release_id: Option<u64>,
    token: Option<&str>,
) -> Result<Release> {
    let release_path = release_id.map_or_else(|| "latest".into(), |id| id.to_string());
    let url = Url::parse(&format!(
        "{}/repos/{}/{}/releases/{release_path}",
        repo.api_base(),
        repo.owner,
        repo.name
    ))
    .map_err(|_| "errorApi")?;
    let data: GiteaRelease =
        fetch_json(provider_request(client, repo, url, token, None), missing_error(release_id))
            .await?;
    let assets = data
        .assets
        .into_iter()
        .map(|asset| Asset {
            id: asset.id,
            name: asset.name,
            size: asset.size,
            digest: None,
            url: asset.browser_download_url,
            api_url: None,
        })
        .collect();
    let tag = data.tag_name;
    Ok(Release {
        id: data.id,
        name: data
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| tag.clone()),
        url: data
            .html_url
            .unwrap_or_else(|| repo.release_url(&tag)),
        tag,
        published_at: data.published_at.or(data.created_at),
        updated_at: None,
        assets,
    })
}

#[derive(Default, Deserialize)]
struct GitlabAssets {
    #[serde(default)]
    sources: Vec<GitlabSource>,
    #[serde(default)]
    links: Vec<GitlabLink>,
}

#[derive(Deserialize)]
struct GitlabSource {
    format: String,
    url: String,
}

#[derive(Deserialize)]
struct GitlabLink {
    name: String,
    url: String,
    #[serde(default)]
    direct_asset_url: Option<String>,
}

#[derive(Deserialize)]
struct GitlabRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    released_at: Option<String>,
    #[serde(default)]
    assets: GitlabAssets,
}

async fn fetch_gitlab_release(
    client: &Client,
    repo: &Repo,
    include_source: bool,
    token: Option<&str>,
) -> Result<Release> {
    let url = Url::parse(&format!(
        "{}/projects/{}/releases/latest",
        repo.api_base(),
        repo.project()
    ))
    .map_err(|_| "errorApi")?;
    let data: GitlabRelease =
        fetch_json(provider_request(client, repo, url, token, None), "errorRelease").await?;
    let GitlabRelease {
        tag_name: tag,
        name,
        created_at,
        released_at,
        assets: GitlabAssets { sources, links },
    } = data;
    let mut assets: Vec<Asset> = links
        .into_iter()
        .map(|link| {
            let url = link.direct_asset_url.unwrap_or(link.url);
            Asset {
                id: stable_id(&format!("{}|{url}", link.name)),
                name: link.name,
                size: None,
                digest: None,
                url,
                api_url: None,
            }
        })
        .collect();
    if include_source {
        for source in sources {
            assets.push(Asset {
                id: stable_id(&source.url),
                name: format!("Source code.{}", source.format),
                size: None,
                digest: None,
                url: source.url,
                api_url: None,
            });
        }
    }
    Ok(Release {
        id: stable_id(&format!("{}@{tag}", repo.slug())),
        name: name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| tag.clone()),
        url: repo.release_url(&tag),
        tag,
        published_at: released_at.or(created_at),
        updated_at: None,
        assets,
    })
}

async fn fetch_release(
    client: &Client,
    repo: &Repo,
    release_id: Option<u64>,
    include_source: bool,
    token: Option<&str>,
) -> Result<Release> {
    match repo.provider {
        Provider::Github => {
            fetch_github_release(client, repo, release_id, include_source, token).await
        }
        Provider::Gitee => fetch_gitee_release(client, repo, release_id, token).await,
        Provider::Gitlab => fetch_gitlab_release(client, repo, include_source, token).await,
        Provider::Gitcode => fetch_gitcode_release(client, repo, token).await,
        Provider::Gitea => fetch_gitea_release(client, repo, release_id, token).await,
    }
}

#[tauri::command]
async fn latest_release(
    client: State<'_, Client>,
    session: State<'_, SessionTokens>,
    repo: Repo,
    include_source: bool,
) -> Result<Release> {
    let repo = normalized_repo(repo)?;
    let token = session.value(repo.provider)?;
    fetch_release(&client, &repo, None, include_source, token.as_deref()).await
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

fn release_download_directory(root: &str, repo: &Repo, tag: &str, single: bool) -> Result<PathBuf> {
    let root = Path::new(root);
    if !root.is_absolute() {
        return Err("errorFolder".into());
    }
    if single {
        return Ok(root.to_path_buf());
    }
    // GitHub keeps its historical folder name; other services are prefixed by host
    // so identically named repositories never share a folder.
    let prefix = if repo.provider == Provider::Github {
        String::new()
    } else {
        format!("{}-", repo.host)
    };
    Ok(root.join(file_component(&format!(
        "{prefix}{}-{}-{tag}",
        repo.owner, repo.name
    ))))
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

fn content_range(response: &reqwest::Response) -> Option<(u64, Option<u64>)> {
    parse_content_range(response.headers().get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?)
}

fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let total = match total.trim() {
        "*" => None,
        value => Some(value.parse().ok()?),
    };
    Some((start, total))
}

fn expected_total(response: &reqwest::Response, offset: u64) -> Option<u64> {
    if response.status() == StatusCode::PARTIAL_CONTENT {
        content_range(response)
            .and_then(|(_, total)| total)
            .or_else(|| response.content_length().map(|len| len + offset))
    } else {
        response.content_length()
    }
}

fn candidate_targets<'a>(
    folder: &'a Path,
    filename: &'a str,
) -> impl Iterator<Item = PathBuf> + 'a {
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
    (0..1000).map(move |index| {
        if index == 0 {
            folder.join(filename)
        } else {
            folder.join(format!("{stem} ({index}){extension}"))
        }
    })
}

/// Moves a finished part file into place without overwriting existing files.
fn commit_part(part: &Path, folder: &Path, filename: &str) -> Result<()> {
    for target in candidate_targets(folder, filename) {
        match fs::hard_link(part, &target) {
            Ok(()) => {
                let _ = fs::remove_file(part);
                return Ok(());
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            // Some volumes do not support hard links; fall back to a rename.
            Err(_) => {
                if fs::rename(part, &target).is_ok() {
                    return Ok(());
                }
            }
        }
    }
    Err("errorWrite".into())
}

fn status_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Done => "done",
        Outcome::Paused => "paused",
        Outcome::Cancelled => "cancelled",
    }
}

async fn download_asset(
    client: &Client,
    repo: &Repo,
    folder: &Path,
    asset: &Asset,
    progress: &mut Progress,
    channel: &Channel<Progress>,
    token: Option<&str>,
    job: &Job,
) -> Result<Outcome> {
    let filename = file_component(&asset.name);
    let primary = folder.join(&filename);
    if verified_file(&primary, asset).await? {
        progress.status = "skipped";
        progress.received = asset.size.unwrap_or(0);
        return Ok(Outcome::Done);
    }
    if let Some(outcome) = job.stop(asset.id) {
        progress.status = status_name(outcome);
        progress.send(channel);
        return Ok(outcome);
    }
    // Private assets go through provider APIs: GitHub redirects the API download
    // to a signed URL, while Gitee serves archives and attachments there too.
    let authenticated_asset = token.is_some() && asset.api_url.is_some();
    let raw = if authenticated_asset {
        asset.api_url.as_deref().unwrap_or(&asset.url)
    } else {
        &asset.url
    };
    let url = Url::parse(raw).map_err(|_| "errorDownload")?;
    if url.scheme() != "https" || !download_host_allowed(repo, &url) {
        return Err("errorDownload".into());
    }
    let host = url.host_str().unwrap_or_default().to_string();
    let accept = (authenticated_asset && repo.provider == Provider::Github)
        .then_some("application/octet-stream");
    let part = part_path(folder, &asset_part_key(repo, asset.id));
    let digest = asset
        .digest
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"));
    let mut retried = false;
    loop {
        let offset = tokio::fs::metadata(&part)
            .await
            .map(|meta| meta.len())
            .unwrap_or(0);
        let offset = if asset.size.is_some_and(|size| offset > size) {
            let _ = tokio::fs::remove_file(&part).await;
            0
        } else {
            offset
        };
        let mut request = provider_request(client, repo, url.clone(), token, accept);
        if offset > 0 {
            request = request.header(RANGE, format!("bytes={offset}-"));
        }
        let response = request
            .send()
            .await
            .map_err(|e| format!("errorDownload|{host}: {}", e.without_url()))?;
        let status = response.status();
        if matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return Err(format!("errorDownloadAuth|{host}"));
        }
        if status == StatusCode::RANGE_NOT_SATISFIABLE && offset > 0 && !retried {
            // The partial file no longer matches the remote file; start over.
            let _ = tokio::fs::remove_file(&part).await;
            retried = true;
            continue;
        }
        let response = response
            .error_for_status()
            .map_err(|e| format!("errorDownload|{host}: {}", e.without_url()))?;
        if response.status() == StatusCode::PARTIAL_CONTENT
            && content_range(&response).map(|(start, _)| start) != Some(offset)
        {
            drop(response);
            let _ = tokio::fs::remove_file(&part).await;
            if retried {
                return Err(format!("errorDownload|{host}"));
            }
            retried = true;
            continue;
        }
        progress.total = asset.size.or_else(|| expected_total(&response, offset));
        return write_download(
            response, &part, folder, &filename, offset, digest, progress, channel, job, asset.id,
        )
        .await;
    }
}

async fn write_download(
    response: reqwest::Response,
    part: &Path,
    folder: &Path,
    filename: &str,
    offset: u64,
    digest: Option<&str>,
    progress: &mut Progress,
    channel: &Channel<Progress>,
    job: &Job,
    key: u64,
) -> Result<Outcome> {
    let mut sha = Sha256::new();
    let mut file = if offset > 0 {
        let mut existing = tokio::fs::File::open(part)
            .await
            .map_err(|e| format!("errorWrite|{e}"))?;
        let mut buffer = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        progress.received = offset;
        progress.send(channel);
        loop {
            if let Some(outcome) = job.stop(key) {
                progress.status = status_name(outcome);
                progress.send(channel);
                return Ok(outcome);
            }
            let read = existing
                .read(&mut buffer)
                .await
                .map_err(|e| format!("errorWrite|{e}"))?;
            if read == 0 {
                break;
            }
            sha.update(&buffer[..read]);
            total += read as u64;
        }
        drop(existing);
        if total != offset {
            let _ = tokio::fs::remove_file(part).await;
            return Err("errorWrite".into());
        }
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(part)
            .await
            .map_err(|e| format!("errorWrite|{e}"))?
    } else {
        tokio::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(part)
            .await
            .map_err(|e| format!("errorWrite|{e}"))?
    };
    progress.received = offset;
    progress.send(channel);

    let mut changes = job.subscribe();
    let mut listening = true;
    let mut bytes = response.bytes_stream();
    let mut update = Instant::now();
    let outcome = loop {
        if let Some(outcome) = job.stop(key) {
            break outcome;
        }
        let item = tokio::select! {
            biased;
            changed = changes.changed(), if listening => {
                if changed.is_err() {
                    // The job is always alive here; stop listening rather than spin.
                    listening = false;
                }
                continue;
            }
            item = bytes.next() => item,
        };
        let Some(item) = item else {
            break Outcome::Done;
        };
        // Network failures keep the part file so the next attempt can resume.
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
    };
    match outcome {
        Outcome::Paused => {
            file.flush().await.map_err(|e| format!("errorWrite|{e}"))?;
            drop(file);
            progress.status = "paused";
            progress.send(channel);
            return Ok(outcome);
        }
        Outcome::Cancelled => {
            drop(file);
            let _ = tokio::fs::remove_file(part).await;
            progress.status = "cancelled";
            progress.send(channel);
            return Ok(outcome);
        }
        Outcome::Done => {}
    }
    if progress
        .total
        .is_some_and(|expected| expected != progress.received)
    {
        drop(file);
        let _ = tokio::fs::remove_file(part).await;
        return Err("errorSize".into());
    }
    if let Some(digest) = digest {
        if !format!("{:x}", sha.finalize()).eq_ignore_ascii_case(digest) {
            drop(file);
            let _ = tokio::fs::remove_file(part).await;
            return Err("errorDigest".into());
        }
    }
    file.flush().await.map_err(|e| format!("errorWrite|{e}"))?;
    drop(file);
    commit_part(part, folder, filename)?;
    Ok(Outcome::Done)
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
    session: State<'_, SessionTokens>,
    jobs: State<'_, DownloadJobs>,
    repo: Repo,
    directory: String,
    include_source: bool,
    job: String,
    on_progress: Channel<Progress>,
    selection: Option<AssetSelection>,
) -> Result<DownloadResult> {
    let repo = normalized_repo(repo)?;
    let token = session.value(repo.provider)?;
    let _guard = jobs.guard(job.clone());
    let job = jobs.register(job)?;
    let release = fetch_release(
        &client,
        &repo,
        selection.as_ref().map(|selection| selection.release_id),
        include_source,
        token.as_deref(),
    )
    .await?;
    let assets = select_assets(&release, selection.as_ref())?;
    let single = selection
        .as_ref()
        .is_some_and(|selection| !selection.in_release_folder);
    let mut folder = release_download_directory(&directory, &repo, &release.tag, single)?;
    if let Some(selection) = selection.as_ref() {
        // A paused asset may have been saved to the other candidate folder
        // (single assets live in the root, release batches in a subfolder).
        // Continue from an existing partial file wherever it is.
        let key = asset_part_key(&repo, selection.asset_id);
        if !part_path(&folder, &key).is_file() {
            let alternative = release_download_directory(&directory, &repo, &release.tag, !single)?;
            if part_path(&alternative, &key).is_file() {
                folder = alternative;
            }
        }
    }
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|e| format!("errorWrite|{e}"))?;
    let total = assets.len();
    let results = stream::iter(assets.into_iter().map(|asset| {
        let client = &*client;
        let repo = &repo;
        let folder = &folder;
        let channel = &on_progress;
        let token = token.as_deref();
        let job = &*job;
        async move {
            let received = tokio::fs::metadata(part_path(folder, &asset_part_key(repo, asset.id)))
                .await
                .map(|meta| meta.len())
                .unwrap_or(0);
            let mut progress = Progress {
                id: asset.id,
                name: asset.name.clone(),
                status: "running",
                received,
                total: asset.size,
                error: None,
            };
            progress.send(channel);
            let result = download_asset(
                client,
                repo,
                folder,
                &asset,
                &mut progress,
                channel,
                token,
                job,
            )
            .await;
            match &result {
                Ok(Outcome::Done) if progress.status != "skipped" => progress.status = "done",
                Ok(Outcome::Done) => {}
                Ok(outcome) => progress.status = status_name(*outcome),
                Err(error) => {
                    progress.status = "failed";
                    progress.error = Some(error.clone());
                }
            }
            progress.send(channel);
            result
        }
    }))
    .buffer_unordered(3)
    .collect::<Vec<_>>()
    .await;
    let count = |wanted: Outcome| {
        results
            .iter()
            .filter(|result| matches!(result, Ok(outcome) if *outcome == wanted))
            .count()
    };
    let succeeded = count(Outcome::Done);
    let paused = count(Outcome::Paused);
    let cancelled = count(Outcome::Cancelled);
    Ok(DownloadResult {
        directory: folder.to_string_lossy().into_owned(),
        succeeded,
        failed: total - succeeded - paused - cancelled,
        paused,
        cancelled,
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkResult {
    directory: String,
    status: &'static str,
}

async fn download_direct_file(
    client: &Client,
    link: &DirectLink,
    root: &Path,
    channel: &Channel<Progress>,
    job: &Job,
) -> Result<LinkResult> {
    let url = direct_url(&link.url)?;
    if !root.is_absolute() {
        return Err("errorFolder".into());
    }
    let folder = root.join("Direct Downloads");
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|e| format!("errorWrite|{e}"))?;
    let directory = folder.to_string_lossy().into_owned();
    let fallback = if link.name.is_empty() {
        url.path_segments()
            .and_then(|mut segments| segments.next_back())
            .unwrap_or("download")
            .to_string()
    } else {
        link.name.clone()
    };
    let mut progress = Progress {
        id: 0,
        name: fallback,
        status: "running",
        received: 0,
        total: None,
        error: None,
    };
    if let Some(outcome) = job.stop(0) {
        progress.status = status_name(outcome);
        progress.send(channel);
        return Ok(LinkResult {
            directory,
            status: progress.status,
        });
    }
    let part = part_path(&folder, &direct_part_key(link));
    let mut retried = false;
    let (response, offset) = loop {
        let offset = tokio::fs::metadata(&part)
            .await
            .map(|meta| meta.len())
            .unwrap_or(0);
        let mut request = client.get(url.clone());
        if offset > 0 {
            request = request.header(RANGE, format!("bytes={offset}-"));
        }
        let response = request
            .send()
            .await
            .map_err(|e| format!("errorDownload|{}", e.without_url()))?;
        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE && offset > 0 && !retried {
            let _ = tokio::fs::remove_file(&part).await;
            retried = true;
            continue;
        }
        let response = response
            .error_for_status()
            .map_err(|e| format!("errorDownload|{}", e.without_url()))?;
        if response.status() == StatusCode::PARTIAL_CONTENT
            && content_range(&response).map(|(start, _)| start) != Some(offset)
        {
            drop(response);
            let _ = tokio::fs::remove_file(&part).await;
            if retried {
                return Err("errorDownload".into());
            }
            retried = true;
            continue;
        }
        break (response, offset);
    };
    let name = direct_filename(&response, &link.name, &url);
    progress.name = name.clone();
    progress.total = expected_total(&response, offset);
    let outcome = write_download(
        response, &part, &folder, &name, offset, None, &mut progress, channel, job, 0,
    )
    .await?;
    progress.status = status_name(outcome);
    progress.send(channel);
    Ok(LinkResult {
        directory,
        status: progress.status,
    })
}

#[tauri::command]
async fn download_link(
    client: State<'_, DirectClient>,
    jobs: State<'_, DownloadJobs>,
    link: DirectLink,
    directory: String,
    job: String,
    on_progress: Channel<Progress>,
) -> Result<LinkResult> {
    let _guard = jobs.guard(job.clone());
    let job = jobs.register(job)?;
    download_direct_file(&client.0, &link, Path::new(&directory), &on_progress, &job).await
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
fn open_release(app: AppHandle, url: String, host: Option<String>) -> Result<()> {
    let parsed = Url::parse(&url).map_err(|_| "errorOpen")?;
    let known = matches!(
        parsed.host_str(),
        Some("github.com" | "gitee.com" | "gitlab.com" | "gitcode.com")
    );
    let configured = host.is_some_and(|host| parsed.host_str() == Some(host.as_str()));
    if parsed.scheme() != "https" || !(known || configured) {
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
            provider: Provider::Github,
            host: default_host(),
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

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn create_tray(app: &AppHandle, language: Option<&str>) -> tauri::Result<()> {
    use tauri::{
        menu::{Menu, MenuItem},
        tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    };
    let chinese = language.is_some_and(|code| code.starts_with("zh"));
    let show = MenuItem::with_id(
        app,
        "show",
        if chinese {
            "显示 FetchDock"
        } else {
            "Show FetchDock"
        },
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(
        app,
        "quit",
        if chinese {
            "退出 FetchDock"
        } else {
            "Quit FetchDock"
        },
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(app, &[&show, &quit])?;
    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("FetchDock")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn main() {
    let client = http_client().expect("Could not initialize HTTP client");
    tauri::Builder::default()
        .manage(client)
        .manage(PendingUpdate::default())
        .manage(DirectClient(
            direct_client().expect("Could not initialize direct downloads"),
        ))
        .manage(SessionTokens::default())
        .manage(DownloadJobs::default())
        .manage(WindowBehavior::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let settings = read_settings(app.handle()).ok();
            if let Some(settings) = settings.as_ref() {
                if let Ok(mut behavior) = app.state::<WindowBehavior>().0.lock() {
                    *behavior = settings.close_behavior;
                }
            }
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            create_tray(
                app.handle(),
                settings
                    .as_ref()
                    .and_then(|value| value.language.as_deref()),
            )?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let minimize = window
                    .app_handle()
                    .state::<WindowBehavior>()
                    .0
                    .lock()
                    .is_ok_and(|behavior| *behavior == CloseBehavior::Minimize);
                if minimize {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            parse_repo,
            parse_link,
            download_link,
            control_download,
            discard_partial,
            load_settings,
            save_settings,
            token_store::load_token_status,
            token_store::set_provider_tokens,
            check_app_update,
            install_app_update,
            latest_release,
            download_release,
            open_directory,
            open_release
        ])
        .build(tauri::generate_context!())
        .expect("Could not run FetchDock")
        .run(|_app, _event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } = _event
            {
                if !has_visible_windows {
                    show_main(_app);
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_pause_resume_and_cancel_per_asset() {
        let job = Job::new();
        assert_eq!(job.stop(1), None);
        let mut rx = job.subscribe();
        let _ = rx.borrow_and_update();
        job.control("pause", Some(&[1])).unwrap();
        assert!(rx.has_changed().unwrap());
        assert_eq!(job.state(1), JOB_PAUSED);
        assert_eq!(job.state(2), JOB_RUNNING);
        job.control("resume", Some(&[1])).unwrap();
        assert_eq!(job.state(1), JOB_RUNNING);
        // A job-wide pause overrides every asset; a single resume overrides it again.
        job.control("pause", None).unwrap();
        assert_eq!(job.stop(2), Some(Outcome::Paused));
        job.control("resume", Some(&[2])).unwrap();
        assert_eq!(job.state(2), JOB_RUNNING);
        job.control("cancel", Some(&[2])).unwrap();
        assert_eq!(job.stop(2), Some(Outcome::Cancelled));
        job.control("cancel", None).unwrap();
        assert_eq!(job.state(1), JOB_CANCELLED);
        assert_eq!(job.state(2), JOB_CANCELLED);
        assert!(job.control("bogus", None).is_err());
    }

    #[test]
    fn jobs_registry_controls_running_jobs_and_forgets_finished_ones() {
        let jobs = DownloadJobs::default();
        {
            let job = jobs.register("a".into()).unwrap();
            let _guard = jobs.guard("a".into());
            jobs.control("a", "pause", Some(vec![7])).unwrap();
            assert_eq!(job.state(7), JOB_PAUSED);
        }
        // Unknown or finished jobs are ignored instead of failing a stale click.
        jobs.control("a", "cancel", None).unwrap();
    }

    #[test]
    fn part_files_are_stable_and_commit_without_overwriting() {
        let directory = tempfile::tempdir().unwrap();
        let repo = Repo::parse("owner/project", None).unwrap();
        let key = asset_part_key(&repo, 42);
        assert_eq!(key, asset_part_key(&repo, 42));
        assert_ne!(key, asset_part_key(&repo, 43));
        let part = part_path(directory.path(), &key);
        assert!(part
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with(".fetchdock-"));
        assert_eq!(part.extension().and_then(|ext| ext.to_str()), Some("part"));

        fs::write(&part, b"new").unwrap();
        fs::write(directory.path().join("file.zip"), b"old").unwrap();
        commit_part(&part, directory.path(), "file.zip").unwrap();
        assert!(!part.exists());
        assert_eq!(fs::read(directory.path().join("file.zip")).unwrap(), b"old");
        assert_eq!(
            fs::read(directory.path().join("file (1).zip")).unwrap(),
            b"new"
        );
    }

    #[test]
    fn content_range_reports_resume_position_and_total() {
        assert_eq!(parse_content_range("bytes 100-199/200"), Some((100, Some(200))));
        assert_eq!(parse_content_range("bytes 100-199/*"), Some((100, None)));
        assert_eq!(parse_content_range("bytes 0-0/1"), Some((0, Some(1))));
        assert_eq!(parse_content_range("items 100-199/200"), None);
        assert_eq!(parse_content_range("bytes 100/200"), None);
    }

    #[test]
    fn release_downloads_use_the_root_or_one_subfolder() {
        let repo = Repo::parse("owner/project", None).unwrap();
        let root = std::env::temp_dir();
        let root_name = root.to_str().unwrap();
        assert_eq!(
            release_download_directory(root_name, &repo, "v1.0.0", true).unwrap(),
            root
        );
        assert_eq!(
            release_download_directory(root_name, &repo, "test/v1.0.0", false).unwrap(),
            root.join("owner-project-test_v1.0.0")
        );
        let gitee = Repo::parse("https://gitee.com/owner/project", None).unwrap();
        assert_eq!(
            release_download_directory(root_name, &gitee, "v1.0.0", false).unwrap(),
            root.join("gitee.com-owner-project-v1.0.0")
        );
    }

    #[test]
    fn parses_repositories_for_every_supported_provider() {
        let github = Repo::parse("https://github.com/sliencio/croon_client/releases/latest", None)
            .unwrap();
        assert_eq!(github.provider, Provider::Github);
        assert_eq!(github.host, "github.com");
        assert!(github.same_as(&Repo::parse("SLIENCIO/croon_client.git", None).unwrap()));

        let gitee = Repo::parse("gitee.com/sliencio/croon_client/releases", None).unwrap();
        assert_eq!(gitee.provider, Provider::Gitee);
        assert_eq!(gitee.host, "gitee.com");
        assert_eq!(gitee.slug(), "sliencio/croon_client");
        assert!(!gitee.same_as(&github));

        let gitlab = Repo::parse("https://gitlab.com/group/sub/project/-/releases", None).unwrap();
        assert_eq!(gitlab.provider, Provider::Gitlab);
        assert_eq!(gitlab.owner, "group/sub");
        assert_eq!(gitlab.name, "project");
        assert_eq!(gitlab.slug(), "group/sub/project");
        assert_eq!(
            gitlab.release_url("v1.0.0"),
            "https://gitlab.com/group/sub/project/-/releases/v1.0.0"
        );

        let gitcode =
            Repo::parse("https://gitcode.com/sliencio/croon_client/releases/tag/v1", None).unwrap();
        assert_eq!(gitcode.provider, Provider::Gitcode);
        assert_eq!(gitcode.host, "gitcode.com");
        assert_eq!(gitcode.slug(), "sliencio/croon_client");
        assert_eq!(
            gitcode.release_url("v1.0.0"),
            "https://gitcode.com/sliencio/croon_client/releases/tag/v1.0.0"
        );

        let gitea =
            Repo::parse("https://git.example.com/owner/repo.git", Some(Provider::Gitea)).unwrap();
        assert_eq!(gitea.provider, Provider::Gitea);
        assert_eq!(gitea.host, "git.example.com");
        assert_eq!(
            gitea.release_url("v1.0.0"),
            "https://git.example.com/owner/repo/releases/tag/v1.0.0"
        );
    }

    #[test]
    fn rejects_invalid_repositories() {
        assert_eq!(
            Repo::parse("https://example.org/sliencio/croon_client", None).unwrap_err(),
            "errorProvider"
        );
        assert!(Repo::parse("https://example.org@github.com/owner/repo", None).is_err());
        assert!(Repo::parse("owner/repo/issues", None).is_err());
        assert!(Repo::parse("https://github.com/owner", None).is_err());
        assert!(Repo::parse("https://github.com/owner/repo?token=1", None).is_err());
        assert!(Repo::parse("https://gitlab.com/owner", None).is_err());
        assert!(Repo::parse("https://example.org/owner/repo", Some(Provider::Gitea)).is_ok());
    }

    #[test]
    fn builds_provider_api_bases_and_project_paths() {
        let github = Repo::parse("o/p", None).unwrap();
        assert_eq!(github.api_base(), "https://api.github.com");
        assert_eq!(github.project(), "o/p");
        assert_eq!(
            github.release_url("v1"),
            "https://github.com/o/p/releases/tag/v1"
        );

        let gitee = Repo::parse("https://gitee.com/o/p", None).unwrap();
        assert_eq!(gitee.api_base(), "https://gitee.com/api/v5");

        let gitlab = Repo::parse("https://gitlab.com/group/project", None).unwrap();
        assert_eq!(gitlab.api_base(), "https://gitlab.com/api/v4");
        assert_eq!(gitlab.project(), "group%2Fproject");

        let gitcode = Repo::parse("https://gitcode.com/o/p", None).unwrap();
        assert_eq!(gitcode.api_base(), "https://api.gitcode.com/api/v5");
        assert_eq!(gitcode.project(), "o/p");

        let gitea =
            Repo::parse("https://git.example.com/o/p", Some(Provider::Gitea)).unwrap();
        assert_eq!(gitea.api_base(), "https://git.example.com/api/v1");

        let enterprise =
            Repo::parse("https://github.example.com/o/p", Some(Provider::Github)).unwrap();
        assert_eq!(enterprise.api_base(), "https://github.example.com/api/v3");
    }

    #[test]
    fn sends_tokens_only_to_the_matching_service() {
        let mut gitee = Url::parse("https://gitee.com/o/r/releases/download/v1/a.zip").unwrap();
        assert!(token_auth(Provider::Gitee, "gitee.com", &mut gitee, "secret").is_none());
        assert!(gitee
            .query()
            .is_some_and(|query| query.contains("access_token=secret")));

        let mut external = Url::parse("https://cdn.example.com/a.zip").unwrap();
        assert_eq!(
            token_auth(Provider::Gitlab, "gitlab.com", &mut external, "secret"),
            None
        );
        assert!(external.query().is_none());

        let mut archive =
            Url::parse("https://gitlab.com/api/v4/projects/1/repository/archive.tar.gz").unwrap();
        assert_eq!(
            token_auth(Provider::Gitlab, "gitlab.com", &mut archive, "secret"),
            Some(("PRIVATE-TOKEN", "secret".to_string()))
        );

        let mut api = Url::parse("https://api.github.com/repos/o/r/releases/latest").unwrap();
        assert_eq!(
            token_auth(Provider::Github, "github.com", &mut api, "secret"),
            Some(("authorization", "Bearer secret".to_string()))
        );

        let mut gitcode =
            Url::parse("https://api.gitcode.com/api/v5/repos/o/r/releases/latest").unwrap();
        assert!(token_auth(Provider::Gitcode, "gitcode.com", &mut gitcode, "secret").is_none());
        assert!(gitcode
            .query()
            .is_some_and(|query| query.contains("access_token=secret")));

        let mut enterprise_asset =
            Url::parse("https://github.example.com/o/r/releases/download/v1/a.zip").unwrap();
        assert_eq!(
            token_auth(Provider::Github, "github.example.com", &mut enterprise_asset, "secret"),
            Some(("authorization", "Bearer secret".to_string()))
        );
        let mut public = Url::parse("https://api.github.com/repos/o/r").unwrap();
        assert_eq!(
            token_auth(Provider::Github, "github.example.com", &mut public, "secret"),
            None
        );
    }

    #[test]
    fn downloads_only_from_the_repository_service() {
        let github = Repo::parse("o/p", None).unwrap();
        assert!(download_host_allowed(
            &github,
            &Url::parse("https://api.github.com/repos/o/p/releases/assets/1").unwrap()
        ));
        assert!(!download_host_allowed(
            &github,
            &Url::parse("https://objects.githubusercontent.com/x").unwrap()
        ));

        let gitea =
            Repo::parse("https://git.example.com/o/p", Some(Provider::Gitea)).unwrap();
        assert!(download_host_allowed(
            &gitea,
            &Url::parse("https://git.example.com/o/p/releases/download/v1/a.zip").unwrap()
        ));
        assert!(!download_host_allowed(
            &gitea,
            &Url::parse("https://github.com/o/p").unwrap()
        ));

        let gitlab = Repo::parse("https://gitlab.com/o/p", None).unwrap();
        assert!(download_host_allowed(
            &gitlab,
            &Url::parse("https://downloads.example.com/tool.zip").unwrap()
        ));

        let gitcode = Repo::parse("https://gitcode.com/o/p", None).unwrap();
        assert!(download_host_allowed(
            &gitcode,
            &Url::parse("https://gitcode.com/o/p/releases/download/v1/a.zip").unwrap()
        ));
        assert!(download_host_allowed(
            &gitcode,
            &Url::parse(
                "https://api.gitcode.com/api/v5/repos/o/p/releases/v1/attach_files/a.zip/download"
            )
            .unwrap()
        ));
        assert!(!download_host_allowed(
            &gitcode,
            &Url::parse("https://github.com/o/p").unwrap()
        ));
    }

    #[test]
    fn older_settings_default_to_github_and_quit() {
        let repo: Repo = serde_json::from_str(r#"{"owner":"o","name":"p"}"#).unwrap();
        assert_eq!(repo.provider, Provider::Github);
        assert_eq!(repo.host, "github.com");

        let settings: Settings = serde_json::from_str(
            r#"{"repos":[],"links":[],"directory":"/tmp","includeSource":false,"language":null}"#,
        )
        .unwrap();
        assert_eq!(settings.close_behavior, CloseBehavior::Quit);
        assert_eq!(
            serde_json::to_string(&CloseBehavior::Minimize).unwrap(),
            "\"minimize\""
        );
        assert_eq!(
            serde_json::from_str::<CloseBehavior>("\"quit\"").unwrap(),
            CloseBehavior::Quit
        );
    }

    #[test]
    fn sanitizes_release_tags_and_windows_reserved_names() {
        assert_eq!(file_component("release/v1:beta"), "release_v1_beta");
        assert_eq!(file_component("NUL.zip"), "_NUL.zip");
        assert_eq!(file_component("../../"), "_.._");
        assert_eq!(file_component(".."), "release");
    }

    #[test]
    fn generated_ids_survive_a_javascript_round_trip() {
        for value in [
            "https://gitee.com/o/p/releases/download/v1/a.zip",
            "https://gitcode.com/o/p/releases/download/v1/a.zip",
            "o/p@v1.0.0",
            "",
        ] {
            let id = stable_id(value);
            assert!(id <= MAX_SAFE_ID);
            assert_eq!(id, stable_id(value));
            assert_eq!(id as f64 as u64, id);
        }
    }

    #[test]
    fn builds_gitee_private_download_endpoints() {
        let repo = Repo::parse("https://gitee.com/o/p", None).unwrap();
        assert_eq!(
            gitee_archive_url(&repo, "v1", false).as_deref(),
            Some("https://gitee.com/api/v5/repos/o/p/zipball?ref=v1")
        );
        assert_eq!(
            gitee_archive_url(&repo, "v1", true).as_deref(),
            Some("https://gitee.com/api/v5/repos/o/p/tarball?ref=v1")
        );

        let archive = GiteeAsset {
            name: "v1.zip".into(),
            size: None,
            browser_download_url: Some(
                "https://gitee.com/o/p/archive/refs/tags/v1.zip".into(),
            ),
        };
        let mapped = gitee_asset(&repo, "v1", archive, true).unwrap();
        assert_eq!(
            mapped.api_url.as_deref(),
            Some("https://gitee.com/api/v5/repos/o/p/zipball?ref=v1")
        );
        let public = GiteeAsset {
            name: "v1.zip".into(),
            size: None,
            browser_download_url: Some(
                "https://gitee.com/o/p/archive/refs/tags/v1.zip".into(),
            ),
        };
        assert!(gitee_asset(&repo, "v1", public, false)
            .unwrap()
            .api_url
            .is_none());

        let file = GiteeAttachFile {
            id: 42,
            name: "tool.exe".into(),
            size: Some(10),
            browser_download_url: None,
        };
        let asset = gitee_attachment_asset(&repo, 7, &file);
        assert_eq!(asset.id, 42);
        assert_eq!(asset.size, Some(10));
        assert_eq!(asset.url, asset.api_url.clone().unwrap());
        assert_eq!(
            asset.api_url.as_deref(),
            Some("https://gitee.com/api/v5/repos/o/p/releases/7/attach_files/42/download")
        );
    }

    #[test]
    #[ignore = "requires access to github.com"]
    fn retrieves_and_downloads_a_real_release_asset() {
        tauri::async_runtime::block_on(async {
            let client = http_client().unwrap();
            let custom_repo = std::env::var("RELEASE_DOWNLOADER_TEST_REPO").ok();
            let token = std::env::var("RELEASE_DOWNLOADER_TEST_TOKEN").ok();
            let repo = Repo::parse(custom_repo.as_deref().unwrap_or("cli/cli"), None).unwrap();
            let release = fetch_release(&client, &repo, None, false, token.as_deref())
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
                in_release_folder: false,
            };
            let selected_release = fetch_release(
                &client,
                &repo,
                Some(selection.release_id),
                false,
                token.as_deref(),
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
                    in_release_folder: false,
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
            let job = Job::new();
            download_asset(
                &client,
                &repo,
                directory.path(),
                asset,
                &mut progress,
                &channel,
                token.as_deref(),
                &job,
            )
            .await
            .unwrap();
            assert_eq!(Some(progress.received), asset.size);
            assert!(directory.path().join(file_component(&asset.name)).is_file());
            if asset.digest.is_some() {
                download_asset(
                    &client,
                    &repo,
                    directory.path(),
                    asset,
                    &mut progress,
                    &channel,
                    token.as_deref(),
                    &job,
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
            let result = download_direct_file(
                &direct_client().unwrap(),
                &link,
                directory.path(),
                &channel,
                &Job::new(),
            )
            .await
            .unwrap();
            assert_eq!(result.status, "done");
            assert_eq!(
                fs::read(Path::new(&result.directory).join("文件.bin")).unwrap(),
                b"data"
            );
        });
        server.join().unwrap();
    }

    #[test]
    #[ignore = "requires access to github.com"]
    fn resumes_a_real_release_asset_after_pause() {
        tauri::async_runtime::block_on(async {
            let client = http_client().unwrap();
            let repo = Repo::parse("cli/cli", None).unwrap();
            let asset = Asset {
                id: 99,
                name: "gh_2.60.0_windows_amd64.zip".into(),
                size: Some(13135095),
                digest: None,
                url: "https://github.com/cli/cli/releases/download/v2.60.0/gh_2.60.0_windows_amd64.zip".into(),
                api_url: None,
            };
            let directory = tempfile::tempdir().unwrap();
            let part = part_path(directory.path(), &asset_part_key(&repo, asset.id));
            let job = Job::new();
            let control = job.clone();
            let task = {
                let client = client.clone();
                let repo = repo.clone();
                let asset = asset.clone();
                let root = directory.path().to_path_buf();
                tauri::async_runtime::spawn(async move {
                    let channel = Channel::<Progress>::new(|_| Ok(()));
                    let mut progress = Progress {
                        id: asset.id,
                        name: asset.name.clone(),
                        status: "running",
                        received: 0,
                        total: asset.size,
                        error: None,
                    };
                    let outcome =
                        download_asset(&client, &repo, &root, &asset, &mut progress, &channel, None, &job).await;
                    (outcome, progress)
                })
            };
            for _ in 0..1000 {
                if std::fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0) >= 512 * 1024 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let before = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            assert!(before > 0, "no partial data was written before pausing");
            control.control("pause", None).unwrap();
            let (outcome, progress) = task.await.unwrap();
            assert_eq!(outcome.unwrap(), Outcome::Paused);
            assert_eq!(progress.status, "paused");
            assert!(std::fs::metadata(&part).unwrap().len() >= before);
            assert!(!directory.path().join(file_component(&asset.name)).exists());
            let channel = Channel::<Progress>::new(|_| Ok(()));
            let mut progress = Progress {
                id: asset.id,
                name: asset.name.clone(),
                status: "running",
                received: 0,
                total: asset.size,
                error: None,
            };
            let outcome =
                download_asset(&client, &repo, directory.path(), &asset, &mut progress, &channel, None, &Job::new())
                    .await
                    .unwrap();
            assert_eq!(outcome, Outcome::Done);
            assert_eq!(Some(progress.received), asset.size);
            let target = directory.path().join(file_component(&asset.name));
            assert_eq!(std::fs::metadata(&target).unwrap().len(), asset.size.unwrap());
            assert!(!part.exists());
        });
    }

    #[test]
    fn paused_downloads_keep_the_part_file_and_resume_with_range() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        let payload: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let half = payload.len() / 2;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let body = payload.clone();
        let server = std::thread::spawn(move || {
            fn read_headers(reader: &mut BufReader<std::net::TcpStream>) -> Vec<String> {
                let mut lines = Vec::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    lines.push(line.to_ascii_lowercase());
                }
                lines
            }
            // First response: send half, then stall so the client has time to pause.
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            read_headers(&mut reader);
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            socket.write_all(&body[..half]).unwrap();
            socket.flush().unwrap();
            std::thread::sleep(Duration::from_millis(400));
            drop(socket);
            // Second response: continue from the requested offset.
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let headers = read_headers(&mut reader);
            let range = headers
                .iter()
                .find_map(|line| line.strip_prefix("range: bytes="))
                .unwrap_or_else(|| panic!("missing range header: {headers:?}"));
            let start: usize = range.trim().trim_end_matches('-').parse().unwrap();
            assert_eq!(start, half);
            write!(
                socket,
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                body.len() - start,
                start,
                body.len() - 1,
                body.len()
            )
            .unwrap();
            socket.write_all(&body[start..]).unwrap();
        });

        let link = parse_link(format!("http://{address}/payload.bin"), String::new()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("Direct Downloads");
        let part = part_path(&folder, &direct_part_key(&link));
        let client = direct_client().unwrap();
        let first = tauri::async_runtime::block_on(async {
            let job = Job::new();
            let control = job.clone();
            let task = {
                let client = client.clone();
                let link = link.clone();
                let root = directory.path().to_path_buf();
                let job = job.clone();
                tauri::async_runtime::spawn(async move {
                    let channel = Channel::<Progress>::new(|_| Ok(()));
                    download_direct_file(&client, &link, &root, &channel, &job).await
                })
            };
            for _ in 0..200 {
                if fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0) >= half as u64 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(fs::metadata(&part).unwrap().len(), half as u64);
            control.control("pause", None).unwrap();
            task.await.unwrap().unwrap()
        });
        assert_eq!(first.status, "paused");
        assert_eq!(fs::metadata(&part).unwrap().len(), half as u64);
        assert!(!folder.join("payload.bin").exists());

        let second = tauri::async_runtime::block_on(async {
            let channel = Channel::<Progress>::new(|_| Ok(()));
            download_direct_file(
                &client,
                &link,
                directory.path(),
                &channel,
                &Job::new(),
            )
            .await
            .unwrap()
        });
        assert_eq!(second.status, "done");
        assert_eq!(fs::read(folder.join("payload.bin")).unwrap(), payload);
        assert!(!part.exists());
        server.join().unwrap();
    }

    #[test]
    fn cancelled_downloads_remove_their_part_file() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            socket.write_all(&[7u8; 1024]).unwrap();
            socket.flush().unwrap();
            std::thread::sleep(Duration::from_millis(400));
        });

        let link = parse_link(format!("http://{address}/cancel.bin"), String::new()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("Direct Downloads");
        let part = part_path(&folder, &direct_part_key(&link));
        let client = direct_client().unwrap();
        let result = tauri::async_runtime::block_on(async {
            let job = Job::new();
            let control = job.clone();
            let task = {
                let client = client.clone();
                let link = link.clone();
                let root = directory.path().to_path_buf();
                let job = job.clone();
                tauri::async_runtime::spawn(async move {
                    let channel = Channel::<Progress>::new(|_| Ok(()));
                    download_direct_file(&client, &link, &root, &channel, &job).await
                })
            };
            for _ in 0..200 {
                if fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0) > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(fs::metadata(&part).unwrap().len() > 0);
            control.control("cancel", None).unwrap();
            task.await.unwrap().unwrap()
        });
        assert_eq!(result.status, "cancelled");
        assert!(!part.exists());
        assert!(!folder.join("cancel.bin").exists());
        server.join().unwrap();
    }
}
