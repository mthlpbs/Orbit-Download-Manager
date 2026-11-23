use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use odm_engine::download::{Snapshot, State};
use odm_tools::rclone::{CancellationToken, Client, Entry, Error, RemotePath, Stats};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Transfer {
    pub source: RemotePath,
    pub config: PathBuf,
    pub local: Local,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum Local {
    DownloadRoot(PathBuf),
    UploadSource(PathBuf),
}

impl Transfer {
    pub fn upload_source(&self) -> Option<&Path> {
        match &self.local {
            Local::UploadSource(path) => Some(path),
            Local::DownloadRoot(_) => None,
        }
    }

    pub fn download_root(&self) -> Option<&Path> {
        match &self.local {
            Local::DownloadRoot(path) => Some(path),
            Local::UploadSource(_) => None,
        }
    }
}

pub struct DownloadPick {
    pub source: RemotePath,
    pub dest: PathBuf,
    pub size: Option<u64>,
}

pub(super) async fn expand(
    client: Client,
    folder: RemotePath,
    entries: Vec<Entry>,
    root: PathBuf,
    cancel: CancellationToken,
) -> Result<Vec<DownloadPick>, Error> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for entry in entries {
        let item = folder.child(&entry.path)?;
        if entry.is_dir {
            let (tx, rx) = std::sync::mpsc::channel();
            client
                .list(item.clone(), true, cancel.child_token(), move |entry| {
                    tx.send(entry).map_err(|_| Error::Cancelled)
                })
                .await?;
            for entry in rx.try_iter().filter(|entry| !entry.is_dir) {
                let source = item.child(&entry.path)?;
                if seen.insert(source.path.clone()) {
                    add_pick(
                        &root,
                        source,
                        &format!("{}/{}", item.name(), entry.path),
                        entry.size,
                        &mut files,
                    )?;
                }
            }
        } else if seen.insert(item.path.clone()) {
            let name = item.name().to_owned();
            add_pick(&root, item, &name, entry.size, &mut files)?;
        }
    }
    Ok(files)
}

fn add_pick(
    root: &Path,
    source: RemotePath,
    relative: &str,
    size: i64,
    files: &mut Vec<DownloadPick>,
) -> Result<(), Error> {
    let mut dest = root.to_owned();
    let parts: Vec<_> = relative.split('/').collect();
    for component in parts {
        if matches!(component, "" | "." | "..") || component.contains(['\\', '\0']) {
            return Err(Error::InvalidPath);
        }
        let safe = odm_engine::naming::sanitize(component);
        if !matches!(
            Path::new(&safe).components().next(),
            Some(std::path::Component::Normal(_))
        ) {
            return Err(Error::InvalidPath);
        }
        dest.push(safe);
    }
    check_destination(root, &dest)?;
    files.push(DownloadPick {
        source,
        dest,
        size: u64::try_from(size).ok(),
    });
    Ok(())
}

/// Existing directories below the chosen root must be real directories. The root itself can be
/// a path the user chose through a junction, e.g. a redirected Downloads folder.
pub fn check_destination(root: &Path, dest: &Path) -> Result<(), Error> {
    let relative = dest.strip_prefix(root).map_err(|_| Error::InvalidPath)?;
    if !root.is_absolute()
        || relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(Error::InvalidPath);
    }
    let mut path = root.to_owned();
    for part in relative.parent().into_iter().flat_map(Path::components) {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt as _;
                    if metadata.file_attributes() & 0x400 != 0 {
                        return Err(Error::InvalidPath);
                    }
                }
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err(Error::InvalidPath);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub struct UploadJob {
    cancel: CancellationToken,
    view: Arc<Mutex<Snapshot>>,
}

impl UploadJob {
    pub fn start(
        rt: &tokio::runtime::Handle,
        identity: url::Url,
        prefs: super::Preferences,
        transfer: Transfer,
    ) -> Self {
        let cancel = CancellationToken::new();
        let view = Arc::new(Mutex::new(Snapshot {
            state: State::Probing,
            url: identity,
            file: None,
            size: None,
            downloaded: 0,
            resumable: Some(false),
            segments: Vec::new(),
            connections: Vec::new(),
            error: None,
            failure: None,
            events: Vec::new(),
            at_service: None,
            server: None,
            finishing: None,
        }));
        let run = cancel.clone();
        let state = view.clone();
        rt.spawn(async move {
            let result = async {
                let local = transfer
                    .upload_source()
                    .ok_or(Error::InvalidPath)?
                    .to_owned();
                let (_, client) = super::Preferences {
                    config: Some(transfer.config.clone()),
                    ..prefs
                }
                .connect(run.child_token())
                .await?;
                let progress = state.clone();
                client
                    .upload(local, transfer.source, run.child_token(), move |stats| {
                        update_upload(&progress, stats);
                    })
                    .await
            }
            .await;
            let mut view = state.lock().unwrap_or_else(|e| e.into_inner());
            view.state = match result {
                Ok(()) => State::Done,
                Err(Error::Cancelled) => State::Cancelled,
                Err(error) => {
                    view.error = Some(error.to_string());
                    view.failure = Some(odm_engine::Error::Cloud(error.to_string()));
                    State::Failed
                }
            };
        });
        Self { cancel, view }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.view.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for UploadJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn update_upload(view: &Mutex<Snapshot>, stats: Stats) {
    let mut view = view.lock().unwrap_or_else(|e| e.into_inner());
    view.state = State::Downloading;
    view.downloaded = view.downloaded.max(stats.bytes);
    view.size = (stats.total_bytes > 0).then_some(stats.total_bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_use_safe_names_and_reject_paths_outside_the_destination() {
        let root = tempfile::tempdir().unwrap();
        let source = RemotePath::new("cloud".into(), "Pictures/CON.txt".into()).unwrap();
        let mut picks = Vec::new();
        add_pick(
            root.path(),
            source.clone(),
            "Pictures/CON.txt",
            8,
            &mut picks,
        )
        .unwrap();
        assert!(picks[0].dest.starts_with(root.path().join("Pictures")));
        assert_ne!(picks[0].dest.file_name().unwrap(), "CON.txt");
        for bad in ["../leak", "/absolute", "x\\..\\leak"] {
            assert!(add_pick(root.path(), source.clone(), bad, 0, &mut picks).is_err());
        }
    }
}
