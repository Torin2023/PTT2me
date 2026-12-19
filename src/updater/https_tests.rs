//! Exercises the production ureq path against an isolated HTTPS server.
use super::*;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer},
    ServerConfig, ServerConnection, StreamOwned,
};
use std::{
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener},
    process::Command,
    sync::{mpsc, Arc},
    thread,
    time::Instant,
};

const LIMIT: Duration = Duration::from_secs(6);

struct TestTls {
    server: Arc<ServerConfig>,
    roots: RootCerts,
}

fn openssl(dir: &Path, args: &[&str]) {
    let result = Command::new("/usr/bin/openssl")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run system openssl for ephemeral test certificates");
    assert!(
        result.status.success(),
        "cannot create test TLS identity: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn test_tls() -> TestTls {
    // Both keys are temporary. Nothing is added to the system trust store.
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::write(
        dir.join("ca.cnf"),
        "[req]\ndistinguished_name=dn\nprompt=no\nx509_extensions=ca\n[dn]\nCN=PTT2me test CA\n[ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("leaf.cnf"),
        "[server]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1\n",
    )
    .unwrap();
    openssl(
        dir,
        &[
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-sha256", "-config",
            "ca.cnf", "-keyout", "ca.key", "-out", "ca.pem",
        ],
    );
    openssl(
        dir,
        &[
            "req",
            "-new",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-subj",
            "/CN=PTT2me updater fixture",
            "-keyout",
            "leaf.key",
            "-out",
            "leaf.csr",
        ],
    );
    openssl(
        dir,
        &[
            "x509",
            "-req",
            "-in",
            "leaf.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-set_serial",
            "2",
            "-days",
            "1",
            "-sha256",
            "-extfile",
            "leaf.cnf",
            "-extensions",
            "server",
            "-outform",
            "DER",
            "-out",
            "leaf.der",
        ],
    );
    openssl(
        dir,
        &["x509", "-in", "ca.pem", "-outform", "DER", "-out", "ca.der"],
    );
    openssl(
        dir,
        &[
            "pkcs8",
            "-topk8",
            "-nocrypt",
            "-in",
            "leaf.key",
            "-outform",
            "DER",
            "-out",
            "leaf-key.der",
        ],
    );

    let cert = |file| CertificateDer::from(std::fs::read(dir.join(file)).unwrap());
    let roots =
        RootCerts::new_with_certs(&[
            ureq::tls::Certificate::from_der(cert("ca.der").as_ref()).to_owned()
        ]);
    let key = PrivateKeyDer::try_from(std::fs::read(dir.join("leaf-key.der")).unwrap()).unwrap();
    let server =
        ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert("leaf.der")], key)
            .unwrap();
    TestTls {
        server: Arc::new(server),
        roots,
    }
}

enum Reply {
    Wire(String),
    Stall {
        prefix: &'static str,
        release: mpsc::Receiver<()>,
    },
}

fn response(status: &str, headers: &str, body: &str) -> Reply {
    Reply::Wire(format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\n{headers}\r\n{body}"
    ))
}

fn serve(
    config: &Arc<ServerConfig>,
    replies: impl FnOnce(&str) -> Vec<Reply>,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let replies = replies(&origin);
    let config = config.clone();
    let worker = thread::spawn(move || {
        let mut paths = Vec::new();
        for reply in replies {
            let started = Instant::now();
            let tcp = loop {
                match listener.accept() {
                    Ok((tcp, _)) => break tcp,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        assert!(
                            started.elapsed() < LIMIT,
                            "fixture never received its request"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fixture accept: {error}"),
                }
            };
            tcp.set_nonblocking(false).unwrap();
            tcp.set_read_timeout(Some(LIMIT)).unwrap();
            tcp.set_write_timeout(Some(LIMIT)).unwrap();
            let conn = ServerConnection::new(config.clone()).unwrap();
            let mut stream = BufReader::new(StreamOwned::new(conn, tcp));
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            paths.push(line.split_ascii_whitespace().nth(1).unwrap().to_owned());
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            match reply {
                Reply::Wire(raw) => {
                    let mut tls = stream.into_inner();
                    tls.write_all(raw.as_bytes()).unwrap();
                    tls.conn.send_close_notify();
                    tls.flush().unwrap();
                }
                Reply::Stall { prefix, release } => {
                    let mut tls = stream.into_inner();
                    tls.write_all(prefix.as_bytes()).unwrap();
                    tls.flush().unwrap();
                    release.recv_timeout(LIMIT).unwrap();
                }
            }
        }
        paths
    });
    (origin, worker)
}

fn client(tls: &TestTls, read_timeout: Duration) -> HttpsUpdateFetch {
    HttpsUpdateFetch {
        agent: HttpsUpdateFetch::configured_agent(
            tls.roots.clone(),
            read_timeout,
            Duration::from_secs(UPDATE_OVERALL_TIMEOUT_SECONDS),
            false,
        ),
    }
}

#[test]
fn real_https_redirect_limits_and_failed_download_are_recoverable() {
    let tls = test_tls();
    let fetch = client(&tls, LIMIT);
    let plain = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    plain.set_nonblocking(true).unwrap();
    let insecure_target = format!("http://{}/never", plain.local_addr().unwrap());

    let (origin, server) = serve(&tls.server, |origin| {
        vec![
            response(
                "302 Found",
                &format!("Location: {origin}/final\r\nContent-Length: 0\r\n"),
                "",
            ),
            response("200 OK", "Content-Length: 2\r\n", "ok"),
            response(
                "302 Found",
                &format!("Location: {insecure_target}\r\nContent-Length: 0\r\n"),
                "",
            ),
            response(
                "200 OK",
                &format!("Content-Length: {}\r\n", MAX_UPDATE_MANIFEST_BYTES + 1),
                "",
            ),
            response("200 OK", "Content-Length: 4\r\n", "ab"),
            response("200 OK", "Content-Length: 4\r\n", "abcd"),
        ]
    });
    assert_eq!(
        fetch.fetch_manifest(&format!("{origin}/start")).unwrap(),
        b"ok"
    );
    assert_eq!(
        fetch.fetch_manifest(&insecure_target),
        Err(UpdateFailure::InsecureTransport)
    );
    assert_eq!(
        fetch.fetch_manifest(&format!("{origin}/downgrade")),
        Err(UpdateFailure::InsecureTransport),
    );
    assert_eq!(
        plain.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        fetch
            .fetch_manifest(&format!("{origin}/too-large"))
            .unwrap_err(),
        UpdateFailure::ManifestTooLarge
    );

    let mut artifact = ArtifactDescriptor {
        url: format!("{origin}/interrupted"),
        size: 4,
        sha256: String::new(),
    };
    let mut short = fetch.fetch_artifact(&artifact).unwrap();
    let mut bytes = Vec::new();
    let read = short.reader.read_to_end(&mut bytes);
    assert!(read.is_err() || bytes.len() < artifact.size as usize);
    drop(short);

    artifact.url = format!("{origin}/retry");
    let mut complete = fetch.fetch_artifact(&artifact).unwrap();
    bytes.clear();
    complete.reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"abcd");
    assert_eq!(
        server.join().unwrap(),
        [
            "/start",
            "/final",
            "/downgrade",
            "/too-large",
            "/interrupted",
            "/retry"
        ]
    );

    let (completed, received) = mpsc::channel();
    let (origin, stalled) = serve(&tls.server, |_| {
        vec![Reply::Stall {
            prefix: "",
            release: received,
        }]
    });
    let timed_out =
        client(&tls, Duration::from_secs(1)).fetch_manifest(&format!("{origin}/no-response"));
    completed.send(()).unwrap();
    assert_eq!(timed_out, Err(UpdateFailure::Network));
    assert_eq!(stalled.join().unwrap(), ["/no-response"]);
}

