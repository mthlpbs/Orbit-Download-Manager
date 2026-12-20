//! Remote ZIP inspection and partial entry extraction via HTTP Range requests.
//!
//! Fetches only the End of Central Directory (and ZIP64 locator/record when present) plus the
//! Central Directory so users can pick individual files inside a remote `.zip` before downloading.
//! Selected entries are fetched individually via Range requests, decompressed (Stored or Deflate),
//! verified against their CRC-32 checksum, and written safely without path traversal.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::write::DeflateDecoder;
use futures::StreamExt;
use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, HeaderMap, RANGE};
use reqwest::{Client, StatusCode};
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::download::Options;

const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_EOCD_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;

const MAX_EOCD_TAIL: u64 = 65_535 + 22 + 20;
const MAX_CD_BYTES: u64 = 64 * 1024 * 1024;

/// A single entry parsed from a remote ZIP's Central Directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteZipEntry {
    pub name: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub crc32: u32,
    pub method: u16,
    pub local_header_offset: u64,
    pub modified: Option<SystemTime>,
    pub encrypted: bool,
    pub is_dir: bool,
}

/// Result of inspecting a remote ZIP archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteZipListing {
    pub final_url: Url,
    pub archive_size: u64,
    pub entries: Vec<RemoteZipEntry>,
    pub has_encrypted: bool,
}

#[derive(Debug, Error)]
pub enum RemoteZipError {
    #[error("The server does not support range requests for this file.")]
    NoRangeSupport,
    #[error("This file does not appear to be a valid ZIP archive.")]
    NotAZip,
    #[error("The ZIP central directory is too large to inspect remotely.")]
    DirectoryTooLarge,
    #[error("Unsupported ZIP compression method ({0}).")]
    UnsupportedMethod(u16),
    #[error("Encrypted ZIP entries cannot be downloaded individually.")]
    Encrypted,
    #[error("CRC-32 mismatch for {name}: expected {expected:#010x}, got {actual:#010x}")]
    CrcMismatch {
        name: String,
        expected: u32,
        actual: u32,
    },
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("Cancelled")]
    Cancelled,
}

/// Upgrade `http://github.com/` to `https://github.com/` to match HSTS.
pub(crate) fn upgrade_hsts_url(url: &Url) -> Url {
    if url.scheme() == "http"
        && url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("github.com"))
    {
        let mut u = url.clone();
        let _ = u.set_scheme("https");
        return u;
    }
    url.clone()
}

/// Sanitize a ZIP entry path into a safe relative path (forward slashes, no `..`, no absolute
/// prefix, no drive letter, no null bytes). Returns `None` if nothing safe remains.
pub fn sanitize_zip_path(raw: &str) -> Option<String> {
    let cleaned = raw.replace(['\\', '\0'], "/");
    let mut parts = Vec::new();
    for seg in cleaned.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." || s == ".." {
            continue;
        }
        // Strip Windows drive prefixes like "C:"
        if s.len() == 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':' {
            continue;
        }
        parts.push(s.to_owned());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Inspect a remote ZIP archive using HTTP Range requests.
