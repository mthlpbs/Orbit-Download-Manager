use std::io::{Read, Write};
use std::path::Path;
use std::process::{ChildStdout, Command, ExitStatus};
use std::time::{Duration, Instant};

use serde_json::Value;
use url::Url;

use super::{CancellationToken, Error};

pub(super) const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT: u64 = 32 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(30);

pub(super) struct Process(crate::proc::Spawned);

impl Process {
    pub(super) fn spawn(command: Command, input: Option<&str>) -> Result<Self, Error> {
        let child = crate::proc::spawn_with_input(command, "rclone", input.is_some())
            .map_err(|_| Error::Start)?;
        let mut process = Self(child);
        if let Some(input) = input {
            let mut stdin = process.0.child.stdin.take().ok_or(Error::Start)?;
            stdin.write_all(input.as_bytes())?;
        }
        Ok(process)
    }

    fn stdout(&mut self) -> Result<ChildStdout, Error> {
        self.0.child.stdout.take().ok_or(Error::Start)
    }

    fn status(&mut self) -> Result<Option<ExitStatus>, Error> {
        self.0.child.try_wait().map_err(Into::into)
    }

    pub(super) fn endpoint(
        &mut self,
        prefix: &str,
        cancel: &CancellationToken,
    ) -> Result<Url, Error> {
        let limit = Instant::now() + QUERY_TIMEOUT;
        loop {
            check_cancel(cancel)?;
            if let Some(url) = self.0.tail().lines().rev().find_map(|line| {
                let json: Value = serde_json::from_str(line).ok()?;
                let address = json.get("msg")?.as_str()?.strip_prefix(prefix)?;
                let url = Url::parse(address.trim_start_matches('[').trim_end_matches(']')).ok()?;
                is_loopback(&url).then_some(url)
            }) {
                return Ok(url);
            }
            if self.status()?.is_some() || Instant::now() >= limit {
                return Err(Error::Loopback);
            }
            std::thread::sleep(POLL);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.0.kill();
        let _ = self.0.child.wait();
    }
}

pub(super) fn command(exe: &Path, config: Option<&Path>) -> Command {
    let mut command = Command::new(exe);
    // The app handles subprocess output privately. Inherited global rclone options must not
    // enable a listener, external log file, or a dump of requests containing credentials.
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(|name| {
            let name = name.to_ascii_uppercase();
            matches!(
                name.as_str(),
                "RCLONE_RC"
                    | "RCLONE_LOG_FILE"
                    | "RCLONE_SYSLOG"
                    | "RCLONE_PROXY"
                    | "RCLONE_AUTH_PROXY"
                    | "RCLONE_HTPASSWD"
                    | "RCLONE_CERT"
                    | "RCLONE_KEY"
                    | "RCLONE_BASEURL"
                    | "RCLONE_USE_JSON_LOG"
            ) || name.starts_with("RCLONE_RC_")
                || name.starts_with("RCLONE_DUMP")
        }) {
            command.env_remove(name);
        }
    }
    command.args(["--use-json-log", "--ask-password=false"]);
    if let Some(config) = config {
        command.arg("--config").arg(config);
    }
    command
}

pub(super) fn capture(
    cmd: Command,
    input: Option<&str>,
    operation: &'static str,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, Error> {
    run(
        cmd,
        input,
        operation,
        QUERY_TIMEOUT,
        cancel,
        move |pipe| {
            let mut buffer = Vec::new();
            pipe.take(MAX_OUTPUT + 1).read_to_end(&mut buffer)?;
            if buffer.len() as u64 > MAX_OUTPUT {
                return Err(Error::Output(operation));
            }
            Ok(buffer)
        },
        |_| {},
    )
}

pub(super) fn run<T: Send + 'static>(
    cmd: Command,
    input: Option<&str>,
    operation: &'static str,
    timeout: Duration,
    cancel: &CancellationToken,
    read: impl FnOnce(ChildStdout) -> Result<T, Error> + Send + 'static,
    mut log: impl FnMut(&str),
) -> Result<T, Error> {
    check_cancel(cancel)?;
    let mut process = Process::spawn(cmd, input)?;
    let pipe = process.stdout()?;
    let reader = std::thread::spawn(move || read(pipe));
    let limit = Instant::now() + timeout;
    let mut last_log = Instant::now();
    loop {
        check_cancel(cancel)?;
        if Instant::now() >= limit {
            return Err(Error::Timeout);
        }
        if let Some(status) = process.status()? {
            if !status.success() {
                return Err(Error::Command(operation));
            }
            // Let the stdout reader consume buffered output and keep checking cancellation
            // while it hands records downstream.
            if reader.is_finished() {
                log(&process.0.tail());
                return reader.join().map_err(|_| Error::Output(operation))?;
            }
        }
        if last_log.elapsed() >= Duration::from_millis(250) {
            log(&process.0.tail());
            last_log = Instant::now();
        }
        std::thread::sleep(POLL);
    }
}

pub(super) fn check_cancel(cancel: &CancellationToken) -> Result<(), Error> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

pub(super) fn is_loopback(url: &Url) -> bool {
    url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
}

pub(super) fn token() -> Result<String, Error> {
    let mut bytes = [0; 32];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| Error::Loopback)?;
    Ok(hex::encode(bytes))
}
