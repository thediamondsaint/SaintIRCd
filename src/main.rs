use std::io;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::Duration;

const DEFAULT_PORT: u16 = 6667;
const DEFAULT_MAX_CLIENTS: usize = 32;
const MAX_ACCEPT_BACKOFF: u32 = 6;

/// Listening options. The daemon stays on loopback unless a non-loopback bind
/// is requested *and* explicitly acknowledged, so public listening is never an
/// accident of a typo.
#[derive(Debug)]
struct Config {
    bind: IpAddr,
    port: u16,
    max_clients: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: DEFAULT_PORT,
            max_clients: DEFAULT_MAX_CLIENTS,
        }
    }
}

impl Config {
    fn address(&self) -> SocketAddr {
        SocketAddr::new(self.bind, self.port)
    }
}

const USAGE: &str =
    "usage: saintircd [--bind ADDR] [--port PORT] [--max-clients N] [--allow-public]";

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Config, String> {
    let mut config = Config::default();
    let mut allow_public = false;
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--bind" => {
                let raw = value()?;
                config.bind = raw
                    .parse()
                    .map_err(|_| format!("invalid bind address: {raw}"))?;
            }
            "--port" => {
                let raw = value()?;
                config.port = raw.parse().map_err(|_| format!("invalid port: {raw}"))?;
            }
            "--max-clients" => {
                let raw = value()?;
                let clients: usize = raw
                    .parse()
                    .map_err(|_| format!("invalid client limit: {raw}"))?;
                if clients == 0 {
                    return Err("--max-clients must be at least 1".to_owned());
                }
                config.max_clients = clients;
            }
            "--allow-public" => allow_public = true,
            "--help" | "-h" => return Err(USAGE.to_owned()),
            other => return Err(format!("unrecognised argument: {other}\n{USAGE}")),
        }
    }
    if !config.bind.is_loopback() && !allow_public {
        return Err(format!(
            "refusing to bind {}. This daemon has no TLS: pass --allow-public only when you \
             intend to expose it, and know that traffic and credentials are in the clear.\n{USAGE}",
            config.bind
        ));
    }
    Ok(config)
}

struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Transient accept failures that must not end the accept loop.
///
/// `Interrupted` covers a signal landing mid-accept and `WouldBlock` a
/// non-blocking listener; the rest are per-connection conditions the next
/// `accept` can recover from. `EMFILE`/`ENFILE` (24, 23) and `WSAEMFILE` (10024)
/// mean the process is out of descriptors, and `WSAENOBUFS` (10055) that the
/// stack is temporarily short on memory; both are worth retrying with backoff
/// rather than exiting.
fn is_transient_accept_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::TimedOut
    ) || matches!(error.raw_os_error(), Some(23 | 24 | 10024 | 10055))
}

/// Reserve a client slot for `stream`, closing the connection when the table is
/// full. Returning `false` means the caller must not start a session.
fn admit(active: &AtomicUsize, max_clients: usize, stream: &TcpStream) -> bool {
    // Only the accept loop increments the count; workers only release slots.
    if active.load(Ordering::Relaxed) >= max_clients {
        let _ = stream.shutdown(Shutdown::Both);
        return false;
    }
    active.fetch_add(1, Ordering::Relaxed);
    true
}

fn run(config: Config) -> io::Result<()> {
    let listener = TcpListener::bind(config.address())?;
    eprintln!("SaintIRCd listening on {}", listener.local_addr()?);
    if !config.bind.is_loopback() {
        eprintln!(
            "Warning: listening on a non-loopback address without TLS. \
             Traffic is unencrypted and the server is a prototype."
        );
    }
    let active = Arc::new(AtomicUsize::new(0));
    let server = saintircd::Server::default();
    // A dependency-free heartbeat, so an operator can see what the daemon is
    // doing without attaching a debugger.
    {
        let active = Arc::clone(&active);
        let server = server.clone();
        thread::Builder::new()
            .name("diagnostics".to_owned())
            .spawn(move || {
                loop {
                    thread::sleep(Duration::from_secs(60));
                    eprintln!(
                        "clients={} {}",
                        active.load(Ordering::Relaxed),
                        server.counters()
                    );
                }
            })?;
    }
    let mut backoff: u32 = 0;
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => {
                backoff = 0;
                stream
            }
            Err(error) if is_transient_accept_error(&error) => {
                // Bounded exponential backoff: keep serving rather than exiting
                // because one accept failed.
                backoff = (backoff + 1).min(MAX_ACCEPT_BACKOFF);
                let delay = 50_u64 << (backoff - 1);
                eprintln!("Accept failed ({error}); retrying in {delay} ms");
                thread::sleep(Duration::from_millis(delay));
                continue;
            }
            Err(error) => return Err(error),
        };
        if !admit(&active, config.max_clients, &stream) {
            eprintln!(
                "Refused a connection: {} clients already connected",
                config.max_clients
            );
            continue;
        }
        let slot = Slot(Arc::clone(&active));
        let server = server.clone();
        if let Err(error) = thread::Builder::new().spawn(move || {
            // `slot` moves into the closure, so a failed spawn still releases
            // the client slot when the closure is dropped.
            let _slot = slot;
            if let Err(error) = server.serve(stream) {
                eprintln!("Closed client connection: {error}");
            }
        }) {
            // A failed spawn is not fatal: the connection is dropped and the
            // loop carries on.
            eprintln!("Could not start a session thread: {error}");
        }
    }
}

