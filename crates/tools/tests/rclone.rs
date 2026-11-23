//! The test exe runs as a fake rclone when copied under the helper's name, on every platform.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use odm_tools::rclone::{self, CancellationToken, Client, Error, RemotePath, Source};

fn main() -> ExitCode {
    let exe = std::env::current_exe().unwrap();
    if exe.file_stem().and_then(|name| name.to_str()) == Some("mock-rclone") {
        return mock();
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        checks(&exe).await;
        if let Some(path) = std::env::var_os("ORBIT_TEST_RCLONE") {
            real(PathBuf::from(path)).await;
        }
    });
    ExitCode::SUCCESS
}

fn mock() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.last().is_some_and(|v| v == "version") {
        println!("rclone v1.76.0");
        return ExitCode::SUCCESS;
    }
    let Some(cfg) = args
        .iter()
        .position(|v| v == "--config")
        .and_then(|i| args.get(i + 1))
    else {
        return ExitCode::FAILURE;
    };
    let marker = Path::new(cfg).with_extension("invoked");
    let rc = args.iter().any(|v| v == "--use-json-log");
    if !rc || std::fs::File::create(marker).is_err() {
        return ExitCode::FAILURE;
    }
    if args.iter().any(|v| v == "dump") {
        println!("{{\"cloud\":{{\"type\":\"alias\",\"token\":\"example token\"}}}}");
    } else if args.iter().any(|v| v == "listremotes") {
        println!("cloud:\nenv:");
    } else if args.iter().any(|v| v == "lsjson") {
        println!("[");
        if args.last().is_some_and(|v| v == "cloud:wait") {
            std::thread::sleep(Duration::from_secs(30));
        }
        println!(
            r#"{{"Path":"A B.txt","Name":"A B.txt","Size":17,"ModTime":"2026-01-01T00:00:00Z","IsDir":false,"MimeType":"text/plain"}}"#
        );
        println!("]");
    } else {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn checks(exe: &Path) {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp
        .path()
        .join(format!("mock-rclone{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(exe, &bin).unwrap();
    let config = tmp.path().join("custom cloud profile.conf");
    let cancel = CancellationToken::new();
    let binary = rclone::discover(
        Some(bin.clone()),
        tmp.path().join("helpers"),
        cancel.child_token(),
    )
    .await
    .unwrap();
    assert_eq!((&binary.path, binary.source), (&bin, Source::Chosen));
    assert_eq!(binary.version, "v1.76.0");

    let client = Client::new(&binary, Some(config.clone()), cancel.child_token())
        .await
        .unwrap();
    let remotes = client.remotes(cancel.child_token()).await.unwrap();
    assert_eq!(remotes[0].provider.as_deref(), Some("alias"));
    assert_eq!(remotes[1].provider, None);
    let (tx, rx) = std::sync::mpsc::channel();
    let at = RemotePath::new("cloud".into(), "".into()).unwrap();
    client
        .list(at, false, cancel.child_token(), move |entry| {
            tx.send(entry).unwrap();
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(rx.recv().unwrap().name, "A B.txt");
    assert!(config.with_extension("invoked").exists());

    let running = CancellationToken::new();
    let stop = running.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        stop.cancel();
    });
    let result = tokio::time::timeout(
        Duration::from_secs(4),
        client.list(
            RemotePath::new("cloud".into(), "wait".into()).unwrap(),
            false,
            running,
            |_| Ok(()),
        ),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
}

async fn real(exe: PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("cloud-data");
    let name = "file # with spaces é.txt";
    std::fs::create_dir(&folder).unwrap();
    let bytes = vec![42_u8; 1024 * 1024];
    std::fs::File::create(folder.join(name))
        .unwrap()
        .write_all(&bytes)
        .unwrap();
    let config = tmp.path().join("config.conf");
    std::fs::write(
        &config,
        format!("[cloud]\ntype = alias\nremote = {}\n", folder.display()),
    )
    .unwrap();
    let cancel = CancellationToken::new();
    let binary = rclone::probe(exe, Source::Chosen, cancel.child_token())
        .await
        .unwrap();
    let client = Client::new(&binary, Some(config), cancel.child_token())
        .await
        .unwrap();
    assert!(
        client
            .providers(cancel.child_token())
            .await
            .unwrap()
            .iter()
            .any(|p| p.name == "alias")
    );
    let at = RemotePath::new("cloud".into(), name.into()).unwrap();
    let first = client
        .serve(at.clone(), cancel.child_token())
        .await
        .unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let unauthenticated = http.get(first.url.clone()).send().await.unwrap();
    assert_eq!(unauthenticated.status(), reqwest::StatusCode::UNAUTHORIZED);
    let answer = http
        .get(first.url.clone())
        .headers(first.headers.clone())
        .header("range", "bytes=4-7")
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(answer.bytes().await.unwrap().as_ref(), &[42; 4]);
    let old_url = first.url.clone();
    drop(first);
    assert!(http.get(old_url).send().await.is_err());
    let new = client
        .serve(at.clone(), cancel.child_token())
        .await
        .unwrap();
    assert_eq!(
        http.get(new.url.clone())
            .headers(new.headers.clone())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
    drop(new);

    // The actual native engine pauses the download and reopens it against a new rclone process.
    let dest = tmp.path().join("download.txt");
    let state_file = odm_engine::state::state_path(&dest);
    let identity = url::Url::parse("orbit-cloud://download/12").unwrap();
    let make_endpoint = |client: Client, source: RemotePath| {
        move |cancel| async move {
            let serve = client
                .serve(source, cancel)
                .await
                .map_err(|e| odm_engine::Error::Cloud(e.to_string()))?;
            Ok(odm_engine::download::LoopbackEndpoint {
                url: serve.url.clone(),
                headers: serve.headers.clone(),
                guard: serve,
            })
        }
    };
    let first = odm_engine::Download::managed_http(
        identity.clone(),
        odm_engine::Destination::File(dest.clone()),
        state_file.clone(),
        odm_engine::Options {
            max_connections: 1,
            speed_limit: Some(256 * 1024),
            ..Default::default()
        },
        0,
        make_endpoint(client.clone(), at.clone()),
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while first.snapshot().downloaded < 64 * 1024 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    first.cancel();
    assert!(matches!(
        first.wait().await,
        Err(odm_engine::Error::Cancelled)
    ));
    let saved = odm_engine::state::ResumeState::load(&state_file).unwrap();
    assert_eq!((&saved.url, &saved.final_url), (&identity, &identity));
    assert!((1..bytes.len() as u64).contains(&saved.downloaded()));
    let resumed = odm_engine::Download::managed_http(
        identity,
        odm_engine::Destination::File(dest.clone()),
        state_file,
        Default::default(),
        saved.downloaded(),
        make_endpoint(client.clone(), at),
    );
    resumed.wait().await.unwrap();
    assert_eq!(std::fs::read(dest).unwrap(), bytes);

    let session = client
        .begin_config("new alias".into(), "alias".into(), false, &cancel)
        .await
        .unwrap();
    let fields = [("remote".into(), folder.display().to_string())]
        .into_iter()
        .collect();
    let step = session
        .step(fields, None, cancel.child_token())
        .await
        .unwrap();
    assert!(step.option.is_none());
    assert!(
        client
            .remotes(cancel.child_token())
            .await
            .unwrap()
            .iter()
            .all(|r| r.name != "new alias")
    );
    session.save(cancel.child_token()).await.unwrap();
    client
        .rename_remote("new alias".into(), "renamed".into(), cancel.child_token())
        .await
        .unwrap();
    client
        .test_connection("renamed".into(), cancel.child_token())
        .await
        .unwrap();
    client
        .delete_remote("renamed".into(), cancel)
        .await
        .unwrap();
}
