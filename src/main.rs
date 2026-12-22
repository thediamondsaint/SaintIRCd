use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::Duration;

const DEFAULT_PORT: u16 = 6667;
const DEFAULT_TLS_PORT: u16 = 6697;
const DEFAULT_MAX_CLIENTS: usize = 32;
const DEFAULT_MAX_PER_ADDRESS: usize = 4;
const MAX_ACCEPT_BACKOFF: u32 = 6;

const USAGE: &str = "usage: saintircd [--bind ADDR] [--port PORT] [--tls-port PORT] \
                     [--tls-cert PATH --tls-key PATH] [--generate-self-signed] \
                     [--no-plaintext] [--motd PATH | --no-motd] [--plain-art] \
                     [--max-clients N] [--max-per-address N] [--allow-public]";

/// Listening options. The daemon stays on loopback unless a non-loopback bind is
/// requested *and* explicitly acknowledged, so public listening is never an
/// accident of a typo.
#[derive(Debug)]
struct Config {
    bind: IpAddr,
    port: u16,
    plaintext: bool,
    tls: Option<TlsConfig>,
    motd: MotdSource,
    plain_art: bool,
    max_clients: usize,
    max_clients_per_address: usize,
}

/// Where the greeting's message of the day comes from.
#[derive(Debug)]
enum MotdSource {
    /// The built-in halo daemon banner.
    BuiltIn,
    /// A file, one line per `372`.
    File(PathBuf),
    /// Suppressed, answered with `422`.
    None,
}

#[derive(Debug)]
struct TlsConfig {
    port: u16,
    cert: PathBuf,
    key: PathBuf,
    generate_self_signed: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: DEFAULT_PORT,
            plaintext: true,
            tls: None,
            motd: MotdSource::BuiltIn,
            plain_art: false,
            max_clients: DEFAULT_MAX_CLIENTS,
            max_clients_per_address: DEFAULT_MAX_PER_ADDRESS,
        }
    }
}

impl Config {
    fn address(&self) -> SocketAddr {
        SocketAddr::new(self.bind, self.port)
    }

    fn tls_address(&self) -> Option<SocketAddr> {
        self.tls
            .as_ref()
            .map(|tls| SocketAddr::new(self.bind, tls.port))
    }
}

/// What the command line asked for.
enum Parsed {
    Run(Config),
    /// `--help` is a successful request for the usage text, not an error.
    Help,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut config = Config::default();
    let mut allow_public = false;
    let mut cert: Option<PathBuf> = None;
    let mut key: Option<PathBuf> = None;
    let mut tls_port: Option<u16> = None;
    let mut generate = false;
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
            "--tls-port" => {
                let raw = value()?;
                tls_port = Some(
                    raw.parse()
                        .map_err(|_| format!("invalid tls port: {raw}"))?,
                );
            }
            "--tls-cert" => cert = Some(PathBuf::from(value()?)),
            "--tls-key" => key = Some(PathBuf::from(value()?)),
            "--generate-self-signed" => generate = true,
            "--no-plaintext" => config.plaintext = false,
            "--motd" => config.motd = MotdSource::File(PathBuf::from(value()?)),
            "--no-motd" => config.motd = MotdSource::None,
            "--plain-art" => config.plain_art = true,
            "--max-clients" => config.max_clients = positive(&value()?, "--max-clients")?,
            "--max-per-address" => {
                config.max_clients_per_address = positive(&value()?, "--max-per-address")?;
            }
            "--allow-public" => allow_public = true,
            "--version" | "-V" => {
                for line in saintircd::branding::banner(false) {
                    println!("{line}");
                }
                println!("  {}", saintircd::branding::VERSION);
                std::process::exit(0);
            }
            "--help" | "-h" => return Ok(Parsed::Help),
            other => return Err(format!("unrecognised argument: {other}\n{USAGE}")),
        }
    }
    match (cert, key) {
        (Some(cert), Some(key)) => {
            config.tls = Some(TlsConfig {
                port: tls_port.unwrap_or(DEFAULT_TLS_PORT),
                cert,
                key,
                generate_self_signed: generate,
            });
        }
        (None, None) => {
            if tls_port.is_some() || generate {
                return Err(format!(
                    "--tls-port and --generate-self-signed need --tls-cert and --tls-key\n{USAGE}"
                ));
            }
        }
        _ => {
            return Err(format!(
                "--tls-cert and --tls-key must be given together\n{USAGE}"
            ));
        }
    }
    if config.tls.is_none() && !config.plaintext {
        return Err(format!(
            "--no-plaintext needs a TLS listener to serve instead\n{USAGE}"
        ));
    }
    if !config.bind.is_loopback() && !allow_public {
        return Err(format!(
            "refusing to bind {}. Pass --allow-public only when you intend to expose this \
             daemon, and know that a prototype with no rate limiting shared across instances \
             is still an easy target.\n{USAGE}",
            config.bind
        ));
    }
    Ok(Parsed::Run(config))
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

