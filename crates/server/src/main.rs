//! web-terminal: serves the built frontend (dist/) on this machine.
//!
//! The frontend is just static files, so any web server works; this one
//! exists so the UI is a single command away. On localhost it serves plain
//! http (browsers treat http://127.0.0.1 as secure); on any other address
//! it serves https with a self-signed certificate unless told otherwise.

use std::net::SocketAddr;
use std::path::PathBuf;

use axum::Router;
use tower_http::services::ServeDir;

/// The release version, from the VERSION file at the top of the repository.
const VERSION: &str = include_str!("../../../VERSION");

const USAGE: &str = "\
web-terminal: serve the web-terminal frontend

USAGE:
    web-terminal [OPTIONS]

OPTIONS:
    -l, --listen <ADDR>     [default: 127.0.0.1:8080]
    -d, --dir <DIR>         The built frontend [default: ./dist or next to this program]
        --tls               Serve https even on localhost
        --no-tls            Serve plain http even on a network address
        --tls-cert <PEM>    Use this certificate chain and ...
        --tls-key <PEM>     ... this key instead of a self-signed certificate
        --tls-name <NAME>   Extra host name or IP for the self-signed certificate
    -h, --help              Show this help
    -V, --version           Show version
";

#[tokio::main]
async fn main() {
    let mut listen: SocketAddr = ([127, 0, 0, 1], 8080).into();
    let mut dir: Option<PathBuf> = None;
    let mut want_tls: Option<bool> = None;
    let (mut cert, mut key, mut names) = (None::<PathBuf>, None::<PathBuf>, Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tls" => want_tls = Some(true),
            "--no-tls" => want_tls = Some(false),
            "--tls-cert" => cert = args.next().map(PathBuf::from),
            "--tls-key" => key = args.next().map(PathBuf::from),
            "--tls-name" => names.extend(args.next()),
            "-l" | "--listen" => {
                let v = args.next().unwrap_or_default();
                listen = v.parse().unwrap_or_else(|_| {
                    eprintln!("error: bad listen address {v:?}");
                    std::process::exit(2);
                });
            }
            "-d" | "--dir" => dir = args.next().map(PathBuf::from),
            "-h" | "--help" => {
                print!("{USAGE}");
                return;
            }
            "-V" | "--version" => {
                println!("web-terminal {}", VERSION.trim());
                return;
            }
            other => {
                eprintln!("error: unknown option {other:?}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    // Default: ./dist, else dist/ next to the executable (or one level up).
    let dir = dir.unwrap_or_else(|| {
        let mut candidates = vec![PathBuf::from("dist")];
        if let Ok(exe) = std::env::current_exe() {
            for anc in exe.ancestors().skip(1).take(4) {
                candidates.push(anc.join("dist"));
            }
        }
        candidates
            .into_iter()
            .find(|p| p.join("index.html").is_file())
            .unwrap_or_else(|| PathBuf::from("dist"))
    });
    if !dir.join("index.html").is_file() {
        eprintln!(
            "error: {} has no index.html. Build the frontend first (./build.sh) or pass --dir.",
            dir.display()
        );
        std::process::exit(1);
    }

    let app = Router::new().fallback_service(ServeDir::new(&dir));
    let use_tls = want_tls.unwrap_or(cert.is_some() || !listen.ip().is_loopback());
    if !use_tls {
        let listener = match tokio::net::TcpListener::bind(listen).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("error: cannot listen on {listen}: {e}");
                std::process::exit(1);
            }
        };
        eprintln!("web-terminal {} on http://{listen}/  (serving {})", VERSION.trim(), dir.display());
        if !listen.ip().is_loopback() {
            eprintln!("warning: plain http on a network address; the page could be tampered with on the way");
        }
        if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(shutdown()).await {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    let _ = rustls::crypto::ring::default_provider().install_default();
    let config = match (cert, key) {
        (Some(cert), Some(key)) => axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await.map_err(|e| e.to_string()),
        (None, None) => {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/".into());
            let conf = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
            match tls::self_signed(&conf.join("web-terminal"), "ui", &names) {
                Ok(id) => {
                    eprintln!("TLS: self-signed certificate {} for {}", id.cert_path.display(), id.names.join(", "));
                    if !id.uncovered.is_empty() {
                        eprintln!(
                            "TLS: it doesn't cover {}; add --tls-name for an address people use, or delete it to make a new one",
                            id.uncovered.join(", ")
                        );
                    }
                    eprintln!("TLS certificate SHA-256: {}", id.fingerprint);
                    axum_server::tls_rustls::RustlsConfig::from_pem(id.cert_pem.into_bytes(), id.key_pem.into_bytes())
                        .await
                        .map_err(|e| e.to_string())
                }
                Err(e) => Err(e),
            }
        }
        _ => Err("--tls-cert and --tls-key must be given together".to_string()),
    };
    let config = config.unwrap_or_else(|e| {
        eprintln!("error: TLS: {e}");
        std::process::exit(1);
    });
    eprintln!("web-terminal {} on https://{listen}/  (serving {})", VERSION.trim(), dir.display());
    let handle = axum_server::Handle::new();
    let h = handle.clone();
    tokio::spawn(async move {
        shutdown().await;
        h.graceful_shutdown(Some(std::time::Duration::from_secs(2)));
    });
    if let Err(e) = axum_server::bind_rustls(listen, config).handle(handle).serve(app.into_make_service()).await {
        eprintln!("error: cannot serve on {listen}: {e}");
        std::process::exit(1);
    }
}

/// Ctrl+C, or SIGTERM from systemd/podman.
async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}