fn main() -> io::Result<()> {
    match parse_args(std::env::args().skip(1)) {
        Ok(config) => run(config),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Config, String> {
        parse_args(list.iter().map(|value| (*value).to_owned()))
    }

    #[test]
    fn defaults_stay_on_loopback() {
        let config = args(&[]).unwrap();
        assert_eq!(config.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(config.port, DEFAULT_PORT);
        assert_eq!(config.max_clients, DEFAULT_MAX_CLIENTS);
        assert_eq!(config.address().to_string(), "127.0.0.1:6667");
    }

    #[test]
    fn options_override_the_defaults() {
        let config = args(&["--port", "7000", "--max-clients", "4", "--bind", "::1"]).unwrap();
        assert_eq!(config.address().to_string(), "[::1]:7000");
        assert_eq!(config.max_clients, 4);
    }

    #[test]
    fn a_public_bind_requires_an_explicit_acknowledgement() {
        let refused = args(&["--bind", "0.0.0.0"]).unwrap_err();
        assert!(refused.contains("refusing to bind 0.0.0.0"), "{refused}");
        let allowed = args(&["--bind", "0.0.0.0", "--allow-public"]).unwrap();
        assert!(!allowed.bind.is_loopback());
    }

    #[test]
    fn bad_input_is_rejected_with_a_usable_message() {
        assert!(args(&["--port"]).unwrap_err().contains("needs a value"));
        assert!(
            args(&["--port", "abc"])
                .unwrap_err()
                .contains("invalid port")
        );
        assert!(
            args(&["--max-clients", "0"])
                .unwrap_err()
                .contains("at least 1")
        );
        assert!(
            args(&["--bind", "not-an-address"])
                .unwrap_err()
                .contains("invalid bind")
        );
        assert!(
            args(&["--nope"])
                .unwrap_err()
                .contains("unrecognised argument")
        );
        assert!(args(&["--help"]).unwrap_err().contains(USAGE));
    }

    #[test]
    fn transient_accept_errors_are_retried_and_real_failures_are_not() {
        for kind in [
            io::ErrorKind::Interrupted,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::TimedOut,
        ] {
            assert!(
                is_transient_accept_error(&io::Error::new(kind, "test")),
                "{kind:?} should be retried"
            );
        }
        for raw in [23, 24, 10024, 10055] {
            assert!(
                is_transient_accept_error(&io::Error::from_raw_os_error(raw)),
                "{raw} should be retried"
            );
        }
        for raw in [10022, 10038] {
            assert!(
                !is_transient_accept_error(&io::Error::from_raw_os_error(raw)),
                "{raw} should be fatal"
            );
        }
        assert!(!is_transient_accept_error(&io::Error::new(
            io::ErrorKind::PermissionDenied,
            "denied"
        )));
    }

    #[test]
    fn client_slots_are_released_when_a_session_ends() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let active = Arc::new(AtomicUsize::new(0));

        assert!(admit(&active, 1, &stream));
        assert_eq!(active.load(Ordering::Relaxed), 1);
        {
            let _slot = Slot(Arc::clone(&active));
        }
        assert_eq!(active.load(Ordering::Relaxed), 0);
        drop(client);
    }

    #[test]
    fn a_full_client_table_closes_new_connections() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let active = AtomicUsize::new(1);

        assert!(
            !admit(&active, 1, &stream),
            "a full table must refuse the client"
        );
        assert_eq!(
            active.load(Ordering::Relaxed),
            1,
            "a refusal must not consume a slot"
        );

        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut buffer = [0u8; 1];
        assert_eq!(
            io::Read::read(&mut &client, &mut buffer).unwrap(),
            0,
            "the refused connection must be closed, not left waiting"
        );

        // A free slot is admitted and counted.
        let active = AtomicUsize::new(0);
        assert!(admit(&active, 1, &stream));
        assert_eq!(active.load(Ordering::Relaxed), 1);
    }
}
