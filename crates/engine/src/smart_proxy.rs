//! A separate proxy pool for each download. A failed endpoint is never
//! replaced by a direct connection. No global or browser settings are changed.
use crate::{Error, NetKind, Options, Proxy};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::BuildHasher,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use url::Url;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub list: String,
    pub random: bool,
    pub refresh_minutes: u64,
    pub ban_seconds: u64,
    pub timeout_seconds: u64,
    pub reset: bool,
    pub force: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            list: String::new(),
            random: true,
            refresh_minutes: 60,
            ban_seconds: 300,
            timeout_seconds: 5,
            reset: false,
            force: true,
        }
    }
}

fn problem(msg: impl Into<String>) -> Error {
    Error::Net {
        kind: NetKind::Connect,
        cause: msg.into(),
    }
}

fn decode(value: &str) -> Option<String> {
    use base64::engine::general_purpose::*;
    let bytes = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .into_iter()
        .find_map(|codec| codec.decode(value).ok())?;
    String::from_utf8(bytes)
        .ok()
        .filter(|s| !s.chars().any(char::is_control))
}

/// Bare host:port is HTTP. A leading * denotes SOCKS5 with remote DNS.
pub fn parse(value: &str) -> Option<Proxy> {
    let value = value.trim();
    let (address, login) = match value.split_once('@') {
        Some((address, auth)) => {
            let (u, p) = auth.split_once(':')?;
            let user = decode(u)?;
            if user.is_empty() || user.contains(':') {
                return None;
            }
            (address, Some((user, decode(p)?)))
        }
        None => (value, None),
    };
    let (scheme, authority) = if let Some(v) = address.strip_prefix('*') {
        ("socks5h", v)
    } else {
        address.split_once("://").unwrap_or(("http", address))
    };
    if !matches!(scheme, "http" | "https" | "socks4" | "socks5" | "socks5h")
        || authority.contains(['@', '/', '?', '#', '\\'])
        || authority.chars().any(char::is_whitespace)
    {
        return None;
    }
    let (host, port) = authority.rsplit_once(':')?;
    let host = url::Host::parse(host).ok()?;
    let port = port.parse::<u16>().ok().filter(|p| *p > 0)?;
    Some(Proxy::Manual {
        url: format!("{scheme}://{host}:{port}"),
        login,
        http: true,
        https: true,
    })
}

#[derive(Clone)]
pub struct Pool(Arc<Inner>);
impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Smart Proxy")
    }
}
struct Inner {
    config: Config,
    local: Vec<Proxy>,
    sources: Vec<Url>,
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    entries: Vec<Proxy>,
    refreshed: Option<Instant>,
    bans: HashMap<String, Instant>,
    cursor: usize,
    current: Option<usize>,
    switched: bool,
}

const MAX: usize = 10000;
pub(crate) const MAX_SWITCHES: u32 = 24;
fn key(p: &Proxy) -> &str {
    match p {
        Proxy::Manual { url, .. } => url,
        _ => "",
    }
}