pub async fn inspect(
    url: &Url,
    headers: &HeaderMap,
    opts: &Options,
    cancel: CancellationToken,
) -> Result<RemoteZipListing, RemoteZipError> {
    let start_url = upgrade_hsts_url(url);
    let client = crate::download::http_client(opts, &start_url)
        .map_err(|e| RemoteZipError::Http(e.to_string()))?;
    let (final_url, archive_size) = probe_range_size(&client, &start_url, headers, &cancel).await?;
    if archive_size < 22 {
        return Err(RemoteZipError::NotAZip);
    }

    let tail_len = archive_size.min(MAX_EOCD_TAIL);
    let tail_start = archive_size - tail_len;
    let tail = fetch_range(&client, &final_url, headers, tail_start, tail_len, &cancel).await?;

    let eocd_rel = find_eocd(&tail).ok_or(RemoteZipError::NotAZip)?;
    let eocd = &tail[eocd_rel..];
    if eocd.len() < 22 {
        return Err(RemoteZipError::NotAZip);
    }

    let mut cd_entries = u16_le(eocd, 10) as u64;
    let mut cd_size = u32_le(eocd, 12) as u64;
    let mut cd_offset = u32_le(eocd, 16) as u64;

    let needs_zip64 = cd_entries == 0xffff || cd_size == 0xffff_ffff || cd_offset == 0xffff_ffff;
    if eocd_rel >= 20 {
        let loc = &tail[eocd_rel - 20..eocd_rel];
        if u32_le(loc, 0) == ZIP64_EOCD_LOCATOR_SIG {
            let z64_offset = u64_le(loc, 8);
            if z64_offset + 56 <= archive_size {
                let z64 =
                    fetch_range(&client, &final_url, headers, z64_offset, 56, &cancel).await?;
                if z64.len() >= 56 && u32_le(&z64, 0) == ZIP64_EOCD_SIG {
                    cd_entries = u64_le(&z64, 32);
                    cd_size = u64_le(&z64, 40);
                    cd_offset = u64_le(&z64, 48);
                }
            }
        } else if needs_zip64 {
            return Err(RemoteZipError::NotAZip);
        }
    } else if needs_zip64 {
        return Err(RemoteZipError::NotAZip);
    }

    if cd_size > MAX_CD_BYTES {
        return Err(RemoteZipError::DirectoryTooLarge);
    }
    if cd_offset.saturating_add(cd_size) > archive_size {
        return Err(RemoteZipError::NotAZip);
    }

    let cd = fetch_range(&client, &final_url, headers, cd_offset, cd_size, &cancel).await?;
    let entries = parse_central_directory(&cd, cd_entries as usize)?;
    let has_encrypted = entries.iter().any(|e| e.encrypted);

    Ok(RemoteZipListing {
        final_url,
        archive_size,
        entries,
        has_encrypted,
    })
}

/// Download and decompress selected entries from a remote ZIP archive into `dest_dir`,
/// preserving sanitized relative subdirectories and verifying CRC-32 checksums.
pub async fn download_entries<F>(
    url: &Url,
    headers: &HeaderMap,
    opts: &Options,
    dest_dir: &Path,
    entries: &[RemoteZipEntry],
    progress: F,
    cancel: CancellationToken,
) -> Result<Vec<PathBuf>, RemoteZipError>
where
    F: Fn(u64, u64, &str) + Send + Sync,
{
    let url = upgrade_hsts_url(url);
    let client = crate::download::http_client(opts, &url)
        .map_err(|e| RemoteZipError::Http(e.to_string()))?;
    let total_uncompressed: u64 = entries
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| e.uncompressed_size)
        .sum();
    let mut done_bytes = 0u64;
    let mut out_paths = Vec::new();

    for entry in entries {
        if cancel.is_cancelled() {
            return Err(RemoteZipError::Cancelled);
        }
        let Some(safe_rel) = sanitize_zip_path(&entry.name) else {
            continue;
        };
        let target = join_safe(dest_dir, &safe_rel);
        if entry.is_dir {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if entry.encrypted {
            return Err(RemoteZipError::Encrypted);
        }
        if !matches!(entry.method, 0 | 8) {
            return Err(RemoteZipError::UnsupportedMethod(entry.method));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Read Local File Header (30 bytes) to find the exact data offset.
        let lfh = fetch_range(
            &client,
            &url,
            headers,
            entry.local_header_offset,
            30,
            &cancel,
        )
        .await?;
        if lfh.len() < 30 || u32_le(&lfh, 0) != LOCAL_HEADER_SIG {
            return Err(RemoteZipError::NotAZip);
        }
        let fname_len = u16_le(&lfh, 26) as u64;
        let extra_len = u16_le(&lfh, 28) as u64;
        let data_offset = entry
            .local_header_offset
            .saturating_add(30)
            .saturating_add(fname_len)
            .saturating_add(extra_len);

        let stage = target.with_extension(format!(
            "{}odm-zip.part",
            target
                .extension()
                .map(|e| format!("{}.", e.to_string_lossy()))
                .unwrap_or_default()
        ));

        let result = stream_and_extract(
            &client,
            &url,
            headers,
            data_offset,
            entry,
            &stage,
            done_bytes,
            total_uncompressed,
            &progress,
            &cancel,
        )
        .await;

        match result {
            Ok(written) => {
                done_bytes = done_bytes.saturating_add(written);
                if target.exists() {
                    let _ = std::fs::remove_file(&target);
                }
                std::fs::rename(&stage, &target)?;
                if let Some(t) = entry.modified
                    && let Ok(f) = std::fs::File::options().write(true).open(&target)
                {
                    let _ = f.set_times(std::fs::FileTimes::new().set_modified(t));
                }
                out_paths.push(target);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&stage);
                return Err(e);
            }
        }
    }
    progress(total_uncompressed, total_uncompressed, "");
    Ok(out_paths)
}

