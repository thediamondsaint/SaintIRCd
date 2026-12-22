//! TLS end-to-end coverage: a real `rustls` client completes a handshake with
//! the daemon and registers over the encrypted transport.
//!
//! The client deliberately accepts the server's self-signed certificate, which
//! is what a loopback test needs and what a real client must not do.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};

/// Accepts any certificate. Only valid because this test talks to a loopback
/// daemon presenting a freshly generated self-signed certificate.
#[derive(Debug)]
struct AcceptAnyCertificate {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for AcceptAnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn scratch_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("saintircd-tls-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn tls_client(stream: TcpStream) -> StreamOwned<ClientConnection, TcpStream> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate { provider }))
        .with_no_client_auth();
    let connection =
        ClientConnection::new(Arc::new(config), ServerName::try_from("localhost").unwrap())
            .unwrap();
    let mut tls = StreamOwned::new(connection, stream);
    // Force the handshake so a failure surfaces here rather than mid-session.
    tls.conn.complete_io(&mut tls.sock).unwrap();
    tls
}

#[test]
fn a_tls_client_can_handshake_and_register() {
    let dir = scratch_dir();
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    saintircd::tls::write_self_signed(&cert, &key, &["localhost".to_owned()]).unwrap();
    let config = saintircd::tls::load_server_config(&cert, &key).unwrap();

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let server = saintircd::Server::default();
    let serving = {
        let config = Arc::clone(&config);
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let session = saintircd::tls::TlsStream::accept(stream, config).unwrap();
            server.serve_session(Arc::new(session))
        })
    };

    let stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut client = BufReader::new(tls_client(stream));

    client
        .get_mut()
        .write_all(b"NICK Secure\r\nUSER secure 0 * :TLS User\r\n")
        .unwrap();
    let mut welcome = String::new();
    let mut saw_welcome = false;
    for _ in 0..12 {
        let mut line = String::new();
        assert!(
            client.read_line(&mut line).unwrap() > 0,
            "connection closed early"
        );
        welcome.push_str(&line);
        if line.contains(" 001 Secure ") {
            saw_welcome = true;
            break;
        }
    }
    assert!(saw_welcome, "no welcome over TLS: {welcome}");

    // Drain the message of the day before asserting on later replies.
    for _ in 0..64 {
        let mut line = String::new();
        assert!(
            client.read_line(&mut line).unwrap() > 0,
            "connection closed during the MOTD"
        );
        if line.starts_with(":saintircd.local 376 Secure ") {
            break;
        }
    }

    // The session must be usable in both directions, and channel traffic must
    // flow over the encrypted transport.
    client
        .get_mut()
        .write_all(b"JOIN #Secure\r\nPRIVMSG #Secure :hello\r\nPING :tls\r\n")
        .unwrap();
    let mut seen_join = false;
    let mut seen_pong = false;
    for _ in 0..64 {
        let mut line = String::new();
        assert!(
            client.read_line(&mut line).unwrap() > 0,
            "connection closed early"
        );
        if line.contains(" JOIN #Secure") {
            seen_join = true;
        }
        if line.trim_end() == "PONG :tls" {
            seen_pong = true;
            break;
        }
    }
    assert!(seen_join, "no JOIN echo over TLS");
    assert!(seen_pong, "no PONG over TLS");

    drop(client);
    let outcome = serving.join().expect("session thread must not panic");
    println!("TLS session ended: {outcome:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plaintext_client_is_rejected_by_a_tls_listener() {
    let dir = scratch_dir();
    let cert = dir.join("cert2.pem");
    let key = dir.join("key2.pem");
    saintircd::tls::write_self_signed(&cert, &key, &["localhost".to_owned()]).unwrap();
    let config = saintircd::tls::load_server_config(&cert, &key).unwrap();

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let server = saintircd::Server::default();
    let serving = {
        let config = Arc::clone(&config);
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let session = saintircd::tls::TlsStream::accept(stream, config).unwrap();
            server.serve_session(Arc::new(session))
        })
    };

    // Sending an IRC command where a ClientHello belongs must not produce a
    // welcome; the session ends without ever registering.
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let _ = stream.write_all(b"NICK Plain\r\nUSER plain 0 * :Plain\r\n");
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let read = reader.read_line(&mut line).unwrap_or(0);
    assert!(
        read == 0 || !line.contains(" 001 Plain "),
        "a plaintext client must not register on a TLS listener: {line:?}"
    );

    drop(reader);
    let _ = serving.join();
    let _ = std::fs::remove_dir_all(&dir);
}
