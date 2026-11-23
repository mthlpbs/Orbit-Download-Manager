use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use super::{Binary, CancellationToken, Error, process};

const TRANSFER_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
type Options = BTreeMap<String, String>;
type Config = BTreeMap<String, Options>;

#[derive(Clone)]
pub struct Client {
    exe: PathBuf,
    config: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub provider: Option<String>,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct RemotePath {
    pub remote: String,
    pub path: String,
}

impl RemotePath {
    pub fn new(remote: String, path: String) -> Result<Self, Error> {
        let result = Self { remote, path };
        result.argument()?;
        Ok(result)
    }

    pub fn child(&self, relative: &str) -> Result<Self, Error> {
        if relative.is_empty() || !valid_path(relative) {
            return Err(Error::InvalidPath);
        }
        let path = if self.path.is_empty() {
            relative.into()
        } else {
            format!("{}/{relative}", self.path)
        };
        Self::new(self.remote.clone(), path)
    }

    pub fn parent(&self) -> Option<Self> {
        if self.path.is_empty() {
            return None;
        }
        let path = self.path.rsplit_once('/').map_or("", |(p, _)| p);
        Some(Self {
            remote: self.remote.clone(),
            path: path.into(),
        })
    }

    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or_default()
    }

    fn argument(&self) -> Result<String, Error> {
        if !valid_remote(&self.remote) || !valid_path(&self.path) {
            return Err(Error::InvalidPath);
        }
        Ok(format!("{}:{}", self.remote, self.path))
    }

    fn item_argument(&self) -> Result<String, Error> {
        if self.path.is_empty() {
            return Err(Error::InvalidPath);
        }
        self.argument()
    }
}