#[allow(clippy::too_many_arguments)]
async fn stream_and_extract<F>(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    data_offset: u64,
    entry: &RemoteZipEntry,
    stage: &Path,
    done_before: u64,
    total_uncompressed: u64,
    progress: &F,
    cancel: &CancellationToken,
) -> Result<u64, RemoteZipError>
where
    F: Fn(u64, u64, &str) + Send + Sync,
{
    struct HashingWriter<W> {
        inner: W,
        hasher: crc32fast::Hasher,
        written: u64,
    }
    impl<W: Write> Write for HashingWriter<W> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = self.inner.write(buf)?;
            self.hasher.update(&buf[..n]);
            self.written = self.written.saturating_add(n as u64);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }

    let out_file = std::fs::File::create(stage)?;
    let writer = HashingWriter {
        inner: io::BufWriter::new(out_file),
        hasher: crc32fast::Hasher::new(),
        written: 0,
    };

    if entry.compressed_size == 0 && entry.uncompressed_size == 0 {
        let mut w = writer;
        w.flush()?;
        let actual = w.hasher.finalize();
        if actual != entry.crc32 {
            return Err(RemoteZipError::CrcMismatch {
                name: entry.name.clone(),
                expected: entry.crc32,
                actual,
            });
        }
        progress(done_before, total_uncompressed, &entry.name);
        return Ok(0);
    }

    let end = data_offset
        .saturating_add(entry.compressed_size)
        .saturating_sub(1);
    let resp = tokio::select! {
        _ = cancel.cancelled() => return Err(RemoteZipError::Cancelled),
        r = client.get(url.clone()).headers(headers.clone()).header(RANGE, format!("bytes={data_offset}-{end}")).send() => {
            r.map_err(|e| RemoteZipError::Http(e.to_string()))?
        }
    };
    if resp.status() != StatusCode::PARTIAL_CONTENT {
        return Err(RemoteZipError::NoRangeSupport);
    }

    let mut stream = resp.bytes_stream();
    let (written, actual_crc) = if entry.method == 0 {
        let mut w = writer;
        while let Some(chunk) = tokio::select! {
            _ = cancel.cancelled() => return Err(RemoteZipError::Cancelled),
            c = stream.next() => c,
        } {
            let bytes = chunk.map_err(|e| RemoteZipError::Http(e.to_string()))?;
            w.write_all(&bytes)?;
            progress(
                done_before.saturating_add(w.written),
                total_uncompressed,
                &entry.name,
            );
        }
        w.flush()?;
        (w.written, w.hasher.finalize())
    } else {
        let mut dec = DeflateDecoder::new(writer);
        while let Some(chunk) = tokio::select! {
            _ = cancel.cancelled() => return Err(RemoteZipError::Cancelled),
            c = stream.next() => c,
        } {
            let bytes = chunk.map_err(|e| RemoteZipError::Http(e.to_string()))?;
            dec.write_all(&bytes)?;
            let w = dec.get_ref();
            progress(
                done_before.saturating_add(w.written),
                total_uncompressed,
                &entry.name,
            );
        }
        let mut w = dec.finish()?;
        w.flush()?;
        (w.written, w.hasher.finalize())
    };

    if actual_crc != entry.crc32 {
        return Err(RemoteZipError::CrcMismatch {
            name: entry.name.clone(),
            expected: entry.crc32,
            actual: actual_crc,
        });
    }
    Ok(written)
}

