use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use tokio::sync::Semaphore;
use tokio::sync::oneshot;

use crate::model::{Item, Status};
use crate::settings::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirusCheck {
    Checking,
    Passed,
    Failed,
}

impl VirusCheck {
    pub fn label(self) -> &'static str {
        match self {
            Self::Checking => crate::i18n::t("Virus check in progress"),
            Self::Passed => crate::i18n::t("Virus check passed"),
            Self::Failed => crate::i18n::t("Virus check failed"),
        }
    }
}

struct Scan {
    id: u64,
    result: oneshot::Receiver<Result<(), String>>,
}

pub struct Scans {
    running: Vec<Scan>,
    slot: Arc<Semaphore>,
}

impl Default for Scans {
    fn default() -> Self {
        Self {
            running: Vec::new(),
            slot: Arc::new(Semaphore::new(1)),
        }
    }
}

impl Scans {
    pub fn start(
        &mut self,
        item: &mut Item,
        settings: &Settings,
        runtime: &tokio::runtime::Handle,
        ctx: &egui::Context,
    ) -> bool {
        self.running.retain(|scan| scan.id != item.id);
        item.virus_check = None;
        let program = PathBuf::from(settings.scanner_program.trim());
        if !program.is_absolute() || item.remote.is_some() {
            return false;
        }
        let files = item
            .written_files
            .clone()
            .unwrap_or_else(|| vec![item.dest.clone()]);
        if files.is_empty() {
            return false;
        }
        let arguments = settings.scanner_arguments.clone();
        let slot = self.slot.clone();
        let (send, result) = oneshot::channel();
        let ctx = ctx.clone();
        runtime.spawn(async move {
            let _permit = slot
                .acquire()
                .await
                .expect("the scanner semaphore stays open");
            let scan = run(&program, &arguments, files).await;
            let _ = send.send(scan);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
        self.running.push(Scan {
            id: item.id,
            result,
        });
        item.virus_check = Some(VirusCheck::Checking);
        item.note(crate::i18n::t("Virus scan queued"));
        true
    }

    pub fn poll(&mut self, items: &mut [Item]) -> bool {
        let mut changed = false;
        self.running.retain_mut(|scan| {
            let result = match scan.result.try_recv() {
                Ok(result) => result,
                Err(oneshot::error::TryRecvError::Empty) => return true,
                Err(error) => Err(error.to_string()),
            };
            if let Some(item) = items.iter_mut().find(|item| {
                item.id == scan.id
                    && item.status == Status::Complete
                    && item.virus_check == Some(VirusCheck::Checking)
            }) {
                match result {
                    Ok(()) => {
                        item.virus_check = Some(VirusCheck::Passed);
                        item.note(crate::i18n::t("Virus scanner finished"));
                    }
                    Err(error) => {
                        item.virus_check = Some(VirusCheck::Failed);
                        item.note(crate::i18n::fmt(
                            crate::i18n::t("Virus scanner reported an error: {error}"),
                            &[("error", &error)],
                        ));
                    }
                }
                changed = true;
            }
            false
        });
        changed
    }
}

async fn run(program: &Path, arguments: &str, files: Vec<PathBuf>) -> Result<(), String> {
    let arguments = parse(arguments).map_err(|error| error.to_string())?;
    for file in files {
        if tokio::fs::metadata(&file).await.is_err() {
            return Err(format!("File no longer available: {}", file.display()));
        }
        let mut command = tokio::process::Command::new(program);
        command
            .args(file_arguments(&arguments, &file))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        let status = command.status().await.map_err(|error| error.to_string())?;
        if !status.success() {
            return Err(status.to_string());
        }
    }
    Ok(())
}

fn file_arguments(arguments: &[String], file: &Path) -> Vec<OsString> {
    let mut placed = false;
    let mut command: Vec<OsString> = arguments
        .iter()
        .map(|argument| {
            let mut parts = argument.split("[File]");
            let mut expanded = OsString::from(parts.next().unwrap_or_default());
            for part in parts {
                placed = true;
                expanded.push(file);
                expanded.push(part);
            }
            expanded
        })
        .collect();
    if !placed {
        command.push(file.as_os_str().to_owned());
    }
    command
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn parse(arguments: &str) -> std::io::Result<Vec<String>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

    let line: Vec<u16> = format!("scanner.exe {arguments}\0")
        .encode_utf16()
        .collect();
    let mut count = 0;
    // SAFETY: line is terminated, and Win32 returns count pointers to terminated arguments
    // in a single allocation that must be released with LocalFree.
    unsafe {
        let argv = CommandLineToArgvW(line.as_ptr(), &mut count);
        if argv.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let args = std::slice::from_raw_parts(argv, count as usize)
            .iter()
            .skip(1)
            .map(|&arg| {
                let len = (0..).take_while(|&i| *arg.add(i) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(arg, len))
            })
            .collect();
        LocalFree(argv.cast());
        Ok(args)
    }
}

#[cfg(not(windows))]
fn parse(arguments: &str) -> std::io::Result<Vec<String>> {
    shlex::split(arguments)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid arguments"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_path_stays_in_a_single_argument() {
        let file = Path::new("a folder/file & name.zip");
        let args = parse(r#"--mode "full scan" "--target=[File]""#).unwrap();
        assert_eq!(
            file_arguments(&args, file),
            ["--mode", "full scan", "--target=a folder/file & name.zip"].map(OsString::from)
        );
        assert_eq!(
            file_arguments(&parse("--scan").unwrap(), file),
            [OsString::from("--scan"), file.as_os_str().to_owned()]
        );
    }
}
