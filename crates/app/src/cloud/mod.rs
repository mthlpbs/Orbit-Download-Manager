mod browser;
mod settings;
mod transfer;

pub use browser::{Action, Browser, TransferRow};
pub use settings::SettingsPane;
pub use transfer::{DownloadPick, Local, Transfer, UploadJob, check_destination};

use std::future::Future;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use odm_tools::rclone::{self, Binary, CancellationToken, Client, Error};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    Auto,
    Choose,
    Managed,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub mode: Mode,
    pub executable: Option<PathBuf>,
    pub config: Option<PathBuf>,
}

impl Preferences {
    pub async fn connect(self, cancel: CancellationToken) -> Result<(Binary, Client), Error> {
        let tools = odm_tools::tools_dir().ok_or(Error::Missing)?;
        let preferred = match self.mode {
            Mode::Choose => self.executable,
            Mode::Auto | Mode::Managed => None,
        };
        let binary = rclone::discover(preferred, tools, cancel.child_token()).await?;
        let client = Client::new(&binary, self.config, cancel).await?;
        Ok((binary, client))
    }
}

struct Task<T> {
    cancel: CancellationToken,
    rx: mpsc::Receiver<Result<T, Error>>,
}

impl<T: Send + 'static> Task<T> {
    fn run<F, Fut>(rt: &tokio::runtime::Handle, ctx: &egui::Context, work: F) -> Self
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let cancel = CancellationToken::new();
        let run = cancel.clone();
        rt.spawn(async move {
            let _ = tx.send(work(run).await);
            ctx.request_repaint();
        });
        Self { cancel, rx }
    }

    fn poll(slot: &mut Option<Self>, ctx: &egui::Context) -> Option<Result<T, Error>> {
        let task = slot.as_ref()?;
        let result = match task.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Disconnected) => Err(Error::Start),
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return None;
            }
        };
        *slot = None;
        Some(result)
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_profiles_default_to_auto_detection_and_rclones_config() {
        let settings: crate::settings::Settings =
            serde_json::from_str(r#"{"max_connections":12}"#).unwrap();
        assert_eq!(settings.max_connections, 12);
        assert_eq!(settings.cloud, Preferences::default());
        let mut saved = settings;
        saved.cloud.mode = Mode::Choose;
        saved.cloud.executable = Some(PathBuf::from("C:/Orbit Tools/rclone.exe"));
        let decoded: crate::settings::Settings =
            serde_json::from_value(serde_json::to_value(&saved).unwrap()).unwrap();
        assert_eq!(decoded.cloud, saved.cloud);
    }
}