async fn probe_range_size(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    cancel: &CancellationToken,
) -> Result<(Url, u64), RemoteZipError> {
    // Try HEAD first (fast, avoids downloading a body).
    let head = tokio::select! {
        _ = cancel.cancelled() => return Err(RemoteZipError::Cancelled),
        r = client.head(url.clone()).headers(headers.clone()).send() => r,
    };
    if let Ok(resp) = head
        && resp.status().is_success()
    {
        let final_url = resp.url().clone();
        let accepts = resp
            .headers()
            .get(ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
        let len = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if accepts
            && let Some(size) = len
            && size > 0
        {
            return Ok((final_url, size));
        }
    }

    // Fallback: GET Range: bytes=0-0 (confirms range support and gives total size from Content-Range).
    let resp = tokio::select! {
        _ = cancel.cancelled() => return Err(RemoteZipError::Cancelled),
        r = client.get(url.clone()).headers(headers.clone()).header(RANGE, "bytes=0-0").send() => {
            r.map_err(|e| RemoteZipError::Http(e.to_string()))?
        }
    };
    if resp.status() != StatusCode::PARTIAL_CONTENT {
        return Err(RemoteZipError::NoRangeSupport);
    }
    let final_url = resp.url().clone();
    let total = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range_total)
        .ok_or(RemoteZipError::NoRangeSupport)?;
    Ok((final_url, total))
}

async fn fetch_range(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    start: u64,
    len: u64,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, RemoteZipError> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let end = start.saturating_add(len).saturating_sub(1);
    let resp = tokio::select! {
        _ = cancel.cancelled() => return Err(RemoteZipError::Cancelled),
        r = client.get(url.clone()).headers(headers.clone()).header(RANGE, format!("bytes={start}-{end}")).send() => {
            r.map_err(|e| RemoteZipError::Http(e.to_string()))?
        }
    };
    if resp.status() != StatusCode::PARTIAL_CONTENT {
        return Err(RemoteZipError::NoRangeSupport);
    }
    let bytes = tokio::select! {
        _ = cancel.cancelled() => return Err(RemoteZipError::Cancelled),
        b = resp.bytes() => b.map_err(|e| RemoteZipError::Http(e.to_string()))?,
    };
    Ok(bytes.to_vec())
}

fn parse_content_range_total(header: &str) -> Option<u64> {
    let (_, total) = header.trim().rsplit_once('/')?;
    if total == "*" {
        return None;
    }
    total.trim().parse::<u64>().ok()
}

fn find_eocd(tail: &[u8]) -> Option<usize> {
    if tail.len() < 22 {
        return None;
    }
    let max_start = tail.len() - 22;
    for i in (0..=max_start).rev() {
        if u32_le(tail, i) == EOCD_SIG {
            let comment_len = u16_le(tail, i + 20) as usize;
            if i + 22 + comment_len == tail.len() {
                return Some(i);
            }
        }
    }
    None
}

