//! TLS transport for SaintIRCd.
//!
//! C IRC daemons link a TLS library and expose it as a build-time module
//! (InspIRCd's `ssl_openssl`/`ssl_gnutls`, UnrealIRCd's and ngircd's OpenSSL
//! support); Go's Ergo gets `crypto/tls` from its standard library. Rust has no
//! TLS in `std`, so this module uses `rustls`, which is pure Rust and needs no
//! OpenSSL. The crypto provider is `ring`, which builds with the MSVC toolchain
//! this project already needs and avoids the cmake/nasm requirement of the
//! default provider.
//!
//! TLS sessions share the session layer with plaintext connections; this module
//! only supplies a `SessionIo` implementation.
//!
//! ## Concurrency
//!
//! A TLS connection is one object used from two threads: the session reader and
//! the writer thread. Two rules keep that safe and starvation-free:
//!
//! 1. **No blocking socket call happens while the connection lock is held.** The
//!    reader pulls ciphertext with a plain socket read, then takes the lock only
//!    to feed `rustls` and process records. The writer buffers plaintext and
//!    drains ciphertext under the lock, but only ever writes the drained bytes
//!    to the socket after releasing it. If a blocked `read` held the lock, the
//!    writer could never take it and nothing would ever be sent.
//! 2. **Socket writes are serialised by a separate lock**, so two threads cannot
//!    interleave TLS records on the wire while the shorter connection lock is
//!    released between steps.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rustls::{ServerConfig, ServerConnection};

use crate::SessionIo;

/// Ciphertext is moved in fixed-size chunks, so a single socket read cannot
/// allocate arbitrarily.
const CIPHERTEXT_CHUNK: usize = 16 * 1024;

/// A TLS session over an accepted TCP connection.
pub struct TlsStream {
    tcp: TcpStream,
    connection: Mutex<ServerConnection>,
    /// Held across socket writes so records from two threads cannot interleave.
    write_lock: Mutex<()>,
}

impl TlsStream {
    /// Wrap an accepted connection. The handshake completes on first use.
    pub fn accept(tcp: TcpStream, config: Arc<ServerConfig>) -> io::Result<Self> {
        // The control handle keeps shutdown and the peer address available even
        // while the connection lock is held.
        let control = tcp.try_clone()?;
        let connection = ServerConnection::new(config)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        Ok(Self {
            tcp: control,
            connection: Mutex::new(connection),
            write_lock: Mutex::new(()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, ServerConnection> {
        match self.connection.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_writes(&self) -> MutexGuard<'_, ()> {
        match self.write_lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Move records rustls wants to send onto the socket.
    ///
    /// The caller must hold the write lock. Ciphertext is drained under the
    /// connection lock into a local buffer and written afterwards, so the
    /// blocking socket write never runs while the connection lock is held.
    fn flush(&self) -> io::Result<()> {
        let mut pending = Vec::new();
        {
            let mut connection = self.lock();
            // Ignore a write error from the Vec: an in-memory write cannot fail.
            let _ = connection.write_tls(&mut pending);
        }
        if pending.is_empty() {
            return Ok(());
        }
        io::Write::write_all(&mut &self.tcp, &pending)
    }
}

impl SessionIo for TlsStream {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            // Serve buffered plaintext first, taking the lock only briefly.
            {
                let mut connection = self.lock();
                match connection.reader().read(buffer) {
                    Ok(read) => return Ok(read),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error),
                }
            }
            // Pull more ciphertext. This blocks, so it must not hold the lock.
            let mut ciphertext = vec![0u8; CIPHERTEXT_CHUNK];
            let read = io::Read::read(&mut &self.tcp, &mut ciphertext)?;
            if read == 0 {
                return Ok(0);
            }
            {
                let mut connection = self.lock();
                let mut source = &ciphertext[..read];
                while !source.is_empty() {
                    connection.read_tls(&mut source)?;
                }
                connection
                    .process_new_packets()
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            }
            // Record the handshake or key-update output before reading again.
            let _writes = self.lock_writes();
            self.flush()?;
        }
    }

    fn write_all(&self, buffer: &[u8]) -> io::Result<()> {
        let _writes = self.lock_writes();
        let mut offset = 0;
        while offset < buffer.len() {
            let written = {
                let mut connection = self.lock();
                connection.writer().write(&buffer[offset..])?
            };
            if written == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "TLS writer accepted no plaintext",
                ));
            }
            offset += written;
            self.flush()?;
        }
        Ok(())
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.tcp.set_read_timeout(timeout)
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.tcp.set_write_timeout(timeout)
    }

    fn write_timeout(&self) -> io::Result<Option<Duration>> {
        self.tcp.write_timeout()
    }

    fn close(&self) {
        // Best effort: announce the close, push it out, then close the socket. A
        // blocked peer must not be able to hold this call open, so the socket is
        // closed even if the notice cannot be sent.
        {
            let _writes = self.lock_writes();
            self.lock().send_close_notify();
            let _ = self.flush();
        }
        let _ = self.tcp.shutdown(Shutdown::Both);
    }

    fn peer(&self) -> Option<SocketAddr> {
        self.tcp.peer_addr().ok()
    }
}

/// Load a certificate chain and private key from PEM files.
pub fn load_server_config(cert: &Path, key: &Path) -> io::Result<Arc<ServerConfig>> {
    let certificates: Vec<rustls::pki_types::CertificateDer<'static>> =
        rustls_pemfile::certs(&mut io::BufReader::new(std::fs::File::open(cert)?))
            .collect::<Result<_, _>>()?;
    if certificates.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("no certificate found in {}", cert.display()),
        ));
    }
    let key = rustls_pemfile::private_key(&mut io::BufReader::new(std::fs::File::open(key)?))?
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("no private key found in {}", key.display()),
            )
        })?;
    // `ring` is chosen deliberately: it builds with the MSVC toolchain this
    // project already needs, while the newer default provider pulls in cmake and
    // nasm. The deprecation notice concerns post-quantum key exchange, not a
    // defect in the implementation used here.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    // Session resumption is off: this build has no cache configured, and
    // advertising tickets it cannot serve would mislead clients.
    config.session_storage = rustls::server::ServerSessionMemoryCache::new(0);
    Ok(Arc::new(config))
}

/// Write a self-signed certificate and key for local use.
///
/// This exists so a loopback deployment does not need an external certificate
/// tool. It is not a substitute for a real certificate on a public listener:
/// clients will not trust it.
pub fn write_self_signed(cert: &Path, key: &Path, names: &[String]) -> io::Result<()> {
    let names: Vec<String> = if names.is_empty() {
        vec!["localhost".to_owned(), "127.0.0.1".to_owned()]
    } else {
        names.to_vec()
    };
    let certified = rcgen::generate_simple_self_signed(names)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    std::fs::write(cert, certified.cert.pem())?;
    std::fs::write(key, certified.signing_key.serialize_pem())?;
    Ok(())
}