/// How a session should be served once its connection is admitted.
#[derive(Clone)]
enum Transport {
    Plaintext,
    // `Arc` because the same configuration serves every connection.
    Tls(Arc<rustls::ServerConfig>),
}

/// Accept connections until a fatal listener error, admitting each one through
/// the shared registry and serving it on its own thread.
fn accept_loop(
    listener: TcpListener,
    server: saintircd::Server,
    registry: Arc<Registry>,
    transport: Transport,
) -> io::Result<()> {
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
        let transport = transport.clone();
        if let Err(error) = thread::Builder::new().spawn(move || {
            // `slot` moves into the closure, so a failed spawn still releases
            // the client slot when the closure is dropped.
            let _slot = slot;
            let result = match transport {
                Transport::Plaintext => server.serve(stream),
                Transport::Tls(config) => match saintircd::tls::TlsStream::accept(stream, config) {
                    Ok(session) => server.serve_session(Arc::new(session)),
                    Err(error) => Err(error),
                },
            };
            if let Err(error) = result {
                eprintln!("Closed client connection: {error}");
            }
        }) {
            // A failed spawn is not fatal: the connection is dropped and the
            // loop carries on.
            eprintln!("Could not start a session thread: {error}");
        }
    }
}

fn tls_server_config(tls: &TlsConfig) -> io::Result<Arc<rustls::ServerConfig>> {
    if tls.generate_self_signed && (!tls.cert.exists() || !tls.key.exists()) {
        eprintln!(
            "Generating a self-signed certificate for local use at {} and {}",
            tls.cert.display(),
            tls.key.display()
        );
        saintircd::tls::write_self_signed(&tls.cert, &tls.key, &[])?;
    }
    saintircd::tls::load_server_config(&tls.cert, &tls.key)
}

fn print_banner(config: &Config) {
    for line in saintircd::branding::banner(config.plain_art) {
        println!("{line}");
    }
    println!(
        "  version    {}  ({})",
        saintircd::branding::VERSION,
        if cfg!(debug_assertions) {
            "debug build"
        } else {
            "release build"
        }
    );
    if config.plaintext {
        println!("  plaintext  {}:{}", config.bind, config.port);
    }
    if let Some(tls) = &config.tls {
        println!("  tls        {}:{}", config.bind, tls.port);
    }
    println!(
        "  limits     {} clients, {} per address",
        config.max_clients, config.max_clients_per_address
    );
    println!("  stop       press Ctrl+C");
    println!();
}

