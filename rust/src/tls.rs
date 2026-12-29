//! TCP and TLS connections. Certificates are checked against the system's CA store (SSL_CERT_FILE is honoured,
//! as in Python's ssl.create_default_context).
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

pub enum Stream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => match s.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0), // closed without close_notify
                r => r,
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// ring starts at once; rustls's usual choice (aws-lc) spends up to half a second on entropy first.
pub fn provider() -> Arc<CryptoProvider> {
    #[allow(deprecated)] // it lacks only post-quantum key exchange
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The system's trusted certificates.
pub fn roots() -> Vec<CertificateDer<'static>> {
    rustls_native_certs::load_native_certs().certs
}

pub fn config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let mut store = RootCertStore::empty();
        store.add_parsable_certificates(roots());
        let cfg = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().expect("TLS versions");
        Arc::new(cfg.with_root_certificates(store).with_no_client_auth())
    })
    .clone()
}

/// Connect to the first address that answers. `timeout` also applies to every later read and write.
pub fn tcp(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("no address for {host}"));
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                s.set_read_timeout(Some(timeout))?;
                s.set_write_timeout(Some(timeout))?;
                s.set_nodelay(true)?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Start TLS on a connected socket and finish the handshake (so certificate problems show up here).
pub fn wrap(mut sock: TcpStream, host: &str) -> io::Result<Stream> {
    let name = ServerName::try_from(host.to_string()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let mut conn = ClientConnection::new(config(), name).map_err(io::Error::other)?;
    while conn.is_handshaking() {
        conn.complete_io(&mut sock)?;
    }
    Ok(Stream::Tls(Box::new(StreamOwned::new(conn, sock))))
}
