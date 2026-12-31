//! Opt-in HTTPS media service shared by headless and desktop hosts.
mod catalog;
pub mod desktop;
pub mod devices;
mod http;
mod session;

use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use tokio_rustls::rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    ServerConfig,
};
use tokio_rustls::TlsAcceptor;

#[derive(clap::Args)]
pub struct Options {
    /// Specific private IP and port. Port zero selects a free port.
    #[arg(long, default_value = "127.0.0.1:8765")]
    bind: SocketAddr,
    /// PEM certificate chain valid for the host.
    #[arg(long)]
    cert: PathBuf,
    /// Private PEM key, readable only by its owner.
    #[arg(long)]
    key: PathBuf,
    /// Also accept a legacy library and isolated queue token from a private file.
    #[arg(long)]
    token_file: Option<PathBuf>,
}

fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
    }
}

fn check_private(path: &Path) -> Result<()> {
    let meta = path.metadata()?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o077 == 0,
        "use an owner-only regular file (chmod 600)"
    );
    Ok(())
}

fn legacy_token(path: &Path) -> Result<blake3::Hash> {
    check_private(path).context("checking media token file")?;
    let token = std::fs::read_to_string(path)?;
    let token = token.trim_end_matches(['\r', '\n']);
    ensure!(
        (32..=128).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "expected a 32–128 character base64url or hexadecimal media token"
    );
    Ok(blake3::hash(token.as_bytes()))
}

const IDLE: Duration = Duration::from_secs(30);

struct Connection {
    _permit: OwnedSemaphorePermit,
    deadline: Mutex<Instant>,
}

impl Connection {
    fn progress(&self) {
        *self.deadline.lock().unwrap() = Instant::now() + IDLE;
    }
}

pub use desktop::headless as serve;

fn run(opts: Options, owner: &desktop::Owner<'_>) -> Result<()> {
    ensure!(
        private(opts.bind.ip()),
        "bind to a specific loopback or private address"
    );
    let legacy = opts.token_file.as_deref().map(legacy_token).transpose()?;
    check_private(&opts.key).context("Check TLS key file and chmod 600")?;
    let certs = CertificateDer::pem_file_iter(opts.cert)
        .context("Check TLS certificate file")?
        .collect::<Result<Vec<_>, _>>()
        .context("Check certificate PEM")?;
    let key = PrivateKeyDer::from_pem_file(opts.key).context("Check TLS key PEM")?;
    let tls = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("Check TLS certificate and matching key")?;
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let root = crate::config::Config::load()
        .context("Check config.toml syntax")?
        .require_library_root()
        .context("Set library_root or run staramp scan")?;
    let host = catalog::Host::open(crate::paths::index_file()?, root)
        .context("Check library and run staramp scan")?;
    let host = Arc::new(Mutex::new(host));
    let auth = Arc::new(http::Access::new(devices::Registry::open()?, legacy));

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async move {
            let listener = TcpListener::bind(opts.bind)
                .await
                .context("Check private IP and port in media_server.bind")?;
            let _delivery = crate::activity::mobile::spawn()?;
            owner.ready(listener.local_addr()?)?;
            let slots = Arc::new(Semaphore::new(32));
            let mut check = Instant::now();
            loop {
                if Instant::now() >= check {
                    if !owner.running()? {
                        return Ok(());
                    }
                    check = Instant::now() + Duration::from_millis(250);
                }
                let Ok(accepted) = tokio::time::timeout_at(check, listener.accept()).await else {
                    continue;
                };
                let (stream, peer) = accepted?;
                if !private(peer.ip()) {
                    continue;
                }
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    continue;
                };
                let slot = Arc::new(Connection {
                    _permit: permit,
                    deadline: Mutex::new(Instant::now() + IDLE),
                });
                let acceptor = acceptor.clone();
                let host = host.clone();
                let auth = auth.clone();
                tokio::spawn(async move {
                    // One bounded request per connection. Never log client input or TLS errors.
                    let permit = slot.clone();
                    let connection = async move {
                        let Ok(tls) = acceptor.accept(stream).await else {
                            return;
                        };
                        let service = service_fn(move |request| {
                            http::handle(request, auth.clone(), host.clone(), permit.clone())
                        });
                        let _ = http1::Builder::new()
                            .keep_alive(false)
                            .max_buf_size(16 * 1024)
                            .serve_connection(TokioIo::new(tls), service)
                            .await;
                    };
                    // A long transfer keeps its slot only while the body advances.
                    tokio::pin!(connection);
                    loop {
                        let deadline = *slot.deadline.lock().unwrap();
                        if deadline <= Instant::now()
                            || tokio::time::timeout_at(deadline, &mut connection)
                                .await
                                .is_ok()
                        {
                            break;
                        }
                    }
                });
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_interfaces_and_peers_only() {
        for ip in [
            "127.0.0.1",
            "10.4.1.2",
            "172.31.0.1",
            "192.168.0.1",
            "::1",
            "fd00::a",
        ] {
            assert!(private(ip.parse().unwrap()));
        }
        for ip in [
            "0.0.0.0",
            "::",
            "8.8.8.8",
            "172.32.0.1",
            "2001:db8::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(!private(ip.parse().unwrap()));
        }
    }
}