fn valid_remote(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.trim() == name
        && name != "."
        && name != ".."
        && !(name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ' | '+'))
}

fn valid_path(path: &str) -> bool {
    path.is_empty()
        || path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && !part.contains('\\')
                && !part.chars().any(char::is_control)
        })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Entry {
    pub path: String,
    pub name: String,
    pub size: i64,
    pub mod_time: String,
    pub is_dir: bool,
    #[serde(default, rename = "MimeType")]
    pub mime_type: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Provider {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub options: Vec<ProviderOption>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ProviderOption {
    pub name: String,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub advanced: bool,
    #[serde(default)]
    pub is_password: bool,
    #[serde(default)]
    pub examples: Vec<Example>,
    #[serde(default)]
    pub hide: u8,
    #[serde(default)]
    pub exclusive: bool,
    #[serde(default, rename = "Type")]
    pub value_type: String,
}

impl ProviderOption {
    pub fn secret(&self) -> bool {
        self.is_password
            || [
                "password",
                "pass",
                "secret",
                "token",
                "private_key",
                "credentials",
                "access_key",
            ]
            .iter()
            .any(|name| self.name.to_ascii_lowercase().contains(name))
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Example {
    pub value: String,
    #[serde(default)]
    pub help: String,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Stats {
    pub bytes: u64,
    pub total_bytes: u64,
    pub speed: f64,
    pub eta: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct ConfigStep {
    pub state: String,
    pub option: Option<ProviderOption>,
    #[serde(rename = "Error")]
    error: String,
}

impl ConfigStep {
    pub fn has_error(&self) -> bool {
        !self.error.is_empty()
    }
}

impl Client {
    pub async fn new(
        binary: &Binary,
        override_path: Option<PathBuf>,
        cancel: CancellationToken,
    ) -> Result<Self, Error> {
        let exe = binary.path.clone();
        let config = if let Some(path) = override_path {
            path
        } else {
            let mut cmd = process::command(&exe, None);
            cmd.args(["config", "file"]);
            let output =
                background(move || process::capture(cmd, None, "config file", &cancel)).await?;
            let text = std::str::from_utf8(&output).map_err(|_| Error::ConfigPath)?;
            PathBuf::from(text.lines().last().ok_or(Error::ConfigPath)?)
        };
        if !config.is_absolute() || config.file_name().is_none() || config.is_dir() {
            return Err(Error::ConfigPath);
        }
        Ok(Self { exe, config })
    }

    pub fn config_path(&self) -> &Path {
        &self.config
    }

    fn command(&self) -> std::process::Command {
        process::command(&self.exe, Some(&self.config))
    }

    async fn output(
        &self,
        args: &[&str],
        operation: &'static str,
        cancel: CancellationToken,
    ) -> Result<Vec<u8>, Error> {
        let mut cmd = self.command();
        cmd.args(args);
        background(move || process::capture(cmd, None, operation, &cancel)).await
    }

    async fn config(&self, cancel: CancellationToken) -> Result<Config, Error> {
        let output = self
            .output(&["config", "dump"], "read configuration", cancel)
            .await?;
        serde_json::from_slice(&output).map_err(|_| Error::Output("read configuration"))
    }

    pub async fn remotes(&self, cancel: CancellationToken) -> Result<Vec<Remote>, Error> {
        let config = self.config(cancel.child_token()).await?;
        let list = self
            .output(&["listremotes"], "list remotes", cancel)
            .await?;
        let list = std::str::from_utf8(&list).map_err(|_| Error::Output("list remotes"))?;
        Ok(list
            .lines()
            .filter_map(|line| {
                let name = line.trim_end().strip_suffix(':')?;
                valid_remote(name).then(|| Remote {
                    name: name.into(),
                    provider: config
                        .get(name)
                        .and_then(|remote| remote.get("type"))
                        .cloned(),
                })
            })
            .collect())
    }

    pub async fn providers(&self, cancel: CancellationToken) -> Result<Vec<Provider>, Error> {
        let data = self
            .output(&["config", "providers"], "list providers", cancel)
            .await?;
        serde_json::from_slice(&data).map_err(|_| Error::Output("list providers"))
    }

    pub async fn editable_fields(
        &self,
        name: String,
        provider: Provider,
        cancel: CancellationToken,
    ) -> Result<Options, Error> {
        let mut config = self.config(cancel).await?;
        let mut values = config.remove(&name).ok_or(Error::ReadOnlyRemote)?;
        values.retain(|name, _| {
            provider
                .options
                .iter()
                .any(|option| &option.name == name && !option.secret())
        });
        Ok(values)
    }

    pub async fn delete_remote(
        &self,
        name: String,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        if !valid_remote(&name) {
            return Err(Error::InvalidPath);
        }
        if !self.config(cancel.child_token()).await?.contains_key(&name) {
            return Err(Error::ReadOnlyRemote);
        }
        self.output(&["config", "delete", "--", &name], "delete remote", cancel)
            .await
            .map(drop)
    }

    pub async fn rename_remote(
        &self,
        old: String,
        new: String,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        if !valid_remote(&old) || !valid_remote(&new) {
            return Err(Error::InvalidPath);
        }
        if old == new {
            return Ok(());
        }
        let config = self.config(cancel.child_token()).await?;
        if config.keys().any(|name| name.eq_ignore_ascii_case(&new)) {
            return Err(Error::AlreadyExists);
        }
        // The config editor implements a single config write for a rename. It accepts the
        // displayed numeric selection, which also works for remotes whose names are numbers.
        let position = config
            .keys()
            .position(|name| name == &old)
            .ok_or(Error::ReadOnlyRemote)?;
        let selection = if old.parse::<i64>().is_ok() || old.bytes().all(|c| c.is_ascii_digit()) {
            (position + 1).to_string()
        } else {
            old.clone()
        };
        let input = format!("r\n{selection}\n{new}\nq\n");
        let mut cmd = self.command();
        cmd.arg("config");
        background(move || process::capture(cmd, Some(&input), "rename remote", &cancel)).await?;
        let check = self.config(CancellationToken::new()).await?;
        if check.contains_key(&old) || check.get(&new) != config.get(&old) {
            return Err(Error::Command("rename remote"));
        }
        Ok(())
    }

    pub async fn begin_config(
        &self,
        name: String,
        provider: String,
        editing: bool,
        cancel: &CancellationToken,
    ) -> Result<ConfigSession, Error> {
        if !valid_remote(&name)
            || !provider
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            || provider.is_empty()
        {
            return Err(Error::InvalidPath);
        }
        let current = self.config(cancel.child_token()).await?;
        if editing {
            if current.get(&name).and_then(|data| data.get("type")) != Some(&provider) {
                return Err(Error::ReadOnlyRemote);
            }
        } else if self
            .remotes(cancel.child_token())
            .await?
            .iter()
            .any(|r| r.name.eq_ignore_ascii_case(&name))
        {
            return Err(Error::AlreadyExists);
        }

        let original = self.config.clone();
        let (temp, config) = background(move || {
            let temp = tempfile::tempdir()?;
            let config = temp.path().join("rclone.conf");
            if original.is_file() {
                std::fs::copy(original, &config)?;
            }
            Ok((temp, config))
        })
        .await?;
        let staged = Self {
            exe: self.exe.clone(),
            config,
        };
        let client = Daemon::start(&staged, cancel.child_token()).await?;
        let original = current.get(&name).cloned();
        Ok(ConfigSession {
            real: self.clone(),
            name,
            provider,
            editing,
            original,
            client,
            _temp: temp,
        })
    }

    pub async fn list(
        &self,
        at: RemotePath,
        recursive: bool,
        cancel: CancellationToken,
        mut on_entry: impl FnMut(Entry) -> Result<(), Error> + Send + 'static,
    ) -> Result<(), Error> {
        let mut cmd = self.command();
        cmd.arg("lsjson");
        if recursive {
            cmd.arg("--recursive");
        }
        cmd.arg("--").arg(at.argument()?);
        background(move || {
            process::run(
                cmd,
                None,
                "list directory",
                Duration::from_secs(10 * 60),
                &cancel,
                move |pipe| parse_listing(BufReader::new(pipe), &mut on_entry),
                |_| {},
            )
        })
        .await
    }

    pub async fn test_connection(
        &self,
        name: String,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        let at = RemotePath::new(name, String::new())?;
        self.output(
            &["lsf", "--max-depth", "1", "--", &at.argument()?],
            "test connection",
            cancel,
        )
        .await
        .map(drop)
    }

    pub async fn mkdir(&self, dest: RemotePath, cancel: CancellationToken) -> Result<(), Error> {
        let argument = dest.item_argument()?;
        if self
            .operation(
                "operations/mkdir",
                json!({ "fs": format!("{}:", dest.remote), "remote": dest.path }),
                &cancel,
            )
            .await?
            .is_some()
        {
            return Ok(());
        }
        self.output(&["mkdir", "--", &argument], "create folder", cancel)
            .await
            .map(drop)
    }

    pub async fn remove(
        &self,
        at: RemotePath,
        dir: bool,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        let argument = at.item_argument()?;
        let (command, operation) = if dir {
            ("purge", "operations/purge")
        } else {
            ("deletefile", "operations/deletefile")
        };
        if self
            .operation(
                operation,
                json!({ "fs": format!("{}:", at.remote), "remote": at.path }),
                &cancel,
            )
            .await?
            .is_some()
        {
            return Ok(());
        }
        self.output(&[command, "--", &argument], "delete cloud item", cancel)
            .await
            .map(drop)
    }

    pub async fn move_to(
        &self,
        from: RemotePath,
        to: RemotePath,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        self.output(
            &[
                "moveto",
                "--immutable",
                "--",
                &from.item_argument()?,
                &to.item_argument()?,
            ],
            "move cloud item",
            cancel,
        )
        .await
        .map(drop)
    }

    pub async fn copy_to(
        &self,
        from: RemotePath,
        to: RemotePath,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        self.output(
            &[
                "copyto",
                "--immutable",
                "--",
                &from.item_argument()?,
                &to.item_argument()?,
            ],
            "copy cloud item",
            cancel,
        )
        .await
        .map(drop)
    }

    pub async fn public_link(
        &self,
        at: RemotePath,
        cancel: CancellationToken,
    ) -> Result<Url, Error> {
        let output = self
            .output(
                &["link", "--", &at.item_argument()?],
                "create public link",
                cancel,
            )
            .await?;
        let link = std::str::from_utf8(&output).map_err(|_| Error::Output("create public link"))?;
        let url = Url::parse(link.trim()).map_err(|_| Error::Output("create public link"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::Output("create public link"));
        }
        Ok(url)
    }

    pub async fn about(&self, remote: String, cancel: CancellationToken) -> Result<Value, Error> {
        let at = RemotePath::new(remote, String::new())?;
        self.metric("about", at, cancel).await
    }

    pub async fn size(&self, at: RemotePath, cancel: CancellationToken) -> Result<Value, Error> {
        self.metric("size", at, cancel).await
    }

    async fn metric(
        &self,
        what: &'static str,
        at: RemotePath,
        cancel: CancellationToken,
    ) -> Result<Value, Error> {
        let argument = at.argument()?;
        let operation = if what == "about" {
            "operations/about"
        } else {
            "operations/size"
        };
        if let Some(value) = self
            .operation(operation, json!({ "fs": &argument }), &cancel)
            .await?
        {
            return Ok(value);
        }
        let data = self
            .output(&[what, "--json", "--", &argument], what, cancel)
            .await?;
        serde_json::from_slice(&data).map_err(|_| Error::Output(what))
    }

    async fn operation(
        &self,
        endpoint: &'static str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Option<Value>, Error> {
        let daemon = match Daemon::start(self, cancel.child_token()).await {
            Ok(daemon) => daemon,
            Err(Error::Loopback | Error::Unsupported) => return Ok(None),
            Err(error) => return Err(error),
        };
        match daemon
            .call(
                endpoint,
                params,
                cancel.child_token(),
                process::QUERY_TIMEOUT,
            )
            .await
        {
            Ok(value) => Ok(Some(value)),
            Err(Error::Unsupported) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn upload(
        &self,
        local: PathBuf,
        dest: RemotePath,
        cancel: CancellationToken,
        mut report: impl FnMut(Stats) + Send + 'static,
    ) -> Result<(), Error> {
        if !local.is_absolute() {
            return Err(Error::InvalidPath);
        }
        let mut cmd = self.command();
        cmd.args([
            "copyto",
            "--immutable",
            "--stats",
            "500ms",
            "--stats-log-level",
            "NOTICE",
            "--",
        ])
        .arg(local)
        .arg(dest.item_argument()?);
        background(move || {
            process::run(
                cmd,
                None,
                "upload",
                TRANSFER_TIMEOUT,
                &cancel,
                |pipe| {
                    std::io::copy(&mut pipe.take(1024 * 1024), &mut std::io::sink())?;
                    Ok(())
                },
                |logs| {
                    if let Some(stats) = latest_stats(logs) {
                        report(stats);
                    }
                },
            )
        })
        .await
    }

    pub async fn serve(&self, file: RemotePath, cancel: CancellationToken) -> Result<Serve, Error> {
        let parent = file.parent().ok_or(Error::InvalidPath)?;
        let mut cmd = self.command();
        let token = process::token()?;
        cmd.args([
            "serve",
            "http",
            "--addr",
            "127.0.0.1:0",
            "--read-only",
            "--",
            &parent.argument()?,
        ])
        .env("RCLONE_USER", "orbit")
        .env("RCLONE_PASS", &token);
        let (process, mut url) =
            start_listener(cmd, "HTTP Server started on ", cancel.child_token()).await?;
        if loopback_client()?
            .get(url.clone())
            .send()
            .await
            .map_err(|_| Error::Loopback)?
            .status()
            != reqwest::StatusCode::UNAUTHORIZED
        {
            return Err(Error::Loopback);
        }
        url.path_segments_mut()
            .map_err(|_| Error::Loopback)?
            .pop_if_empty()
            .push(file.name());
        Ok(Serve {
            _process: process,
            url,
            headers: auth(&token)?,
        })
    }
}

pub struct ConfigSession {
    real: Client,
    name: String,
    provider: String,
    editing: bool,
    original: Option<Options>,
    client: Daemon,
    _temp: tempfile::TempDir,
}

impl ConfigSession {
    pub async fn step(
        &self,
        mut fields: Options,
        answer: Option<(String, String)>,
        cancel: CancellationToken,
    ) -> Result<ConfigStep, Error> {
        fields.insert("config_auth_no_browser".into(), "true".into());
        let mut options = json!({ "nonInteractive": true, "obscure": true });
        if let Some((state, result)) = answer {
            options["continue"] = Value::Bool(true);
            options["state"] = Value::String(state);
            options["result"] = Value::String(result);
        }
        let params = json!({
            "name": self.name, "type": self.provider, "parameters": fields, "opt": options,
        });
        let action = if self.editing {
            "config/update"
        } else {
            "config/create"
        };
        self.client
            .call(action, params, cancel, Duration::from_secs(10 * 60))
            .await
    }

    pub async fn oauth_url(&self, cancel: CancellationToken) -> Result<Option<Url>, Error> {
        let value: Value = self
            .client
            .call(
                "config/oauthstatus",
                json!({}),
                cancel,
                process::QUERY_TIMEOUT,
            )
            .await?;
        Ok(value
            .get("authUrl")
            .and_then(Value::as_str)
            .and_then(|text| Url::parse(text).ok())
            .filter(|url| {
                url.scheme() == "http"
                    && url.host_str() == Some("127.0.0.1")
                    && url.path() == "/auth"
                    && url.username().is_empty()
                    && url.password().is_none()
            }))
    }

    pub async fn save(&self, cancel: CancellationToken) -> Result<(), Error> {
        let current = self.real.config(cancel.child_token()).await?;
        if current.get(&self.name) != self.original.as_ref() {
            return Err(Error::ConfigChanged);
        }
        let saved: Value = self
            .client
            .call(
                "config/get",
                json!({ "name": self.name }),
                cancel.child_token(),
                process::QUERY_TIMEOUT,
            )
            .await?;
        let mut fields: Options =
            serde_json::from_value(saved).map_err(|_| Error::Output("read configured remote"))?;
        if fields.remove("type").as_deref() != Some(&self.provider) {
            return Err(Error::Output("read configured remote"));
        }
        let real = Daemon::start(&self.real, cancel.child_token()).await?;
        let params = json!({
            "name": self.name, "type": self.provider, "parameters": fields,
            "opt": { "nonInteractive": true, "noObscure": true },
        });
        let action = if self.editing {
            "config/update"
        } else {
            "config/create"
        };
        let _: ConfigStep = real
            .call(action, params, cancel, process::QUERY_TIMEOUT)
            .await?;
        Ok(())
    }
}

pub struct Serve {
    _process: process::Process,
    pub url: Url,
    pub headers: HeaderMap,
}

struct Daemon {
    _process: process::Process,
    addr: Url,
    auth: HeaderMap,
    client: reqwest::Client,
}

impl Daemon {
    async fn start(cfg: &Client, cancel: CancellationToken) -> Result<Self, Error> {
        let mut cmd = cfg.command();
        let token = process::token()?;
        cmd.args([
            "rcd",
            "--rc-addr",
            "127.0.0.1:0",
            "--rc-no-auth=false",
            "--rc-serve=false",
            "--rc-web-gui=false",
        ])
        .env("RCLONE_RC_USER", "orbit")
        .env("RCLONE_RC_PASS", &token);
        let (process, addr) =
            start_listener(cmd, "Serving remote control on ", cancel.child_token()).await?;
        let client = loopback_client()?;
        let checked = addr.join("rc/noopauth").map_err(|_| Error::Loopback)?;
        let verified = async {
            let status = client
                .post(checked.clone())
                .send()
                .await
                .map_err(|_| Error::Loopback)?
                .status();
            if status != reqwest::StatusCode::UNAUTHORIZED {
                return Err(Error::Loopback);
            }
            client
                .post(checked)
                .headers(auth(&token)?)
                .send()
                .await
                .map_err(|_| Error::Loopback)?
                .error_for_status()
                .map_err(|_| Error::Loopback)?;
            Ok(())
        };
        tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            result = tokio::time::timeout(process::QUERY_TIMEOUT, verified) => result.map_err(|_| Error::Timeout)??,
        }
        Ok(Self {
            _process: process,
            addr,
            auth: auth(&token)?,
            client,
        })
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        action: &'static str,
        input: Value,
        cancel: CancellationToken,
        timeout: Duration,
    ) -> Result<T, Error> {
        let address = self.addr.join(action).map_err(|_| Error::Loopback)?;
        let body = serde_json::to_vec(&input).map_err(|_| Error::Output(action))?;
        let request = async {
            let mut response = self
                .client
                .post(address)
                .headers(self.auth.clone())
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
                .map_err(|_| Error::Loopback)?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(Error::Unsupported);
            }
            if !response.status().is_success() {
                return Err(Error::Command(action));
            }
            let mut data = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| Error::Output(action))? {
                if data.len().saturating_add(chunk.len()) > 32 * 1024 * 1024 {
                    return Err(Error::Output(action));
                }
                data.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&data).map_err(|_| Error::Output(action))
        };
        tokio::select! {
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = tokio::time::timeout(timeout, request) => result.map_err(|_| Error::Timeout)?,
        }
    }
}

async fn start_listener(
    cmd: std::process::Command,
    prefix: &'static str,
    cancel: CancellationToken,
) -> Result<(process::Process, Url), Error> {
    background(move || {
        process::check_cancel(&cancel)?;
        let mut process = process::Process::spawn(cmd, None)?;
        let address = process.endpoint(prefix, &cancel)?;
        Ok((process, address))
    })
    .await
}

async fn background<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| Error::Start)?
}

fn loopback_client() -> Result<reqwest::Client, Error> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| Error::Loopback)
}

fn auth(token: &str) -> Result<HeaderMap, Error> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("orbit:{token}"));
    let mut header =
        HeaderValue::from_str(&format!("Basic {encoded}")).map_err(|_| Error::Loopback)?;
    header.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, header);
    Ok(headers)
}