#[test]
fn real_https_keeps_redirect_and_body_deadlines_bounded() {
    let tls = test_tls();
    let fetch = client(&tls, LIMIT);
    let (origin, server) = serve(&tls.server, |origin| {
        (1..=UPDATE_MAX_REDIRECTS + 1)
            .map(|next| {
                response(
                    "302 Found",
                    &format!("Location: {origin}/{next}\r\nContent-Length: 0\r\n"),
                    "",
                )
            })
            .collect()
    });
    assert_eq!(
        fetch.fetch_manifest(&format!("{origin}/0")),
        Err(UpdateFailure::Network),
    );
    assert_eq!(
        server.join().unwrap(),
        (0..=UPDATE_MAX_REDIRECTS)
            .map(|index| format!("/{index}"))
            .collect::<Vec<_>>(),
    );

    let (completed, received) = mpsc::channel();
    let (origin, server) = serve(&tls.server, |_| {
        vec![Reply::Stall {
            prefix: "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nab",
            release: received,
        }]
    });
    let fetch = HttpsUpdateFetch {
        agent: HttpsUpdateFetch::configured_agent(
            tls.roots.clone(),
            LIMIT,
            Duration::from_secs(2),
            false,
        ),
    };
    let started = Instant::now();
    let result = fetch.fetch_manifest(&format!("{origin}/stalled-body"));
    completed.send(()).unwrap();
    assert_eq!(result, Err(UpdateFailure::Network));
    assert!(started.elapsed() < LIMIT);
    assert_eq!(server.join().unwrap(), ["/stalled-body"]);
}

#[test]
fn fetched_artifact_is_verified_before_cache_and_can_retry_after_failure() {
    let tls = test_tls();
    let cache = tempfile::tempdir().unwrap();
    let fetch = client(&tls, LIMIT);
    let worker = ArtifactWorker::new(
        fetch,
        FileUpdateStorage::new(cache.path().to_owned()),
        MacOsQuarantineChecker,
    );
    let release = super::tests::verified_release();
    let mut artifact = release.application_update.clone();
    let body = "verified PTT2me update dmg fixture";
    assert_eq!(body.len() as u64, artifact.size);
    let headers = format!("Content-Length: {}\r\n", artifact.size);
    let bad_body = "x".repeat(body.len());
    let (origin, server) = serve(&tls.server, |_| {
        vec![
            response("200 OK", &headers, "short"),
            response("200 OK", &headers, &bad_body),
            response("200 OK", &headers, body),
        ]
    });

    // Substitute only the URL after checking the synthetic signed manifest.
    // Its size/digest stay as verified; the production URL policy is unmodified.
    artifact.url = format!("{origin}/short");
    assert!(worker
        .download(&release, ArtifactKind::Update, &artifact)
        .is_err());
    assert!(std::fs::read_dir(cache.path()).unwrap().next().is_none());

    artifact.url = format!("{origin}/wrong-digest");
    assert_eq!(
        worker.download(&release, ArtifactKind::Update, &artifact),
        Err(UpdateFailure::DigestMismatch)
    );
    assert!(std::fs::read_dir(cache.path()).unwrap().next().is_none());

    artifact.url = format!("{origin}/good");
    let verified = worker
        .download(&release, ArtifactKind::Update, &artifact)
        .unwrap();
    assert_eq!(std::fs::read(verified.path()).unwrap(), body.as_bytes());
    assert_eq!(server.join().unwrap(), ["/short", "/wrong-digest", "/good"]);
    let reused = worker
        .download(&release, ArtifactKind::Update, &artifact)
        .unwrap();
    assert_eq!(verified.path(), reused.path());
}
