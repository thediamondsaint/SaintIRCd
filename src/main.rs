use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::Duration;

const DEFAULT_PORT: u16 = 6667;
const DEFAULT_MAX_CLIENTS: usize = 32;
const DEFAULT_MAX_PER_ADDRESS: usize = 4;
const MAX_ACCEPT_BACKOFF: u32 = 6;

const USAGE: &str = "usage: saintircd [--bind ADDR] [--port PORT] [--max-clients N] \
                     [--max-per-address N] [--allow-public]";

/// Listening options. The daemon stays on loopback unless a non-loopback bind is
/// requested *and* explicitly acknowledged, so public listening is never an
/// accident of a typo.
#[derive(Debug)]
struct Config {
    bind: IpAddr,
    port: u16,
    max_clients: usize,
    max_clients_per_address: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: DEFAULT_PORT,
            max_clients: DEFAULT_MAX_CLIENTS,
            max_clients_per_address: DEFAULT_MAX_PER_ADDRESS,
        }
    }
}

impl Config {
    fn address(&self) -> SocketAddr {
        SocketAddr::new(self.bind, self.port)
    }
}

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
                config.max_clients = positive(&value()?, "--max-clients")?;
            }
            "--max-per-address" => {
                config.max_clients_per_address = positive(&value()?, "--max-per-address")?;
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

fn positive(raw: &str, flag: &str) -> Result<usize, String> {
    let value: usize = raw
        .parse()
        .map_err(|_| format!("invalid value for {flag}: {raw}"))?;
    if value == 0 {
        return Err(format!("{flag} must be at least 1"));
    }
    Ok(value)
}

/// Why a connection was refused. A value rather than a boolean so the reason can
/// be logged and asserted.
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    ServerFull,
    AddressBusy,
}

/// Admission control for inbound sessions.
///
/// A single global cap alone lets one host take every slot, so each source
/// address is limited as well. Counters are released by `Slot::drop`, which runs
/// even when a session thread fails to start.
#[derive(Debug)]
struct Registry {
    total: AtomicUsize,
    max_total: usize,
    max_per_address: usize,
    per_address: Mutex<HashMap<IpAddr, usize>>,
}

impl Registry {
    fn new(max_total: usize, max_per_address: usize) -> Self {
        Self {
            total: AtomicUsize::new(0),
            max_total,
            max_per_address,
            per_address: Mutex::new(HashMap::new()),
        }
    }

    /// Reserve a session slot, or report why the connection is refused.
    fn admit(self: &Arc<Self>, address: IpAddr) -> Result<Slot, Refusal> {
        // Only the accept loop increments; sessions only release.
        if self.total.load(Ordering::Relaxed) >= self.max_total {
            return Err(Refusal::ServerFull);
        }
        let mut per_address = match self.per_address.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let used = per_address.entry(address).or_insert(0);
        if *used >= self.max_per_address {
            return Err(Refusal::AddressBusy);
        }
        *used += 1;
        self.total.fetch_add(1, Ordering::Relaxed);
        Ok(Slot {
            registry: Arc::clone(self),
            address,
        })
    }
}

/// A reserved session slot. Dropping it returns the capacity.
#[derive(Debug)]
struct Slot {
    registry: Arc<Registry>,
    address: IpAddr,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.registry.total.fetch_sub(1, Ordering::Relaxed);
        let mut per_address = match self.registry.per_address.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(used) = per_address.get_mut(&self.address) {
            *used = used.saturating_sub(1);
            if *used == 0 {
                per_address.remove(&self.address);
            }
        }
    }
}