fn latest_stats(logs: &str) -> Option<Stats> {
    logs.lines().rev().find_map(|line| {
        let entry: Value = serde_json::from_str(line).ok()?;
        serde_json::from_value(entry.get("stats")?.clone()).ok()
    })
}

fn parse_listing(
    reader: impl BufRead,
    on_entry: &mut impl FnMut(Entry) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut started = false;
    let mut ended = false;
    for line in reader.lines() {
        let line = line?;
        match line.trim() {
            "[" if !started => started = true,
            "]" if started && !ended => ended = true,
            "" => {}
            row if started && !ended => {
                let row = row.strip_suffix(',').unwrap_or(row);
                let entry =
                    serde_json::from_str(row).map_err(|_| Error::Output("list directory"))?;
                on_entry(entry)?;
            }
            _ => return Err(Error::Output("list directory")),
        }
    }
    if !ended {
        return Err(Error::Output("list directory"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_output_streams_both_kinds_and_rejects_a_truncated_array() {
        let row = r#"{"Path":"é.txt","Name":"é.txt","Size":3,"ModTime":"2026-01-01T00:00:00Z","IsDir":false,"MimeType":"text/plain"}"#;
        let dir = r#"{"Path":"photos","Name":"photos","Size":-1,"ModTime":"","IsDir":true}"#;
        let json = format!("[\n{row},\n{dir}\n]\n");
        let mut entries = Vec::new();
        parse_listing(json.as_bytes(), &mut |entry| {
            entries.push(entry);
            Ok(())
        })
        .unwrap();
        assert_eq!(entries[0].mime_type, "text/plain");
        assert!(entries[1].is_dir);
        assert!(parse_listing(&json.as_bytes()[..json.len() - 2], &mut |_| Ok(())).is_err());
    }

    #[test]
    fn validates_remote_paths_and_keeps_progress_free_of_log_messages() {
        let at = RemotePath::new("photos".into(), "여행".into()).unwrap();
        for bad in ["../secret", "a/../../secret", "/absolute", "a\\b", "a//b"] {
            assert!(at.child(bad).is_err());
        }
        assert!(RemotePath::new(":s3".into(), "".into()).is_err());
        let stats = latest_stats(
            r#"{"msg":"secret","stats":{"bytes":16,"totalBytes":64,"speed":2.0,"eta":24}}"#,
        )
        .unwrap();
        assert_eq!(
            (stats.bytes, stats.total_bytes, stats.eta),
            (16, 64, Some(24.0))
        );
    }
}
