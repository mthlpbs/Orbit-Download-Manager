use std::sync::Arc;
use std::time::Duration;

use odm_engine::{Destination, Download, Options, Request};
use reqwest::header::HeaderMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

#[tokio::test]
async fn preview_mode_links_playable_file_and_completes_while_open() {
    let size = 6 * 1024 * 1024usize;
    let payload: Vec<u8> = (0..size).map(|i| ((i * 31 + 17) & 0xff) as u8).collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let data = Arc::new(payload.clone());

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let data = data.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let is_head = req.starts_with("HEAD ");
                let range_hdr = req.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("range").then(|| v.trim())
                });
                let (status, start, end) = if let Some(r) = range_hdr
                    && let Some(spec) = r.strip_prefix("bytes=")
                {
                    let (s, e) = spec.split_once('-').unwrap_or(("0", ""));
                    let start: usize = s.parse().unwrap_or(0);
                    let end: usize = e.parse().unwrap_or(data.len() - 1).min(data.len() - 1);
                    ("206 Partial Content", start, end)
                } else {
                    ("200 OK", 0, data.len() - 1)
                };
                let slice = &data[start..=end];
                let range_line = if status.starts_with("206") {
                    format!("Content-Range: bytes {start}-{end}/{}\r\n", data.len())
                } else {
                    String::new()
                };
                let hdr = format!(
                    "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\n{range_line}Content-Length: {}\r\nContent-Type: video/mp4\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                if !is_head {
                    for chunk in slice.chunks(64 * 1024) {
                        if sock.write_all(chunk).await.is_err() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("sample.mp4");
    let url = Url::parse(&format!("http://{addr}/sample.mp4")).unwrap();
    let opts = Options {
        preview_mode: true,
        max_connections: 4,
        ..Options::default()
    };
    let dl = Download::start(
        Request {
            url,
            headers: HeaderMap::new(),
            dest: Destination::File(dest.clone()),
        },
        opts,
    );

    let mut held_reader = None;
    for _ in 0..200 {
        if dl.is_preview_ready() {
            let preview_path = dl.prepare_preview_file().unwrap();
            assert_eq!(preview_path, dest);
            // Hold the playable file open just like VLC / Windows Media Player would.
            held_reader = Some(std::fs::File::open(&preview_path).unwrap());
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        held_reader.is_some(),
        "expected video preview to become ready during download"
    );

    let outcome = dl.wait().await.unwrap();
    drop(held_reader);
    assert_eq!(outcome.path, dest);
    assert_eq!(outcome.size, size as u64);
    assert_eq!(std::fs::read(&dest).unwrap(), payload);
}
