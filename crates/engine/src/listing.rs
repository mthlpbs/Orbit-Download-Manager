//! Folder and collection listing for "Pick files" sources:
//! - HTTP "Index of" server folders (strictly confined to the base folder prefix)
//! - FTP/FTPS/FTPES folders (`MLSD` with `LIST` fallback)
//! - Shared Google Drive folders (via `embeddedfolderview`; Docs/Sheets/Slides exported as Office files)
//! - Hugging Face models, datasets, and spaces (recursive tree API with optional Bearer token)
//! - GitHub releases (`/releases`, `/releases/latest`, `/releases/tag/<tag>` via REST API)

use std::collections::{HashSet, VecDeque};

use percent_encoding::percent_decode_str;
use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, USER_AGENT};
use serde_json::Value;
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::download::Options;

/// Maximum number of files gathered from a recursive folder scan.
pub const MAX_LISTED_FILES: usize = 10_000;

/// Kind of remote collection detected for "Pick files".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    ServerFolder,
    FtpFolder,
    GoogleDriveFolder,
    HuggingFace,
    GitHubRelease,
}

/// One downloadable file returned by a listing source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedFile {
    pub url: Url,
    pub name: String,
    pub relative_path: String,
    pub size: Option<u64>,
    pub checksum: Option<String>,
    pub default_checked: bool,
}

/// Options controlling recursive folder scans.
#[derive(Clone, Debug)]
pub struct ListingOptions {
    pub max_depth: usize,
    /// Lowercase extensions without leading dots (empty = all files).
    pub allowed_extensions: Vec<String>,
    pub hf_token: Option<String>,
}

impl Default for ListingOptions {
    fn default() -> Self {
        Self {
            max_depth: 5,
            allowed_extensions: Vec::new(),
            hf_token: None,
        }
    }
}

/// Result of listing a remote source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListingResult {
    pub kind: SourceKind,
    pub title: String,
    pub files: Vec<ListedFile>,
    pub notice: Option<String>,
}

#[derive(Debug, Error)]
pub enum ListingError {
    #[error("Unsupported listing source.")]
    Unsupported,
    #[error(
        "GitHub API rate limit reached. Try again later or open the release page in your browser."
    )]
    RateLimited,
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("Failed to list FTP folder: {0}")]
    Ftp(String),
    #[error("Cancelled")]
    Cancelled,
}