impl Pool {
    pub fn new(config: Config) -> Result<Self, String> {
        if config.list.len() > 1024 * 1024
            || !(1..=300).contains(&config.timeout_seconds)
            || config.refresh_minutes > 10080
            || config.ban_seconds > 604800
        {
            return Err("Check proxy list size and timer values".into());
        }
        let mut sources = Vec::new();
        let mut local = Vec::new();
        for (i, line) in config.list.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let bad = || format!("Invalid proxy on line {}", i + 1);
            if let Some(link) = line.strip_prefix('#') {
                let u = Url::parse(link.trim()).map_err(|_| bad())?;
                if !matches!(u.scheme(), "http" | "https")
                    || u.host().is_none()
                    || !u.username().is_empty()
                    || u.password().is_some()
                {
                    return Err(bad());
                }
                sources.push(u);
            } else {
                local.push(parse(line).ok_or_else(bad)?);
            }
            if local.len() > MAX || sources.len() > 8 {
                return Err("Too many proxies or list URLs".into());
            }
        }
        if local.is_empty() && sources.is_empty() {
            return Err("Enter a proxy or #list URL".into());
        }
        Ok(Self(Arc::new(Inner {
            config,
            local,
            sources,
            state: Mutex::new(State::default()),
        })))
    }
    pub fn config(&self) -> &Config {
        &self.0.config
    }

    async fn entries(&self, state: &mut State) -> Result<(), Error> {
        let config = self.config();
        if let Some(last) = state.refreshed
            && (self.0.sources.is_empty()
                || config.refresh_minutes == 0
                || last.elapsed() < Duration::from_secs(config.refresh_minutes * 60))
        {
            return Ok(());
        }
        let mut entries = self.0.local.clone();
        if !self.0.sources.is_empty() {
            // Isolated list fetch. Never forward the download's credentials or recursively
            // follow instructions in an external list.
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(config.timeout_seconds))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| problem("Could not initialize proxy list retrieval"))?;
            for url in &self.0.sources {
                let Ok(mut response) = client.get(url.clone()).send().await else {
                    continue;
                };
                if !response.status().is_success() {
                    continue;
                }
                let mut data = Vec::new();
                loop {
                    match response.chunk().await {
                        Ok(Some(c)) if data.len() + c.len() <= 1024 * 1024 => {
                            data.extend_from_slice(&c)
                        }
                        Ok(None) => break,
                        _ => {
                            data.clear();
                            break;
                        }
                    }
                }
                if let Ok(text) = std::str::from_utf8(&data) {
                    let available = MAX.saturating_sub(entries.len());
                    entries.extend(
                        text.trim_start_matches('\u{feff}')
                            .lines()
                            .filter_map(parse)
                            .take(available),
                    );
                }
            }
        }
        if entries.is_empty() {
            if state.entries.is_empty() {
                return Err(problem("Proxy list unavailable or empty"));
            }
        } else {
            let mut seen = std::collections::HashSet::new();
            entries.retain(|p| seen.insert(key(p).to_owned()));
            state.entries = entries;
            state.current = None;
        }
        state.refreshed = Some(Instant::now());
        Ok(())
    }

    pub(crate) async fn select(&self, opts: &mut Options) -> Result<(), Error> {
        let mut state = self.0.state.lock().await;
        if !self.config().force && !state.switched {
            return Ok(());
        }
        self.entries(&mut state).await?;
        let cfg = self.config();
        state.bans.retain(|_, time| {
            cfg.ban_seconds == 0 || time.elapsed() < Duration::from_secs(cfg.ban_seconds)
        });
        let n = state.entries.len();
        let start = if cfg.random {
            std::collections::hash_map::RandomState::new().hash_one(state.cursor) as usize % n
        } else {
            state.cursor % n
        };
        let index = state
            .current
            .or_else(|| {
                (0..n)
                    .map(|i| (start + i) % n)
                    .find(|i| !state.bans.contains_key(key(&state.entries[*i])))
            })
            .ok_or_else(|| problem("No working proxies left for this download"))?;
        state.current = Some(index);
        state.cursor = index + 1;
        opts.proxy = state.entries[index].clone();
        opts.connect_timeout = Duration::from_secs(cfg.timeout_seconds);
        opts.read_timeout = Duration::from_secs(cfg.timeout_seconds);
        Ok(())
    }

    pub(crate) async fn failed(&self, proxy: &Proxy, error: &Error) -> bool {
        let retry = match error {
            Error::Http(e) => {
                e.is_connect()
                    || e.is_timeout()
                    || e.is_body()
                    || e.is_request()
                    || e.status()
                        .is_some_and(|s| matches!(s.as_u16(), 407 | 429 | 502 | 503 | 504 | 509))
            }
            Error::Net { kind, .. } => *kind != NetKind::Tls,
            Error::Status(code) => matches!(code.as_u16(), 407 | 429 | 502 | 503 | 504 | 509),
            Error::Mega(message) => {
                message.contains("transfer quota") || message.contains("MEGA is busy")
            }
            Error::ShortBody | Error::SlowConnection => true,
            _ => false,
        };
        if !retry {
            return false;
        }
        let mut state = self.0.state.lock().await;
        state.switched = true;
        let url = key(proxy);
        if !url.is_empty() {
            state.bans.insert(url.to_owned(), Instant::now());
            if state
                .current
                .is_some_and(|i| state.entries.get(i).is_some_and(|p| key(p) == url))
            {
                state.current = None;
            }
        }
        let cfg = self.config();
        state.bans.retain(|_, time| {
            cfg.ban_seconds == 0 || time.elapsed() < Duration::from_secs(cfg.ban_seconds)
        });
        let refresh_due = !self.0.sources.is_empty()
            && cfg.refresh_minutes > 0
            && state
                .refreshed
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(cfg.refresh_minutes * 60));
        refresh_due
            || state.entries.is_empty()
            || state
                .entries
                .iter()
                .any(|p| !state.bans.contains_key(key(p)))
    }
    pub(crate) async fn completed(&self, proxy: &Proxy) {
        if self.config().reset {
            let mut state = self.0.state.lock().await;
            if state
                .current
                .is_some_and(|i| key(&state.entries[i]) == key(proxy))
            {
                state.current = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn list_formats_and_redaction() {
        assert_eq!(
            parse("*localhost:1080@dGVzdA==:cGFzcw=="),
            Some(Proxy::Manual {
                url: "socks5h://localhost:1080".into(),
                login: Some(("test".into(), "pass".into())),
                http: true,
                https: true
            })
        );
        assert_eq!(key(&parse("[::1]:80").unwrap()), "http://[::1]:80");
        for bad in [
            "bad",
            "host:0",
            "host:80@a:b",
            "#file:///secrets",
            "http://a:b@host:80",
            "host:444/",
        ] {
            let err = Pool::new(Config {
                list: bad.into(),
                ..Default::default()
            })
            .unwrap_err();
            assert_eq!(err, "Invalid proxy on line 1");
        }
    }

    #[tokio::test]
    async fn independent_bans_and_rotation() {
        let config = Config {
            list: "one:81\ntwo:82".into(),
            random: false,
            reset: true,
            force: false,
            ban_seconds: 0,
            ..Default::default()
        };
        let a = Pool::new(config.clone()).unwrap();
        let b = Pool::new(config).unwrap();
        let mut opts = Options::default();
        a.select(&mut opts).await.unwrap();
        assert_eq!(opts.proxy, Proxy::None);
        assert!(
            a.failed(&opts.proxy, &Error::Mega("transfer quota".into()))
                .await
        );
        a.select(&mut opts).await.unwrap();
        assert_eq!(key(&opts.proxy), "http://one:81");
        a.completed(&opts.proxy).await;
        a.select(&mut opts).await.unwrap();
        assert_eq!(key(&opts.proxy), "http://two:82");
        assert!(a.failed(&opts.proxy, &Error::ShortBody).await);
        a.select(&mut opts).await.unwrap();
        assert_eq!(key(&opts.proxy), "http://one:81");
        assert!(!a.failed(&opts.proxy, &Error::ShortBody).await);
        assert!(a.select(&mut opts).await.is_err());
        let mut other = Options::default();
        b.select(&mut other).await.unwrap();
        assert_eq!(other.proxy, Proxy::None);
    }

    #[tokio::test]
    async fn feed_and_authenticated_failover() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let failed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead = failed.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for i in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
                }
                let body = if i == 0 {
                    assert!(request.starts_with("GET /list "));
                    assert!(!request.to_lowercase().contains("authorization"));
                    format!("{dead}\n{address}@dGVzdA==:cGFzcw==")
                } else {
                    assert!(request.starts_with("GET http://orbit-fixture.invalid/file.bin "));
                    assert!(
                        request
                            .to_lowercase()
                            .contains("proxy-authorization: basic dgvzddpwyxnz")
                    );
                    "orbit".to_string()
                };
                stream.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        let bad = tokio::spawn(async move {
            let (mut stream, _) = failed.accept().await.unwrap();
            stream.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let pool = Pool::new(Config {
            list: format!("#http://{address}/list"),
            random: false,
            ..Default::default()
        })
        .unwrap();
        let opts = Options {
            smart_proxy: Some(pool),
            ..Default::default()
        };
        let url = Url::parse("http://orbit-fixture.invalid/file.bin").unwrap();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("file.bin");
        tokio::time::timeout(Duration::from_secs(15), async {
            assert_eq!(
                crate::probe(url.clone(), Default::default(), &opts)
                    .await
                    .unwrap()
                    .size,
                Some(5)
            );
            crate::fetch(url, &path, opts, |_, _| {}).await.unwrap();
            bad.await.unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"orbit");
    }

    #[tokio::test]
    async fn forced_proxy_never_falls_back_to_direct_when_proxies_fail() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let origin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin_listener.local_addr().unwrap();
        let direct_hits = Arc::new(AtomicUsize::new(0));
        let hits = direct_hits.clone();
        let origin = tokio::spawn(async move {
            while let Ok((mut stream, _)) = origin_listener.accept().await {
                hits.fetch_add(1, Ordering::SeqCst);
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\norbit",
                    )
                    .await;
            }
        });

        let bad_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad_addr = bad_listener.local_addr().unwrap();
        let bad_proxy = tokio::spawn(async move {
            while let Ok((mut stream, _)) = bad_listener.accept().await {
                let mut reader = BufReader::new(&mut stream);
                let mut req = String::new();
                while !req.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut req).await.unwrap_or(0) == 0 {
                        break;
                    }
                }
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            }
        });

        let url = Url::parse(&format!("http://{origin_addr}/file.bin")).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("file.bin");

        let pool = Pool::new(Config {
            list: bad_addr.to_string(),
            force: true,
            random: false,
            ..Default::default()
        })
        .unwrap();
        let opts = Options {
            smart_proxy: Some(pool),
            ..Default::default()
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            assert!(
                crate::probe(url.clone(), Default::default(), &opts)
                    .await
                    .is_err()
            );
            assert!(
                crate::fetch(url.clone(), &path, opts, |_, _| {})
                    .await
                    .is_err()
            );
        })
        .await
        .unwrap();
        assert_eq!(direct_hits.load(Ordering::SeqCst), 0);

        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);
        let dead_list_pool = Pool::new(Config {
            list: format!("#http://127.0.0.1:{closed_port}/list"),
            force: true,
            timeout_seconds: 1,
            ..Default::default()
        })
        .unwrap();
        let opts = Options {
            smart_proxy: Some(dead_list_pool),
            ..Default::default()
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            assert!(crate::fetch(url, &path, opts, |_, _| {}).await.is_err());
        })
        .await
        .unwrap();
        assert_eq!(direct_hits.load(Ordering::SeqCst), 0);

        origin.abort();
        bad_proxy.abort();
    }

    #[tokio::test]
    async fn non_forced_switches_from_direct_on_quota_error() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let origin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin_listener.local_addr().unwrap();
        let direct_hits = Arc::new(AtomicUsize::new(0));
        let hits = direct_hits.clone();
        let origin = tokio::spawn(async move {
            while let Ok((stream, _)) = origin_listener.accept().await {
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    if stream.read_line(&mut request).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
                assert!(request.starts_with("GET /file.bin "));
                hits.fetch_add(1, Ordering::SeqCst);
                let _ = stream
                    .get_mut()
                    .write_all(
                        b"HTTP/1.1 509 Bandwidth Limit Exceeded\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            }
        });

        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let p_hits = proxy_hits.clone();
        let expected_prefix = format!("GET http://{origin_addr}/file.bin ");
        let proxy = tokio::spawn(async move {
            while let Ok((stream, _)) = proxy_listener.accept().await {
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    if stream.read_line(&mut request).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
                assert!(request.starts_with(&expected_prefix), "{request}");
                p_hits.fetch_add(1, Ordering::SeqCst);
                let _ = stream
                    .get_mut()
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 5\r\nConnection: close\r\n\r\norbit",
                    )
                    .await;
            }
        });

        let pool = Pool::new(Config {
            list: proxy_addr.to_string(),
            force: false,
            random: false,
            ..Default::default()
        })
        .unwrap();
        let opts = Options {
            smart_proxy: Some(pool),
            ..Default::default()
        };
        let url = Url::parse(&format!("http://{origin_addr}/file.bin")).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("file.bin");
        tokio::time::timeout(Duration::from_secs(10), async {
            crate::fetch(url, &path, opts, |_, _| {}).await.unwrap();
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"orbit");
        assert_eq!(direct_hits.load(Ordering::SeqCst), 1);
        assert!(proxy_hits.load(Ordering::SeqCst) >= 1);

        origin.abort();
        proxy.abort();
    }

    #[tokio::test]
    async fn expired_bans_allow_retry_and_rotation() {
        let pool = Pool::new(Config {
            list: "one:81".into(),
            ban_seconds: 1,
            force: true,
            random: false,
            ..Default::default()
        })
        .unwrap();
        let mut opts = Options::default();
        pool.select(&mut opts).await.unwrap();
        assert_eq!(key(&opts.proxy), "http://one:81");
        assert!(!pool.failed(&opts.proxy, &Error::ShortBody).await);
        assert!(pool.select(&mut opts).await.is_err());

        tokio::time::sleep(Duration::from_millis(1100)).await;
        pool.select(&mut opts).await.unwrap();
        assert_eq!(key(&opts.proxy), "http://one:81");
    }
}