fn run(config: Config) -> io::Result<()> {
    print_banner(&config);
    let registry = Arc::new(Registry::new(
        config.max_clients,
        config.max_clients_per_address,
    ));
    let server = match &config.motd {
        MotdSource::BuiltIn if config.plain_art => saintircd::Server::with_plain_art(),
        MotdSource::BuiltIn => saintircd::Server::default(),
        MotdSource::None => saintircd::Server::without_motd(),
        MotdSource::File(path) => {
            let text = std::fs::read_to_string(path).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "could not read the message of the day {}: {error}",
                        path.display()
                    ),
                )
            })?;
            saintircd::Server::with_motd(text.lines().map(str::to_owned).collect())
        }
    };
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

    let mut listeners = Vec::new();
    if config.plaintext {
        let listener = TcpListener::bind(config.address())?;
        eprintln!(
            "SaintIRCd listening on {} (plaintext)",
            listener.local_addr()?
        );
        listeners.push((listener, Transport::Plaintext));
    }
    if let Some(tls) = &config.tls {
        let tls_config = tls_server_config(tls)?;
        let address = config
            .tls_address()
            .expect("a TLS address exists when TLS is configured");
        let listener = TcpListener::bind(address)?;
        eprintln!("SaintIRCd listening on {} (TLS)", listener.local_addr()?);
        listeners.push((listener, Transport::Tls(tls_config)));
    }
    if !config.bind.is_loopback() {
        eprintln!(
            "Warning: listening on a non-loopback address. This is a prototype; \
             review the limits before relying on it."
        );
    }

    let mut loops = Vec::new();
    for (listener, transport) in listeners {
        let server = server.clone();
        let registry = Arc::clone(&registry);
        let start = move || accept_loop(listener, server, registry, transport);
        loops.push(thread::Builder::new().spawn(start)?);
    }
    for join in loops {
        match join.join() {
            Ok(result) => result?,
            Err(_) => return Err(io::Error::other("an accept loop panicked")),
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    match parse_args(std::env::args().skip(1)) {
        Ok(Parsed::Run(config)) => run(config),
        Ok(Parsed::Help) => {
            println!("{USAGE}");
            Ok(())
        }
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
        match parse_args(list.iter().map(|value| (*value).to_owned())) {
            Ok(Parsed::Run(config)) => Ok(config),
            Ok(Parsed::Help) => Err(USAGE.to_owned()),
            Err(message) => Err(message),
        }
    }

    fn help_requested(list: &[&str]) -> bool {
        matches!(
            parse_args(list.iter().map(|value| (*value).to_owned())),
            Ok(Parsed::Help)
        )
    }

    fn listener() -> (TcpListener, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (listener, client)
    }

    #[test]
    fn defaults_stay_on_loopback_without_tls() {
        let config = args(&[]).unwrap();
        assert_eq!(config.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(config.port, DEFAULT_PORT);
        assert!(config.plaintext);
        assert!(config.tls.is_none());
        assert_eq!(config.max_clients, DEFAULT_MAX_CLIENTS);
        assert_eq!(config.max_clients_per_address, DEFAULT_MAX_PER_ADDRESS);
        assert_eq!(config.address().to_string(), "127.0.0.1:6667");
    }

    #[test]
    fn tls_needs_both_a_certificate_and_a_key() {
        let refused = args(&["--tls-cert", "c.pem"]).unwrap_err();
        assert!(refused.contains("must be given together"), "{refused}");
        let refused = args(&["--generate-self-signed"]).unwrap_err();
        assert!(refused.contains("need --tls-cert"), "{refused}");
    }

    #[test]
    fn a_tls_listener_defaults_to_the_conventional_port() {
        let config = args(&["--tls-cert", "c.pem", "--tls-key", "k.pem"]).unwrap();
        assert_eq!(config.tls_address().unwrap().to_string(), "127.0.0.1:6697");
        let config = args(&[
            "--tls-cert",
            "c.pem",
            "--tls-key",
            "k.pem",
            "--tls-port",
            "9999",
        ])
        .unwrap();
        assert_eq!(config.tls_address().unwrap().to_string(), "127.0.0.1:9999");
    }

    #[test]
    fn plaintext_can_be_disabled_only_with_tls_configured() {
        let refused = args(&["--no-plaintext"]).unwrap_err();
        assert!(refused.contains("needs a TLS listener"), "{refused}");
        let config = args(&[
            "--no-plaintext",
            "--tls-cert",
            "c.pem",
            "--tls-key",
            "k.pem",
        ])
        .unwrap();
        assert!(!config.plaintext);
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
            args(&["--tls-port", "abc"])
                .unwrap_err()
                .contains("invalid tls port")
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
            args(&["--bind", "not-an-address"])
                .unwrap_err()
                .contains("invalid bind")
        );
        assert!(
            args(&["--nope"])
                .unwrap_err()
                .contains("unrecognised argument")
        );
        assert!(
            help_requested(&["--help"]),
            "help must be a success, not an error"
        );
        assert!(help_requested(&["-h"]));
        assert!(!help_requested(&["--nope"]));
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