fn parse_central_directory(
    cd: &[u8],
    expected: usize,
) -> Result<Vec<RemoteZipEntry>, RemoteZipError> {
    let mut entries = Vec::with_capacity(expected.min(4096));
    let mut off = 0usize;
    while off + 46 <= cd.len() {
        if u32_le(cd, off) != CENTRAL_DIR_SIG {
            break;
        }
        let flags = u16_le(cd, off + 8);
        let method = u16_le(cd, off + 10);
        let mod_time = u16_le(cd, off + 12);
        let mod_date = u16_le(cd, off + 14);
        let crc32 = u32_le(cd, off + 16);
        let mut compressed_size = u32_le(cd, off + 20) as u64;
        let mut uncompressed_size = u32_le(cd, off + 24) as u64;
        let fname_len = u16_le(cd, off + 28) as usize;
        let extra_len = u16_le(cd, off + 30) as usize;
        let comment_len = u16_le(cd, off + 32) as usize;
        let mut local_header_offset = u32_le(cd, off + 42) as u64;

        let next = off + 46 + fname_len + extra_len + comment_len;
        if next > cd.len() {
            return Err(RemoteZipError::NotAZip);
        }
        let fname_bytes = &cd[off + 46..off + 46 + fname_len];
        let extra = &cd[off + 46 + fname_len..off + 46 + fname_len + extra_len];

        let mut name = if flags & (1 << 11) != 0 {
            String::from_utf8_lossy(fname_bytes).into_owned()
        } else {
            // Try UTF-8 first, fallback to lossy
            String::from_utf8_lossy(fname_bytes).into_owned()
        };

        // Parse extra fields: ZIP64 (0x0001) and Info-ZIP Unicode Path (0x7075).
        let mut ex = 0usize;
        while ex + 4 <= extra.len() {
            let tag = u16_le(extra, ex);
            let len = u16_le(extra, ex + 2) as usize;
            if ex + 4 + len > extra.len() {
                break;
            }
            let data = &extra[ex + 4..ex + 4 + len];
            if tag == 0x0001 {
                let mut p = 0usize;
                if uncompressed_size == 0xffff_ffff && p + 8 <= data.len() {
                    uncompressed_size = u64_le(data, p);
                    p += 8;
                }
                if compressed_size == 0xffff_ffff && p + 8 <= data.len() {
                    compressed_size = u64_le(data, p);
                    p += 8;
                }
                if local_header_offset == 0xffff_ffff && p + 8 <= data.len() {
                    local_header_offset = u64_le(data, p);
                }
            } else if tag == 0x7075 && data.len() >= 5 && data[0] == 1 {
                let expected_crc = u32_le(data, 1);
                if crc32fast::hash(fname_bytes) == expected_crc {
                    name = String::from_utf8_lossy(&data[5..]).into_owned();
                }
            }
            ex += 4 + len;
        }

        let is_dir = name.ends_with('/') || name.ends_with('\\');
        if let Some(safe) = sanitize_zip_path(&name) {
            entries.push(RemoteZipEntry {
                name: if is_dir { format!("{safe}/") } else { safe },
                compressed_size,
                uncompressed_size,
                crc32,
                method,
                local_header_offset,
                modified: dos_to_system_time(mod_date, mod_time),
                encrypted: (flags & 1) != 0,
                is_dir,
            });
        }
        off = next;
    }
    Ok(entries)
}

