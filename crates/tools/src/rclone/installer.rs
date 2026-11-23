use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use odm_engine::download::State;
use odm_engine::verify::{Algo, Hash};
use odm_engine::{Destination, Download, Options, Request};
use sha2::{Digest, Sha256};
use url::Url;

use super::{Binary, CancellationToken, Error, Source, locator, process};

const RELEASES: &str = "https://downloads.rclone.org";
const LATEST: &str = "https://downloads.rclone.org/version.txt";

#[derive(Default)]
pub struct InstallProgress {
    got: AtomicU64,
    total: AtomicU64,
}

impl InstallProgress {
    pub fn snapshot(&self) -> (u64, Option<u64>) {
        let total = self.total.load(Ordering::Relaxed);
        (
            self.got.load(Ordering::Relaxed),
            (total > 0).then_some(total),
        )
    }
}

fn architecture() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("amd64"),
        ("windows", "aarch64") => Some("arm64"),
        ("windows", "x86") => Some("386"),
        _ => None,
    }
}

pub fn can_install() -> bool {
    architecture().is_some()
}

async fn small(
    net: &Options,
    address: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<String, Error> {
    let url = Url::parse(address).map_err(|_| Error::Release)?;
    let client = odm_engine::http_client(net, &url).map_err(|_| Error::Release)?;
    let read = async {
        let mut response = client
            .get(url)
            .send()
            .await
            .map_err(|_| Error::Release)?
            .error_for_status()
            .map_err(|_| Error::Release)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Release)? {
            if bytes.len().saturating_add(chunk.len()) > limit {
                return Err(Error::Release);
            }
            bytes.extend_from_slice(&chunk);
        }
        String::from_utf8(bytes).map_err(|_| Error::Release)
    };
    tokio::select! {
        _ = cancel.cancelled() => Err(Error::Cancelled),
        result = tokio::time::timeout(process::QUERY_TIMEOUT, read) => result.map_err(|_| Error::Timeout)?,
    }
}

pub async fn latest_version(net: &Options, cancel: &CancellationToken) -> Result<String, Error> {
    let text = small(net, LATEST, 1024, cancel).await?;
    let version = text.split_whitespace().last().ok_or(Error::Release)?;
    locator::release_version(version)
        .ok_or(Error::Release)
        .map(str::to_owned)
}

pub async fn install_latest(
    tools_dir: &Path,
    net: &Options,
    progress: &InstallProgress,
    cancel: CancellationToken,
) -> Result<Binary, Error> {
    let arch = architecture().ok_or(Error::UnsupportedPlatform)?;
    let version = latest_version(net, &cancel).await?;
    let root = tools_dir.join("rclone");
    if let Some(current) = locator::managed(&root)
        && let Ok(current) = super::probe(current, Source::Managed, cancel.child_token()).await
        && !crate::newer(&version[1..], &current.version[1..])
    {
        return Ok(current);
    }
    let folder = format!("rclone-{version}-windows-{arch}");
    let asset = format!("{folder}.zip");
    let dir = format!("{RELEASES}/{version}");
    let sums = small(net, &format!("{dir}/SHA256SUMS"), 2 * 1024 * 1024, &cancel).await?;
    let expected = crate::sum_for(&sums, &asset).ok_or(Error::Checksum)?;
    let url = Url::parse(&format!("{dir}/{asset}")).map_err(|_| Error::Release)?;

    tokio::fs::create_dir_all(&root).await?;
    let staging_root = tools_dir.to_owned();
    let staged = tokio::task::spawn_blocking(move || tempfile::tempdir_in(staging_root))
        .await
        .map_err(|_| Error::Archive)??;
    let archive = staged.path().join("release.zip");
    fetch(url, &archive, expected, net, progress, &cancel).await?;

    let stage = staged.path().to_owned();
    let unzip_cancel = cancel.child_token();
    let executable = tokio::task::spawn_blocking(move || {
        extract(&stage, &archive, &folder, expected, &unzip_cancel)
    })
    .await
    .map_err(|_| Error::Archive)??;
    let checked = super::probe(executable.clone(), Source::Managed, cancel.child_token()).await?;
    if checked.version != version {
        return Err(Error::InvalidBinary);
    }
    process::check_cancel(&cancel)?;
    let installed = tokio::task::spawn_blocking(move || {
        let folder = root.join(&version);
        std::fs::create_dir_all(&folder)?;
        let exe = folder.join("rclone.exe");
        let bytes = std::fs::read(executable)?;
        craft_atomic::atomic_write(&exe, &bytes)?;
        crate::make_current(&root, crate::Installed { exe, version }).map_err(|_| Error::Archive)
    })
    .await
    .map_err(|_| Error::Archive)??;
    Ok(Binary {
        path: installed.exe,
        version: installed.version,
        source: Source::Managed,
    })
}

async fn fetch(
    url: Url,
    path: &Path,
    expected: [u8; 32],
    net: &Options,
    progress: &InstallProgress,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    process::check_cancel(cancel)?;
    let options = Options {
        checksum: Some(Hash {
            algo: Algo::Sha256,
            value: expected.to_vec(),
        }),
        ..net.clone()
    };
    let download = Download::start(
        Request {
            url,
            headers: Default::default(),
            dest: Destination::File(path.to_owned()),
        },
        options,
    );
    let limit = tokio::time::Instant::now() + Duration::from_secs(15 * 60);
    loop {
        let status = download.snapshot();
        progress.got.store(status.downloaded, Ordering::Relaxed);
        progress
            .total
            .store(status.size.unwrap_or(0), Ordering::Relaxed);
        if matches!(status.state, State::Done | State::Failed | State::Cancelled) {
            break;
        }
        let stopped = tokio::select! {
            _ = cancel.cancelled() => Some(Error::Cancelled),
            _ = tokio::time::sleep_until(limit) => Some(Error::Timeout),
            _ = tokio::time::sleep(Duration::from_millis(100)) => None,
        };
        if let Some(error) = stopped {
            download.cancel();
            let _ = download.wait().await;
            return Err(error);
        }
    }
    match download.wait().await {
        Ok(_) => Ok(()),
        Err(odm_engine::Error::ChecksumMismatch(_)) => Err(Error::Checksum),
        Err(_) => Err(Error::Release),
    }
}

fn extract(
    stage: &Path,
    archive: &Path,
    folder: &str,
    expected: [u8; 32],
    cancel: &CancellationToken,
) -> Result<PathBuf, Error> {
    let mut file = std::fs::File::open(archive)?;
    let mut sha = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        process::check_cancel(cancel)?;
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        sha.update(&buffer[..read]);
    }
    if sha.finalize().as_slice() != expected {
        return Err(Error::Checksum);
    }
    let mut archive = zip::ZipArchive::new(file).map_err(|_| Error::Archive)?;
    let member = format!("{folder}/rclone.exe");
    let mut entry = archive.by_name(&member).map_err(|_| Error::Archive)?;
    if !entry.is_file() || entry.enclosed_name().is_none() || entry.size() > 160 * 1024 * 1024 {
        return Err(Error::Archive);
    }
    let exe = stage.join("rclone.exe");
    let mut out = std::fs::File::create_new(&exe)?;
    use std::io::Write as _;
    loop {
        process::check_cancel(cancel)?;
        let read = entry.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        out.write_all(&buffer[..read])?;
    }
    out.sync_all()?;
    Ok(exe)
}
