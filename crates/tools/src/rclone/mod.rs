//! Orbit's rclone helper, remote operations, and authenticated download bridge.

mod client;
mod installer;
mod locator;
mod process;

pub use client::{
    Client, ConfigSession, ConfigStep, Entry, Example, Provider, ProviderOption, Remote,
    RemotePath, Serve, Stats,
};
pub use installer::{InstallProgress, can_install, install_latest, latest_version};
pub use locator::{Binary, Source, discover, probe};
pub use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("rclone was not found")]
    Missing,
    #[error("The selected executable did not report a valid rclone version")]
    InvalidBinary,
    #[error("The rclone configuration path is invalid or unavailable")]
    ConfigPath,
    #[error("The remote configuration changed while it was open. Reopen it and try again.")]
    ConfigChanged,
    #[error("Invalid cloud remote name or path")]
    InvalidPath,
    #[error("The rclone operation was cancelled")]
    Cancelled,
    #[error("rclone did not respond before the timeout")]
    Timeout,
    #[error("Could not start rclone")]
    Start,
    #[error("rclone could not complete {0}")]
    Command(&'static str),
    #[error("rclone returned an unexpected response for {0}")]
    Output(&'static str),
    #[error("Could not establish an authenticated localhost connection to rclone")]
    Loopback,
    #[error("The rclone remote already exists")]
    AlreadyExists,
    #[error("This remote is read-only or is defined outside the rclone configuration file")]
    ReadOnlyRemote,
    #[error("This rclone provider or version does not support the operation")]
    Unsupported,
    #[error("There is no managed rclone download for this system")]
    UnsupportedPlatform,
    #[error("Could not retrieve an official rclone release")]
    Release,
    #[error("The rclone archive failed SHA-256 verification")]
    Checksum,
    #[error("The rclone release archive is invalid")]
    Archive,
    #[error("An I/O operation for rclone failed ({0})")]
    Io(std::io::ErrorKind),
}

impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value.kind())
    }
}