fn dos_to_system_time(date: u16, time: u16) -> Option<SystemTime> {
    if date == 0 {
        return None;
    }
    let year = 1980 + ((date >> 9) & 0x7f) as i64;
    let month = ((date >> 5) & 0x0f) as i64;
    let day = (date & 0x1f) as i64;
    let hour = ((time >> 11) & 0x1f) as i64;
    let min = ((time >> 5) & 0x3f) as i64;
    let sec = ((time & 0x1f) * 2) as i64;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day) - days_from_civil(1970, 1, 1);
    let secs = days * 86_400 + hour * 3_600 + min * 60 + sec;
    if secs >= 0 {
        Some(UNIX_EPOCH + Duration::from_secs(secs as u64))
    } else {
        None
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn join_safe(root: &Path, safe_rel: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for seg in safe_rel.split('/') {
        if !seg.is_empty() && seg != "." && seg != ".." {
            out.push(seg);
        }
    }
    out
}

fn u16_le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn u64_le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([
        b[o],
        b[o + 1],
        b[o + 2],
        b[o + 3],
        b[o + 4],
        b[o + 5],
        b[o + 6],
        b[o + 7],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn build_zip(items: &[(&str, &[u8], u16)]) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut cd = Vec::new();
        for (name, data, method) in items {
            let local_off = buf.len() as u32;
            let crc = crc32fast::hash(data);
            let comp = if *method == 8 {
                let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let nb = name.as_bytes();
            buf.extend_from_slice(&LOCAL_HEADER_SIG.to_le_bytes());
            buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
            buf.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8
            buf.extend_from_slice(&method.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&crc.to_le_bytes());
            buf.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(nb);
            buf.extend_from_slice(&comp);

            cd.extend_from_slice(&CENTRAL_DIR_SIG.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0x0800u16.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(nb);
        }
        let cd_off = buf.len() as u32;
        let cd_size = cd.len() as u32;
        buf.extend_from_slice(&cd);
        buf.extend_from_slice(&EOCD_SIG.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(items.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(items.len() as u16).to_le_bytes());
        buf.extend_from_slice(&cd_size.to_le_bytes());
        buf.extend_from_slice(&cd_off.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf
    }

    async fn spawn_range_server(body: Vec<u8>, allow_range: bool) -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let data = Arc::new(body);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let data = data.clone();
                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 4096];
                    let Ok(n) = sock.read(&mut req_buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let is_head = first.starts_with("HEAD ");
                    let range_hdr = req.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("range").then(|| v.trim())
                    });
                    if allow_range
                        && let Some(r) = range_hdr
                        && let Some(spec) = r.strip_prefix("bytes=")
                    {
                        let (s, e) = spec.split_once('-').unwrap_or(("0", ""));
                        let start: usize = s.parse().unwrap_or(0);
                        let end: usize = e
                            .parse()
                            .unwrap_or(data.len().saturating_sub(1))
                            .min(data.len().saturating_sub(1));
                        let slice = &data[start..=end];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len(),
                            slice.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        if !is_head {
                            let _ = sock.write_all(slice).await;
                        }
                        return;
                    }
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        if allow_range {
                            "Accept-Ranges: bytes\r\n"
                        } else {
                            ""
                        },
                        data.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    if !is_head {
                        let _ = sock.write_all(&data).await;
                    }
                });
            }
        });
        Url::parse(&format!("http://{addr}/test.zip")).unwrap()
    }

    #[test]
    fn sanitizes_traversal_paths() {
        assert_eq!(
            sanitize_zip_path("../../etc/passwd").as_deref(),
            Some("etc/passwd")
        );
        assert_eq!(
            sanitize_zip_path("C:\\dir\\sub\\a.txt").as_deref(),
            Some("dir/sub/a.txt")
        );
        assert_eq!(sanitize_zip_path("/.././").as_deref(), None);
    }

    #[tokio::test]
    async fn inspect_and_extract_stored_and_deflated_entries() {
        let zip = build_zip(&[
            ("hello.txt", b"Hello stored world!", 0),
            (
                "sub/big.txt",
                &"Deflate test payload! ".repeat(50).into_bytes(),
                8,
            ),
        ]);
        let url = spawn_range_server(zip, true).await;
        let opts = Options::default();
        let headers = HeaderMap::new();
        let listing = inspect(&url, &headers, &opts, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(listing.entries.len(), 2);
        assert_eq!(listing.entries[0].name, "hello.txt");
        assert_eq!(listing.entries[1].name, "sub/big.txt");

        let dir = tempfile::tempdir().unwrap();
        let out = download_entries(
            &url,
            &headers,
            &opts,
            dir.path(),
            &listing.entries[1..2],
            |_, _, _| {},
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(
            std::fs::read(&out[0]).unwrap(),
            "Deflate test payload! ".repeat(50).into_bytes()
        );
    }

    #[tokio::test]
    async fn rejects_server_without_range_support() {
        let zip = build_zip(&[("a.txt", b"abc", 0)]);
        let url = spawn_range_server(zip, false).await;
        let err = inspect(
            &url,
            &HeaderMap::new(),
            &Options::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RemoteZipError::NoRangeSupport));
    }
}
