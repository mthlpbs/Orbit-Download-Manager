use std::path::{Path, PathBuf};

use super::{CancellationToken, Error, process};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Chosen,
    Managed,
    Bundled,
    Path,
    Detected,
}

#[derive(Clone, Debug)]
pub struct Binary {
    pub path: PathBuf,
    pub version: String,
    pub source: Source,
}

pub async fn probe(
    path: PathBuf,
    source: Source,
    cancel: CancellationToken,
) -> Result<Binary, Error> {
    tokio::task::spawn_blocking(move || inspect(&path, source, &cancel))
        .await
        .map_err(|_| Error::InvalidBinary)?
}

pub async fn discover(
    chosen: Option<PathBuf>,
    tools_dir: PathBuf,
    cancel: CancellationToken,
) -> Result<Binary, Error> {
    tokio::task::spawn_blocking(move || {
        let name = crate::system::program_name("rclone");
        let root = tools_dir.join("rclone");
        let managed = managed(&root).map(|path| (path, Source::Managed));
        let bundled = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| (dir.join(&name), Source::Bundled)));
        let path = std::env::var_os("PATH").unwrap_or_default();
        let search = std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| (dir.join(&name), Source::Path));
        let extra = crate::system::extra_dirs()
            .into_iter()
            .map(|dir| (dir.join(&name), Source::Detected));
        #[cfg(windows)]
        let extra = extra.chain(
            ["ProgramFiles", "ProgramFiles(x86)"]
                .into_iter()
                .filter_map(std::env::var_os)
                .map(|dir| {
                    (
                        PathBuf::from(dir).join("rclone").join(&name),
                        Source::Detected,
                    )
                }),
        );
        let preferred = chosen.map(|path| (path, Source::Chosen));
        locate(
            preferred
                .into_iter()
                .chain(bundled)
                .chain(managed)
                .chain(search)
                .chain(extra),
            &cancel,
        )
    })
    .await
    .map_err(|_| Error::Start)?
}

fn locate(
    paths: impl IntoIterator<Item = (PathBuf, Source)>,
    cancel: &CancellationToken,
) -> Result<Binary, Error> {
    let mut seen = std::collections::HashSet::new();
    for (path, source) in paths {
        process::check_cancel(cancel)?;
        if seen.insert(path.clone())
            && let Ok(binary) = inspect(&path, source, cancel)
        {
            return Ok(binary);
        }
    }
    process::check_cancel(cancel)?;
    Err(Error::Missing)
}

pub(super) fn managed(root: &Path) -> Option<PathBuf> {
    let saved: crate::Installed =
        serde_json::from_slice(&std::fs::read(root.join("current.json")).ok()?).ok()?;
    let path = root
        .join(release_version(&saved.version)?)
        .join(crate::system::program_name("rclone"));
    path.is_file().then_some(path)
}

fn inspect(path: &Path, source: Source, cancel: &CancellationToken) -> Result<Binary, Error> {
    if !path.is_absolute() || !path.is_file() {
        return Err(Error::InvalidBinary);
    }
    let mut cmd = process::command(path, None);
    cmd.arg("version");
    let output = process::capture(cmd, None, "version check", cancel)?;
    let text = std::str::from_utf8(&output).map_err(|_| Error::InvalidBinary)?;
    let version = text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("rclone "))
        .and_then(|line| line.split_whitespace().next())
        .ok_or(Error::InvalidBinary)?;
    if !version.starts_with('v')
        || version.len() < 4
        || !version[1..]
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'+' | b'_'))
    {
        return Err(Error::InvalidBinary);
    }
    Ok(Binary {
        path: path.to_owned(),
        version: version.into(),
        source,
    })
}

pub(super) fn release_version(tag: &str) -> Option<&str> {
    let version = tag.strip_prefix('v')?;
    let parts: Vec<_> = version.split('.').collect();
    (parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
    .then_some(tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_versions_that_could_name_a_different_file() {
        assert_eq!(release_version("v1.76.0"), Some("v1.76.0"));
        for tag in ["1.76.0", "v1.76.0-rc2", "v1.76.0/../rclone.exe", "v1..0"] {
            assert!(release_version(tag).is_none());
        }
    }
}