/// Reserve a session slot for `stream`, closing the connection when it is
/// refused. Returning `Err` means the caller must not start a session.
fn admit(registry: &Arc<Registry>, stream: &TcpStream) -> Result<Slot, Refusal> {
    let address = stream
        .peer_addr()
        .map_or_else(|_| IpAddr::V4(Ipv4Addr::UNSPECIFIED), |peer| peer.ip());
    match registry.admit(address) {
        Ok(slot) => Ok(slot),
        Err(refusal) => {
            let _ = stream.shutdown(Shutdown::Both);
            Err(refusal)
        }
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

fn run(config: Config) -> io::Result<()> {
    let listener = TcpListener::bind(config.address())?;
    eprintln!("SaintIRCd listening on {}", listener.local_addr()?);
    if !config.bind.is_loopback() {
        eprintln!(
            "Warning: listening on a non-loopback address without TLS. \
             Traffic is unencrypted and the server is a prototype."
        );
    }
    let registry = Arc::new(Registry::new(
        config.max_clients,
        config.max_clients_per_address,
    ));
    let server = saintircd::Server::default();
    // A dependency-free heartbeat, so an operator can see what the daemon is
    // doing without attaching a debugger.
    {
        let registry = Arc::clone(&registry);
        let server = server.clone();
        thread::Builder::new()
            .name("diagnostics".to_owned())
            .spawn(move || {
                loop {
                    thread::sleep(Duration::from_secs(60));
                    eprintln!(
                        "clients={} {}",
                        registry.total.load(Ordering::Relaxed),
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
        let slot = match admit(&registry, &stream) {
            Ok(slot) => slot,
            Err(refusal) => {
                eprintln!(
                    "Refused a connection from {}: {refusal:?}",
                    stream
                        .peer_addr()
                        .map_or_else(|_| "unknown".to_owned(), |peer| peer.to_string())
                );
                continue;
            }
        };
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

    fn listener() -> (TcpListener, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (listener, client)
    }

    #[test]
    fn defaults_stay_on_loopback() {
        let config = args(&[]).unwrap();
        assert_eq!(config.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(config.port, DEFAULT_PORT);
        assert_eq!(config.max_clients, DEFAULT_MAX_CLIENTS);
        assert_eq!(config.max_clients_per_address, DEFAULT_MAX_PER_ADDRESS);
        assert_eq!(config.address().to_string(), "127.0.0.1:6667");
    }

    #[test]
    fn options_override_the_defaults() {
        let config = args(&[
            "--port",
            "7000",
            "--max-clients",
            "40",
            "--max-per-address",
            "2",
            "--bind",
            "::1",
        ])
        .unwrap();
        assert_eq!(config.address().to_string(), "[::1]:7000");
        assert_eq!(config.max_clients, 40);
        assert_eq!(config.max_clients_per_address, 2);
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
            args(&["--max-per-address", "0"])
                .unwrap_err()
                .contains("at least 1")
        );
        assert!(
            args(&["--max-per-address", "x"])
                .unwrap_err()
                .contains("invalid value")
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

    /// One host must not be able to take every session slot.
    #[test]
    fn a_single_address_is_capped_below_the_server_limit() {
        let registry = Arc::new(Registry::new(32, 2));
        let (listener, _client) = listener();
        let address: IpAddr = "127.0.0.1".parse().unwrap();

        let first = registry.admit(address).unwrap();
        let second = registry.admit(address).unwrap();
        assert_eq!(
            registry.admit(address).unwrap_err(),
            Refusal::AddressBusy,
            "the third session from one address must be refused"
        );
        // Another address is still welcome, and the global cap is not reached.
        let other = registry
            .admit("10.0.0.1".parse().unwrap())
            .expect("a different address must still be admitted");

        drop(first);
        let replacement = registry
            .admit(address)
            .expect("capacity must return when a session ends");
        // Two for this address (the second original and the replacement) plus
        // the unrelated host admitted above.
        assert_eq!(registry.total.load(Ordering::Relaxed), 3);
        drop(second);
        drop(replacement);
        assert_eq!(registry.total.load(Ordering::Relaxed), 1);
        drop(other);
        assert_eq!(registry.total.load(Ordering::Relaxed), 0);
        drop(listener);
    }

    #[test]
    fn the_global_cap_still_applies() {
        let registry = Arc::new(Registry::new(2, 2));
        let _first = registry.admit("10.0.0.1".parse().unwrap()).unwrap();
        let _second = registry.admit("10.0.0.2".parse().unwrap()).unwrap();
        assert_eq!(
            registry.admit("10.0.0.3".parse().unwrap()).unwrap_err(),
            Refusal::ServerFull
        );
    }

    #[test]
    fn a_refused_connection_is_closed_and_costs_no_capacity() {
        let registry = Arc::new(Registry::new(0, 4));
        let (listener, client) = listener();
        let (stream, _) = listener.accept().unwrap();

        assert_eq!(admit(&registry, &stream).unwrap_err(), Refusal::ServerFull);
        assert_eq!(
            registry.total.load(Ordering::Relaxed),
            0,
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
    }

    #[test]
    fn a_session_slot_is_released_when_the_session_ends() {
        let registry = Arc::new(Registry::new(4, 4));
        {
            let _slot = registry.admit("10.0.0.9".parse().unwrap()).unwrap();
            assert_eq!(registry.total.load(Ordering::Relaxed), 1);
        }
        assert_eq!(registry.total.load(Ordering::Relaxed), 0);
        assert!(registry.per_address.lock().unwrap().is_empty());
    }
}