/// Detect whether `url` points to a supported "Pick files" source (other than HTTP "Index of"
/// pages, which are detected from their HTML via [`is_index_of_html`]).
pub fn detect_source(url: &Url) -> Option<SourceKind> {
    if crate::ftp::is_ftp(url) {
        let path = url.path();
        if path.is_empty() || path.ends_with('/') {
            return Some(SourceKind::FtpFolder);
        }
        let last = path.rsplit('/').next().unwrap_or("");
        if !last.contains('.') {
            return Some(SourceKind::FtpFolder);
        }
        return None;
    }

    let host = url.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = url
        .path_segments()
        .map(|it| it.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();

    // Google Drive shared folder
    if host == "drive.google.com" && parse_gdrive_folder_id(url).is_some() {
        return Some(SourceKind::GoogleDriveFolder);
    }

    // Hugging Face model / dataset / space (exclude direct /resolve/ file downloads)
    if (host == "huggingface.co" || host == "www.huggingface.co") && parse_hf_target(url).is_some()
    {
        return Some(SourceKind::HuggingFace);
    }

    // GitHub releases page (exclude direct /releases/download/ binary links)
    if (host == "github.com" || host == "www.github.com")
        && segs.len() >= 3
        && segs[2].eq_ignore_ascii_case("releases")
    {
        if segs.len() >= 4 && segs[3].eq_ignore_ascii_case("download") {
            return None;
        }
        return Some(SourceKind::GitHubRelease);
    }

    None
}

/// Returns `true` when an HTML response looks like a classic HTTP directory listing ("Index of").
pub fn is_index_of_html(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    if lower.contains("<title>index of") || lower.contains("<h1>index of") {
        return true;
    }
    if lower.contains("directory listing for ") && lower.contains("<a href=") {
        return true;
    }
    // Apache/lighttpd style with Parent Directory link inside a <pre> or table.
    (lower.contains("parent directory") || lower.contains("href=\"../\""))
        && (lower.contains("<pre")
            || lower.contains("id=\"indexlist\"")
            || lower.contains("class=\"index\""))
}

/// Parse a comma/space/semicolon-separated list of file extensions into normalized lowercase strings.
pub fn parse_extensions(raw: &str) -> Vec<String> {
    raw.split([',', ';', ' ', '\t', '\r', '\n'])
        .map(|s| s.trim().trim_start_matches(['*', '.']).to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// List files from a detected remote source (or an explicit HTTP "Index of" folder URL).
pub async fn list_source(
    url: &Url,
    kind: SourceKind,
    headers: &HeaderMap,
    opts: &Options,
    listing_opts: &ListingOptions,
    cancel: CancellationToken,
) -> Result<ListingResult, ListingError> {
    let client =
        crate::download::http_client(opts, url).map_err(|e| ListingError::Http(e.to_string()))?;
    match kind {
        SourceKind::GitHubRelease => list_github_release(&client, url, headers, &cancel).await,
        SourceKind::HuggingFace => {
            list_huggingface(&client, url, headers, listing_opts, &cancel).await
        }
        SourceKind::GoogleDriveFolder => {
            list_gdrive_folder(&client, url, headers, listing_opts, &cancel).await
        }
        SourceKind::ServerFolder => {
            list_server_folder(&client, url, headers, listing_opts, &cancel).await
        }
        SourceKind::FtpFolder => list_ftp_folder(url, headers, opts, listing_opts, &cancel).await,
    }
}

fn extension_allowed(name: &str, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    allowed.iter().any(|a| a == &ext)
}

fn sanitize_rel_segment(seg: &str) -> Option<String> {
    let decoded = percent_decode_str(seg).decode_utf8_lossy();
    let cleaned = decoded.replace(['\\', '/', '\0'], "_");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn join_rel(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

// ---- GitHub Releases -----------------------------------------------------------------------

async fn list_github_release(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    cancel: &CancellationToken,
) -> Result<ListingResult, ListingError> {
    let segs: Vec<&str> = url
        .path_segments()
        .map(|it| it.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() < 3 {
        return Err(ListingError::Unsupported);
    }
    let (owner, repo) = (segs[0], segs[1]);
    let api_url = if segs.len() >= 5 && segs[3].eq_ignore_ascii_case("tag") {
        format!(
            "https://api.github.com/repos/{owner}/{repo}/releases/tags/{}",
            segs[4]
        )
    } else if segs.len() >= 4 && segs[3].eq_ignore_ascii_case("latest") {
        format!("https://api.github.com/repos/{owner}/{repo}/releases/latest")
    } else {
        format!("https://api.github.com/repos/{owner}/{repo}/releases?per_page=10")
    };

    let mut req = client
        .get(&api_url)
        .headers(headers.clone())
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "OrbitDownloadManager/1.0");
    if !headers.contains_key(USER_AGENT) {
        req = req.header(USER_AGENT, "OrbitDownloadManager/1.0");
    }
    let resp = tokio::select! {
        _ = cancel.cancelled() => return Err(ListingError::Cancelled),
        r = req.send() => r.map_err(|e| ListingError::Http(e.to_string()))?,
    };
    let status = resp.status().as_u16();
    if status == 403 || status == 429 {
        return Err(ListingError::RateLimited);
    }
    if !resp.status().is_success() {
        return Err(ListingError::Http(format!("HTTP {status}")));
    }
    let body = tokio::select! {
        _ = cancel.cancelled() => return Err(ListingError::Cancelled),
        b = resp.text() => b.map_err(|e| ListingError::Http(e.to_string()))?,
    };
    parse_github_releases_json(&body, &format!("{owner}/{repo}"))
}

pub fn parse_github_releases_json(
    json_str: &str,
    repo: &str,
) -> Result<ListingResult, ListingError> {
    let val: Value =
        serde_json::from_str(json_str).map_err(|e| ListingError::Http(e.to_string()))?;
    let releases: Vec<&Value> = if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else {
        vec![&val]
    };
    let mut files = Vec::new();
    let multi = releases.len() > 1;
    let mut title = format!("{repo} releases");
    for rel in releases {
        let tag = rel
            .get("tag_name")
            .and_then(Value::as_str)
            .unwrap_or("release");
        if !multi {
            title = format!("{repo} {tag}");
        }
        let Some(assets) = rel.get("assets").and_then(Value::as_array) else {
            continue;
        };
        for asset in assets {
            if files.len() >= MAX_LISTED_FILES {
                break;
            }
            let Some(dl_url) = asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .and_then(|s| Url::parse(s).ok())
            else {
                continue;
            };
            let name = asset
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("asset")
                .to_owned();
            let size = asset.get("size").and_then(Value::as_u64);
            let checksum = asset
                .get("digest")
                .and_then(Value::as_str)
                .map(|d| d.trim().to_owned())
                .filter(|d| !d.is_empty());
            let relative_path = if multi {
                format!("{tag}/{name}")
            } else {
                name.clone()
            };
            files.push(ListedFile {
                url: dl_url,
                name,
                relative_path,
                size,
                checksum,
                // GitHub release assets start unticked so users pick the right build/OS.
                default_checked: false,
            });
        }
    }
    let notice = if files.len() >= MAX_LISTED_FILES {
        Some(format!(
            "Showing the first {MAX_LISTED_FILES} release assets."
        ))
    } else {
        None
    };
    Ok(ListingResult {
        kind: SourceKind::GitHubRelease,
        title,
        files,
        notice,
    })
}

// ---- Hugging Face --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct HfTarget {
    api_kind: &'static str,   // "models" | "datasets" | "spaces"
    url_prefix: &'static str, // "" | "datasets/" | "spaces/"
    repo_id: String,
    rev: String,
    subpath: String,
}

fn parse_hf_target(url: &Url) -> Option<HfTarget> {
    let segs: Vec<&str> = url
        .path_segments()
        .map(|it| it.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() < 2 {
        return None;
    }
    let (api_kind, url_prefix, rest) = if segs[0] == "datasets" {
        if segs.len() < 3 {
            return None;
        }
        ("datasets", "datasets/", &segs[1..])
    } else if segs[0] == "spaces" {
        if segs.len() < 3 {
            return None;
        }
        ("spaces", "spaces/", &segs[1..])
    } else if matches!(
        segs[0],
        "models" | "docs" | "posts" | "blog" | "papers" | "settings" | "login" | "join" | "api"
    ) {
        return None;
    } else {
        ("models", "", &segs[..])
    };
    if rest.len() < 2 {
        return None;
    }
    // Exclude direct file downloads (/resolve/ or /blob/ or /raw/)
    if rest.len() >= 3 && matches!(rest[2], "resolve" | "blob" | "raw") {
        return None;
    }
    let repo_id = format!("{}/{}", rest[0], rest[1]);
    let (rev, subpath) = if rest.len() >= 4 && rest[2] == "tree" {
        let rev = rest[3].to_owned();
        let sub = if rest.len() > 4 {
            rest[4..].join("/")
        } else {
            String::new()
        };
        (rev, sub)
    } else {
        ("main".to_owned(), String::new())
    };
    Some(HfTarget {
        api_kind,
        url_prefix,
        repo_id,
        rev,
        subpath,
    })
}

async fn list_huggingface(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    listing_opts: &ListingOptions,
    cancel: &CancellationToken,
) -> Result<ListingResult, ListingError> {
    let target = parse_hf_target(url).ok_or(ListingError::Unsupported)?;
    let api_url = if target.subpath.is_empty() {
        format!(
            "https://huggingface.co/api/{}/{}/tree/{}?recursive=true",
            target.api_kind, target.repo_id, target.rev
        )
    } else {
        format!(
            "https://huggingface.co/api/{}/{}/tree/{}/{}?recursive=true",
            target.api_kind, target.repo_id, target.rev, target.subpath
        )
    };
    let mut req = client
        .get(&api_url)
        .headers(headers.clone())
        .header(USER_AGENT, "OrbitDownloadManager/1.0");
    if let Some(tok) = listing_opts
        .hf_token
        .as_deref()
        .filter(|t| !t.trim().is_empty())
    {
        req = req.header(AUTHORIZATION, format!("Bearer {}", tok.trim()));
    }
    let resp = tokio::select! {
        _ = cancel.cancelled() => return Err(ListingError::Cancelled),
        r = req.send() => r.map_err(|e| ListingError::Http(e.to_string()))?,
    };
    if !resp.status().is_success() {
        return Err(ListingError::Http(format!(
            "HTTP {}",
            resp.status().as_u16()
        )));
    }
    let body = tokio::select! {
        _ = cancel.cancelled() => return Err(ListingError::Cancelled),
        b = resp.text() => b.map_err(|e| ListingError::Http(e.to_string()))?,
    };
    parse_hf_tree_json(
        &body,
        target.url_prefix,
        &target.repo_id,
        &target.rev,
        &listing_opts.allowed_extensions,
    )
}

pub fn parse_hf_tree_json(
    json_str: &str,
    url_prefix: &str,
    repo_id: &str,
    rev: &str,
    allowed_exts: &[String],
) -> Result<ListingResult, ListingError> {
    let val: Value =
        serde_json::from_str(json_str).map_err(|e| ListingError::Http(e.to_string()))?;
    let Some(arr) = val.as_array() else {
        return Err(ListingError::Http(
            "Unexpected Hugging Face response".into(),
        ));
    };
    let mut files = Vec::new();
    let mut truncated = false;
    for entry in arr {
        if entry.get("type").and_then(Value::as_str) != Some("file") {
            continue;
        }
        let Some(path) = entry.get("path").and_then(Value::as_str) else {
            continue;
        };
        let name = path.rsplit('/').next().unwrap_or(path).to_owned();
        if !extension_allowed(&name, allowed_exts) {
            continue;
        }
        if files.len() >= MAX_LISTED_FILES {
            truncated = true;
            break;
        }
        let encoded_path = path
            .split('/')
            .map(|s| {
                percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC)
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("/");
        let Ok(dl_url) = Url::parse(&format!(
            "https://huggingface.co/{url_prefix}{repo_id}/resolve/{rev}/{encoded_path}"
        )) else {
            continue;
        };
        let lfs = entry.get("lfs");
        let size = lfs
            .and_then(|l| l.get("size"))
            .and_then(Value::as_u64)
            .or_else(|| entry.get("size").and_then(Value::as_u64));
        let checksum = lfs
            .and_then(|l| l.get("oid"))
            .and_then(Value::as_str)
            .map(|oid| format!("sha256:{oid}"));
        files.push(ListedFile {
            url: dl_url,
            name,
            relative_path: path.to_owned(),
            size,
            checksum,
            // Hugging Face repos can hold huge shards; start unticked.
            default_checked: false,
        });
    }
    let notice = truncated.then(|| {
        format!("Reached the {MAX_LISTED_FILES}-file limit. Filter by subfolder or file type to narrow results.")
    });
    Ok(ListingResult {
        kind: SourceKind::HuggingFace,
        title: repo_id.to_owned(),
        files,
        notice,
    })
}

// ---- Google Drive Shared Folders -----------------------------------------------------------

fn parse_gdrive_folder_id(url: &Url) -> Option<String> {
    let segs: Vec<&str> = url
        .path_segments()
        .map(|it| it.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    if let Some(pos) = segs.iter().position(|s| *s == "folders")
        && let Some(id) = segs.get(pos + 1)
        && !id.is_empty()
    {
        return Some((*id).to_owned());
    }
    None
}

async fn list_gdrive_folder(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    listing_opts: &ListingOptions,
    cancel: &CancellationToken,
) -> Result<ListingResult, ListingError> {
    let root_id = parse_gdrive_folder_id(url).ok_or(ListingError::Unsupported)?;
    let mut queue = VecDeque::new();
    queue.push_back((root_id.clone(), String::new(), 0usize));
    let mut visited = HashSet::new();
    visited.insert(root_id);
    let mut files = Vec::new();
    let mut hit_50_limit = false;
    let mut capped = false;
    let mut title = "Google Drive folder".to_owned();

    while let Some((folder_id, rel_prefix, depth)) = queue.pop_front() {
        if cancel.is_cancelled() {
            return Err(ListingError::Cancelled);
        }
        let embed_url = format!("https://drive.google.com/embeddedfolderview?id={folder_id}#list");
        let resp = tokio::select! {
            _ = cancel.cancelled() => return Err(ListingError::Cancelled),
            r = client.get(&embed_url).headers(headers.clone()).send() => {
                r.map_err(|e| ListingError::Http(e.to_string()))?
            }
        };
        if !resp.status().is_success() {
            if files.is_empty() {
                return Err(ListingError::Http(format!(
                    "HTTP {}",
                    resp.status().as_u16()
                )));
            }
            continue;
        }
        let html = tokio::select! {
            _ = cancel.cancelled() => return Err(ListingError::Cancelled),
            b = resp.text() => b.map_err(|e| ListingError::Http(e.to_string()))?,
        };
        if depth == 0
            && let Some(t) = extract_tag_text(&html, "title")
            && !t.trim().is_empty()
        {
            title = html_unescape(t.trim());
        }
        let entries = parse_gdrive_embed_html(&html);
        if entries.len() >= 50 {
            hit_50_limit = true;
        }
        for entry in entries {
            let safe = sanitize_rel_segment(&entry.name).unwrap_or_else(|| entry.id.clone());
            if entry.is_folder {
                if depth < listing_opts.max_depth && visited.insert(entry.id.clone()) {
                    queue.push_back((entry.id, join_rel(&rel_prefix, &safe), depth + 1));
                }
                continue;
            }
            let (dl_url, final_name) = match entry.doc_kind {
                GDriveDocKind::Doc => (
                    format!(
                        "https://docs.google.com/document/d/{}/export?format=docx",
                        entry.id
                    ),
                    ensure_ext(&safe, "docx"),
                ),
                GDriveDocKind::Sheet => (
                    format!(
                        "https://docs.google.com/spreadsheets/d/{}/export?format=xlsx",
                        entry.id
                    ),
                    ensure_ext(&safe, "xlsx"),
                ),
                GDriveDocKind::Slide => (
                    format!(
                        "https://docs.google.com/presentation/d/{}/export?format=pptx",
                        entry.id
                    ),
                    ensure_ext(&safe, "pptx"),
                ),
                GDriveDocKind::File => (
                    format!(
                        "https://drive.google.com/uc?export=download&id={}",
                        entry.id
                    ),
                    safe,
                ),
            };
            if !extension_allowed(&final_name, &listing_opts.allowed_extensions) {
                continue;
            }
            if files.len() >= MAX_LISTED_FILES {
                capped = true;
                break;
            }
            let Ok(parsed) = Url::parse(&dl_url) else {
                continue;
            };
            files.push(ListedFile {
                url: parsed,
                name: final_name.clone(),
                relative_path: join_rel(&rel_prefix, &final_name),
                size: None,
                checksum: None,
                default_checked: true,
            });
        }
        if capped {
            break;
        }
    }

    let notice = if capped {
        Some(format!("Reached the {MAX_LISTED_FILES}-file limit."))
    } else if hit_50_limit {
        Some("Google Drive's embedded view shows up to 50 items per folder.".to_owned())
    } else {
        None
    };

    Ok(ListingResult {
        kind: SourceKind::GoogleDriveFolder,
        title,
        files,
        notice,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GDriveDocKind {
    File,
    Doc,
    Sheet,
    Slide,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GDriveEntry {
    id: String,
    name: String,
    is_folder: bool,
    doc_kind: GDriveDocKind,
}

fn parse_gdrive_embed_html(html: &str) -> Vec<GDriveEntry> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("id=\"entry-") {
        rest = &rest[pos + 10..];
        let Some(end_id) = rest.find('"') else {
            break;
        };
        let id = rest[..end_id].trim().to_owned();
        if id.is_empty() {
            continue;
        }
        let chunk_end = rest.find("id=\"entry-").unwrap_or(rest.len());
        let chunk = &rest[..chunk_end];
        let lower = chunk.to_ascii_lowercase();
        let is_folder = lower.contains("drive/folders/")
            || lower.contains("folder-icon")
            || lower.contains("vnd.google-apps.folder");
        let doc_kind = if lower.contains("docs.google.com/document")
            || lower.contains("wordprocessing")
        {
            GDriveDocKind::Doc
        } else if lower.contains("docs.google.com/spreadsheets") || lower.contains("spreadsheet") {
            GDriveDocKind::Sheet
        } else if lower.contains("docs.google.com/presentation") || lower.contains("presentation") {
            GDriveDocKind::Slide
        } else {
            GDriveDocKind::File
        };
        let name = extract_class_text(chunk, "flip-entry-title")
            .or_else(|| extract_tag_text(chunk, "div"))
            .map(|s| html_unescape(s.trim()))
            .unwrap_or_else(|| id.clone());
        out.push(GDriveEntry {
            id,
            name,
            is_folder,
            doc_kind,
        });
    }
    out
}

fn ensure_ext(name: &str, ext: &str) -> String {
    let suffix = format!(".{ext}");
    if name.to_ascii_lowercase().ends_with(&suffix) {
        name.to_owned()
    } else {
        format!("{name}{suffix}")
    }
}

// ---- HTTP "Index of" Server Folders --------------------------------------------------------

async fn list_server_folder(
    client: &Client,
    root_url: &Url,
    headers: &HeaderMap,
    listing_opts: &ListingOptions,
    cancel: &CancellationToken,
) -> Result<ListingResult, ListingError> {
    let mut base = root_url.clone();
    base.set_query(None);
    base.set_fragment(None);
    if !base.path().ends_with('/') {
        let p = format!("{}/", base.path());
        base.set_path(&p);
    }
    let base_prefix = base.as_str().to_owned();

    let mut queue = VecDeque::new();
    queue.push_back((base.clone(), String::new(), 0usize));
    let mut visited = HashSet::new();
    visited.insert(base_prefix.clone());
    let mut files = Vec::new();
    let mut capped = false;
    let title = base
        .path_segments()
        .and_then(|mut s| s.rfind(|p| !p.is_empty()))
        .map(|s| percent_decode_str(s).decode_utf8_lossy().into_owned())
        .unwrap_or_else(|| base.host_str().unwrap_or("Server folder").to_owned());

    while let Some((dir_url, rel_prefix, depth)) = queue.pop_front() {
        if cancel.is_cancelled() {
            return Err(ListingError::Cancelled);
        }
        let resp = tokio::select! {
            _ = cancel.cancelled() => return Err(ListingError::Cancelled),
            r = client.get(dir_url.clone()).headers(headers.clone()).send() => {
                r.map_err(|e| ListingError::Http(e.to_string()))?
            }
        };
        if !resp.status().is_success() {
            if files.is_empty() && depth == 0 {
                return Err(ListingError::Http(format!(
                    "HTTP {}",
                    resp.status().as_u16()
                )));
            }
            continue;
        }
        let html = tokio::select! {
            _ = cancel.cancelled() => return Err(ListingError::Cancelled),
            b = resp.text() => b.map_err(|e| ListingError::Http(e.to_string()))?,
        };
        for href in extract_hrefs(&html) {
            let trimmed = href.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('?')
                || trimmed.starts_with('#')
                || trimmed == "../"
                || trimmed == "./"
                || trimmed.starts_with("javascript:")
                || trimmed.starts_with("mailto:")
            {
                continue;
            }
            let Ok(mut next) = dir_url.join(trimmed) else {
                continue;
            };
            if next.query().is_some() {
                continue;
            }
            next.set_fragment(None);
            let next_str = next.as_str().to_owned();
            // Strictly confine crawling under the starting folder prefix.
            if !next_str.starts_with(&base_prefix) || next_str == dir_url.as_str() {
                continue;
            }
            let rel_tail = &next_str[base_prefix.len()..];
            if rel_tail.is_empty() {
                continue;
            }
            if next.path().ends_with('/') {
                if depth < listing_opts.max_depth && visited.insert(next_str) {
                    let sub_name = next
                        .path_segments()
                        .and_then(|mut s| s.rfind(|p| !p.is_empty()))
                        .and_then(sanitize_rel_segment)
                        .unwrap_or_default();
                    queue.push_back((next, join_rel(&rel_prefix, &sub_name), depth + 1));
                }
            } else {
                let raw_name = next
                    .path_segments()
                    .and_then(|mut s| s.next_back())
                    .unwrap_or("file");
                let Some(name) = sanitize_rel_segment(raw_name) else {
                    continue;
                };
                if !extension_allowed(&name, &listing_opts.allowed_extensions) {
                    continue;
                }
                if files.len() >= MAX_LISTED_FILES {
                    capped = true;
                    break;
                }
                files.push(ListedFile {
                    url: next,
                    name: name.clone(),
                    relative_path: join_rel(&rel_prefix, &name),
                    size: None,
                    checksum: None,
                    default_checked: true,
                });
            }
        }
        if capped {
            break;
        }
    }

    let notice = capped.then(|| {
        format!(
            "Reached the {MAX_LISTED_FILES}-file limit. Reduce scan depth or filter file types."
        )
    });
    Ok(ListingResult {
        kind: SourceKind::ServerFolder,
        title,
        files,
        notice,
    })
}

// ---- FTP Folders ---------------------------------------------------------------------------

async fn list_ftp_folder(
    root_url: &Url,
    headers: &HeaderMap,
    opts: &Options,
    listing_opts: &ListingOptions,
    cancel: &CancellationToken,
) -> Result<ListingResult, ListingError> {
    let mut base = root_url.clone();
    if !base.path().ends_with('/') {
        let p = format!("{}/", base.path());
        base.set_path(&p);
    }
    let mut queue = VecDeque::new();
    queue.push_back((base.clone(), String::new(), 0usize));
    let mut visited = HashSet::new();
    visited.insert(base.as_str().to_owned());
    let mut files = Vec::new();
    let mut capped = false;
    let title = base
        .path_segments()
        .and_then(|mut s| s.rfind(|p| !p.is_empty()))
        .map(|s| percent_decode_str(s).decode_utf8_lossy().into_owned())
        .unwrap_or_else(|| base.host_str().unwrap_or("FTP folder").to_owned());

    while let Some((dir_url, rel_prefix, depth)) = queue.pop_front() {
        if cancel.is_cancelled() {
            return Err(ListingError::Cancelled);
        }
        let entries = tokio::select! {
            _ = cancel.cancelled() => return Err(ListingError::Cancelled),
            r = crate::ftp::list_dir(&dir_url, headers, opts) => {
                r.map_err(|e| ListingError::Ftp(e.to_string()))?
            }
        };
        for entry in entries {
            let Some(safe) = sanitize_rel_segment(&entry.name) else {
                continue;
            };
            let encoded = percent_encoding::utf8_percent_encode(
                &entry.name,
                percent_encoding::NON_ALPHANUMERIC,
            )
            .to_string();
            let suffix = if entry.is_dir {
                format!("{encoded}/")
            } else {
                encoded
            };
            let Ok(next) = dir_url.join(&suffix) else {
                continue;
            };
            if entry.is_dir {
                if depth < listing_opts.max_depth && visited.insert(next.as_str().to_owned()) {
                    queue.push_back((next, join_rel(&rel_prefix, &safe), depth + 1));
                }
            } else {
                if !extension_allowed(&safe, &listing_opts.allowed_extensions) {
                    continue;
                }
                if files.len() >= MAX_LISTED_FILES {
                    capped = true;
                    break;
                }
                files.push(ListedFile {
                    url: next,
                    name: safe.clone(),
                    relative_path: join_rel(&rel_prefix, &safe),
                    size: entry.size,
                    checksum: None,
                    default_checked: true,
                });
            }
        }
        if capped {
            break;
        }
    }

    let notice = capped.then(|| {
        format!(
            "Reached the {MAX_LISTED_FILES}-file limit. Reduce scan depth or filter file types."
        )
    });
    Ok(ListingResult {
        kind: SourceKind::FtpFolder,
        title,
        files,
        notice,
    })
}

// ---- Minimal HTML helpers (zero extra deps) ------------------------------------------------

fn extract_hrefs(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while let Some(pos) = lower[i..].find("href=") {
        let start = i + pos + 5;
        if start >= bytes.len() {
            break;
        }
        let quote = bytes[start];
        if quote == b'"' || quote == b'\'' {
            let val_start = start + 1;
            if let Some(end) = html[val_start..].find(quote as char) {
                out.push(html_unescape(&html[val_start..val_start + end]));
                i = val_start + end + 1;
                continue;
            }
        } else {
            let end = html[start..]
                .find(|c: char| c.is_whitespace() || c == '>')
                .unwrap_or(html.len() - start);
            out.push(html_unescape(&html[start..start + end]));
            i = start + end;
            continue;
        }
        i = start;
    }
    out
}

fn extract_tag_text<'a>(html: &'a str, tag: &str) -> Option<&'a str> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let pos = lower.find(&open)?;
    let after_gt = html[pos..].find('>')? + pos + 1;
    let close = format!("</{tag}>");
    let end = lower[after_gt..].find(&close)? + after_gt;
    Some(&html[after_gt..end])
}

fn extract_class_text<'a>(html: &'a str, class_name: &str) -> Option<&'a str> {
    let pos = html.find(class_name)?;
    let after_gt = html[pos..].find('>')? + pos + 1;
    let end = html[after_gt..].find('<')? + after_gt;
    Some(&html[after_gt..end])
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_supported_sources() {
        assert_eq!(
            detect_source(&Url::parse("https://drive.google.com/drive/folders/1AbCdEf").unwrap()),
            Some(SourceKind::GoogleDriveFolder)
        );
        assert_eq!(
            detect_source(
                &Url::parse("https://huggingface.co/meta-llama/Llama-3/tree/main").unwrap()
            ),
            Some(SourceKind::HuggingFace)
        );
        assert_eq!(
            detect_source(&Url::parse("https://huggingface.co/datasets/org/ds").unwrap()),
            Some(SourceKind::HuggingFace)
        );
        assert_eq!(
            detect_source(
                &Url::parse("https://huggingface.co/org/repo/resolve/main/model.bin").unwrap()
            ),
            None
        );
        assert_eq!(
            detect_source(&Url::parse("https://github.com/owner/repo/releases/latest").unwrap()),
            Some(SourceKind::GitHubRelease)
        );
        assert_eq!(
            detect_source(
                &Url::parse("https://github.com/owner/repo/releases/download/v1.0/app.exe")
                    .unwrap()
            ),
            None
        );
        assert_eq!(
            detect_source(&Url::parse("ftp://ftp.example.com/pub/files/").unwrap()),
            Some(SourceKind::FtpFolder)
        );
        assert_eq!(
            detect_source(&Url::parse("ftp://ftp.example.com/pub/files/archive.tar.gz").unwrap()),
            None
        );
    }

    #[test]
    fn detects_index_of_html() {
        assert!(is_index_of_html(
            "<html><head><title>Index of /pub/</title></head><body></body></html>"
        ));
        assert!(is_index_of_html(
            "<h1>Index of /files</h1><a href=\"a.zip\">a.zip</a>"
        ));
        assert!(!is_index_of_html(
            "<html><head><title>Welcome</title></head><body>Hello</body></html>"
        ));
    }

    #[test]
    fn parses_github_release_assets_unticked_with_digest() {
        let json = r#"{
            "tag_name": "v1.2.3",
            "assets": [
                {
                    "name": "app-setup.exe",
                    "size": 12345,
                    "digest": "sha256:abcdef0123",
                    "browser_download_url": "https://github.com/o/r/releases/download/v1.2.3/app-setup.exe"
                }
            ]
        }"#;
        let res = parse_github_releases_json(json, "o/r").unwrap();
        assert_eq!(res.files.len(), 1);
        assert!(!res.files[0].default_checked);
        assert_eq!(res.files[0].size, Some(12345));
        assert_eq!(res.files[0].checksum.as_deref(), Some("sha256:abcdef0123"));
    }

    #[test]
    fn parses_hf_tree_json_with_lfs_sha256() {
        let json = r#"[
            {"type": "directory", "path": "subdir"},
            {"type": "file", "path": "subdir/model.safetensors", "size": 100, "lfs": {"oid": "deadbeef", "size": 999999}}
        ]"#;
        let res = parse_hf_tree_json(json, "", "org/model", "main", &[]).unwrap();
        assert_eq!(res.files.len(), 1);
        assert!(!res.files[0].default_checked);
        assert_eq!(res.files[0].relative_path, "subdir/model.safetensors");
        assert_eq!(res.files[0].size, Some(999999));
        assert_eq!(res.files[0].checksum.as_deref(), Some("sha256:deadbeef"));
    }

    #[test]
    fn parses_gdrive_embed_html_entries() {
        let html = r#"
            <div class="flip-entry" id="entry-abc123">
                <a href="https://docs.google.com/document/d/abc123/edit">
                    <div class="flip-entry-title">Notes</div>
                </a>
            </div>
            <div class="flip-entry" id="entry-sub456">
                <a href="https://drive.google.com/drive/folders/sub456">
                    <div class="flip-entry-title">Subfolder</div>
                </a>
            </div>
        "#;
        let entries = parse_gdrive_embed_html(html);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].doc_kind, GDriveDocKind::Doc);
        assert!(!entries[0].is_folder);
        assert!(entries[1].is_folder);
    }

    #[test]
    fn parses_extensions_filter() {
        assert_eq!(
            parse_extensions(".mp4, *.PDF; zip"),
            vec!["mp4", "pdf", "zip"]
        );
        assert!(extension_allowed(
            "movie.MP4",
            &parse_extensions("mp4, mkv")
        ));
        assert!(!extension_allowed(
            "notes.txt",
            &parse_extensions("mp4, mkv")
        ));
    }
}
