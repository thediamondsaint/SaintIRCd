use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicU64, AtomicUsize, Ordering},
    mpsc::{SyncSender, sync_channel},
};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod branding;
mod hub;
mod protocol;
mod server_queries;
pub mod tls;
use hub::Hub;
use protocol::parse_client;

const MAX_LINE_BYTES: usize = 512;
const SERVER: &str = "saintircd.local";
const VERSION: &str = branding::VERSION;
/// How many outbound batches may be pending before a slow client is dropped.
///
/// This is a burst allowance, not the memory bound: `MAX_QUEUED_BYTES` is what
/// actually caps memory per session. A shallow value here drops ordinary clients
/// on a busy channel or a loaded machine, where the writer thread can be
/// descheduled for long enough to queue several dozen small frames.
const QUEUE_DEPTH: usize = 512;
/// Default socket write timeout applied to every served connection.
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// Per-session ceiling on unacknowledged outbound bytes. The queue length bound
/// is a batch count, so this is what actually limits memory per slow reader.
const MAX_QUEUED_BYTES: usize = 1 << 20;
/// A session may send this many commands back to back before refill matters.
const FLOOD_BURST: f64 = 60.0;
/// Sustained inbound command rate allowed per session, in commands per second.
/// A client that exceeds it is disconnected instead of being allowed to occupy
/// a session slot indefinitely.
const FLOOD_REFILL_PER_SECOND: f64 = 20.0;

/// The operations a session performs on its transport.
///
/// Plaintext TCP and TLS both implement this, so framing, registration, routing
/// and the writer thread are identical for either transport.
pub trait SessionIo: Send + Sync {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize>;
    fn write_all(&self, buffer: &[u8]) -> io::Result<()>;
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
    /// The configured write timeout, for diagnostics and tests.
    fn write_timeout(&self) -> io::Result<Option<Duration>>;
    /// Signal end of session to the peer. Errors are ignored: the session is
    /// ending either way.
    fn close(&self);
    fn peer(&self) -> Option<SocketAddr>;
}

impl SessionIo for TcpStream {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        io::Read::read(&mut &*self, buffer)
    }

    fn write_all(&self, buffer: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut &*self, buffer)
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        TcpStream::set_read_timeout(self, timeout)
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        TcpStream::set_write_timeout(self, timeout)
    }

    fn write_timeout(&self) -> io::Result<Option<Duration>> {
        TcpStream::write_timeout(self)
    }

    fn close(&self) {
        let _ = self.shutdown(Shutdown::Both);
    }

    fn peer(&self) -> Option<SocketAddr> {
        self.peer_addr().ok()
    }
}

/// Adapts a borrowed session transport to `io::Read` for the framing reader.
struct SessionReader<'a>(&'a dyn SessionIo);

impl Read for SessionReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

#[derive(Clone)]
struct Output {
    socket: Arc<dyn SessionIo>,
    queue: SyncSender<Vec<u8>>,
    overflow: Arc<AtomicU64>,
    queued_bytes: Arc<AtomicUsize>,
    max_queued_bytes: usize,
}

impl Output {
    fn offer(&self, frame: &[u8]) {
        debug_assert!(frame.len() <= MAX_LINE_BYTES);
        self.offer_batch(frame.to_vec());
    }

    fn offer_batch(&self, frames: Vec<u8>) {
        let size = frames.len();
        // The queue bounds how many batches are pending; this bounds how many
        // bytes are, so one slow reader cannot pin memory indefinitely.
        let queued = self.queued_bytes.fetch_add(size, Ordering::Relaxed) + size;
        if queued > self.max_queued_bytes {
            self.queued_bytes.fetch_sub(size, Ordering::Relaxed);
            self.drop_client("queued bytes exceeded the outbound budget");
            return;
        }
        if self.queue.try_send(frames).is_err() {
            self.queued_bytes.fetch_sub(size, Ordering::Relaxed);
            self.drop_client("outbound queue exceeded");
        }
    }

    /// Close a client that cannot keep up, counting and logging the reason.
    fn drop_client(&self, reason: &str) {
        let count = self.overflow.fetch_add(1, Ordering::Relaxed) + 1;
        let peer = self
            .socket
            .peer()
            .map_or_else(|| "unknown".to_owned(), |address| address.to_string());
        eprintln!("Closing {peer}: {reason} (total {count})");
        self.socket.close();
    }
}

struct Registration<'a> {
    server: &'a State,
    id: u64,
    out: Output,
    nick: Option<String>,
    user: Option<String>,
    realname: Vec<u8>,
    reason: String,
    registered: bool,
    cap_pending: bool,
    cap_notify: bool,
    cap_302: bool,
    multi_prefix: bool,
}

impl Registration<'_> {
    fn prefix(&self) -> Option<String> {
        Some(format!(
            "{}!{}@localhost",
            self.nick.as_ref()?,
            self.user.as_ref()?
        ))
    }

    fn target(&self) -> &str {
        self.nick.as_deref().unwrap_or("*")
    }

    /// Send the message of the day as `375`/`372`/`376`, or `422` when there is
    /// none. Art and text lines are prefixed with `- `, the convention clients
    /// use to tell MOTD text apart from a server notice.
    fn send_motd(&self) {
        let motd = self.server.motd.clone();
        if motd.is_empty() {
            self.numeric(422, ":MOTD File is missing");
            return;
        }
        self.numeric(375, &format!(":- {SERVER} Message of the day -"));
        for line in &motd {
            if line.is_empty() {
                self.numeric(372, ":-");
            } else {
                self.numeric(372, &format!(":- {line}"));
            }
        }
        self.numeric(376, ":End of MOTD command");
    }

    fn numeric(&self, code: u16, args: &str) {
        self.out
            .offer(format!(":{SERVER} {code:03} {} {args}\r\n", self.target()).as_bytes());
    }

    fn cap_reply(&self, action: &str, payload: &[u8]) {
        let mut frame = format!(":{SERVER} CAP {} {action} :", self.target()).into_bytes();
        if frame.len() + payload.len() + 2 > MAX_LINE_BYTES {
            self.numeric(417, ":Capability list too long");
            return;
        }
        frame.extend_from_slice(payload);
        frame.extend_from_slice(b"\r\n");
        self.out.offer(&frame);
    }

    fn cap(&mut self, params: &[&[u8]]) {
        let Some(sub) = params.first() else {
            self.numeric(461, "CAP :Not enough parameters");
            return;
        };
        if sub.eq_ignore_ascii_case(b"LS") {
            self.cap_pending |= !self.registered;
            self.cap_302 |= params
                .get(1)
                .and_then(|v| std::str::from_utf8(v).ok())
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|v| v >= 302);
            self.cap_notify |= self.cap_302;
            self.cap_reply("LS", b"multi-prefix cap-notify");
        } else if sub.eq_ignore_ascii_case(b"LIST") {
            self.cap_reply(
                "LIST",
                match (self.multi_prefix, self.cap_notify) {
                    (true, true) => b"multi-prefix cap-notify",
                    (true, false) => b"multi-prefix",
                    (false, true) => b"cap-notify",
                    (false, false) => b"",
                },
            );
        } else if sub.eq_ignore_ascii_case(b"REQ") {
            self.cap_pending |= !self.registered;
            if let [_, request] = params {
                let mut multi = self.multi_prefix;
                let mut notify = self.cap_notify;
                let mut capabilities = request
                    .split(|&byte| byte == b' ')
                    .filter(|token| !token.is_empty())
                    .peekable();
                let valid = capabilities.peek().is_some()
                    && capabilities.all(|token| {
                        match token {
                            b"multi-prefix" => multi = true,
                            b"-multi-prefix" => multi = false,
                            b"cap-notify" => notify = true,
                            b"-cap-notify" if !self.cap_302 => notify = false,
                            _ => return false,
                        }
                        true
                    });
                if valid
                    && request.len()
                        <= MAX_LINE_BYTES
                            - (SERVER.len() + self.target().len() + b": CAP  ACK :\r\n".len())
                {
                    self.multi_prefix = multi;
                    self.cap_notify = notify;
                    self.cap_reply("ACK", request);
                } else {
                    self.cap_reply("NAK", request);
                }
            } else {
                self.numeric(461, "CAP :Not enough parameters");
            }
        } else if sub.eq_ignore_ascii_case(b"END") {
            self.cap_pending = false;
        } else {
            let invalid = std::str::from_utf8(sub)
                .ok()
                .filter(|s| s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphabetic()))
                .unwrap_or("*");
            self.numeric(410, &format!("{invalid} :Invalid CAP subcommand"));
        }
    }

    fn lusers(&self, users: usize, rooms: usize) {
        self.numeric(
            251,
            &format!(":There are {users} users and 0 services on 1 server"),
        );
        self.numeric(254, &format!("{rooms} :channels formed"));
        self.numeric(255, &format!(":I have {users} clients and 1 server"));
    }

    fn welcome(&self, prefix: &str, counts: (usize, usize)) {
        self.numeric(
            1,
            &format!(":Welcome to the Internet Relay Network {prefix}"),
        );
        self.numeric(
            2,
            &format!(":Your host is {SERVER}, running version {VERSION}"),
        );
        let started = self
            .server
            .started
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.numeric(
            3,
            &format!(":This server was started at Unix time {started}"),
        );
        self.numeric(4, &format!("{SERVER} {VERSION} - biklmntov ov"));
        self.numeric(5, "CASEMAPPING=rfc1459 CHANTYPES=# NICKLEN=9 CHANNELLEN=50 TOPICLEN=350 PREFIX=(ov)@+ CHANMODES=b,k,l,imnt MODES=1 MAXLIST=b:32 :are supported by this server");
        self.lusers(counts.0, counts.1);
        self.send_motd();
    }

    fn reserve_nick(&mut self, nick: &str, old_prefix: Option<&str>) -> bool {
        let key = fold(nick);
        let old = self.nick.as_deref().map(fold);
        let mut shared = self.server.shared();
        if old.as_ref() != Some(&key) {
            if !shared.nicks.insert(key) {
                return false;
            }
            if let Some(previous) = old {
                shared.nicks.remove(&previous);
            }
        }
        self.nick = Some(nick.to_owned());
        if let Some(prefix) = old_prefix {
            shared.hub.rename(self.id, prefix, nick);
        }
        true
    }
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut shared = self.server.shared();
        if self.registered
            && let Some(prefix) = self.prefix()
        {
            shared.hub.leave(self.id, &prefix, &self.reason);
        }
        if let Some(nick) = &self.nick {
            shared.nicks.remove(&fold(nick));
        }
    }
}

fn fold(name: &str) -> String {
    name.chars()
        .map(|ch| match ch {
            '[' => '{',
            ']' => '}',
            '\\' => '|',
            '~' => '^',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

fn valid_nick(nick: &[u8]) -> bool {
    let special = |byte| matches!(byte, b'['..=b'`' | b'{'..=b'}');
    let initial = |byte: u8| byte.is_ascii_alphabetic() || special(byte);
    nick.split_first().is_some_and(|(&first, rest)| {
        nick.len() <= 9
            && initial(first)
            && rest
                .iter()
                .all(|&byte| initial(byte) || byte.is_ascii_digit() || byte == b'-')
    })
}

fn valid_user(user: &[u8]) -> bool {
    (1..=32).contains(&user.len())
        && user
            .iter()
            .all(|&byte| byte.is_ascii_graphic() && !matches!(byte, b'!' | b'@' | b':'))
}

fn valid_channel(name: &[u8]) -> bool {
    (2..=50).contains(&name.len())
        && name[0] == b'#'
        && name[1..]
            .iter()
            .all(|&b| b.is_ascii_graphic() && !matches!(b, b',' | b':'))
}

struct State {
    ids: AtomicU64,
    shared: Mutex<Shared>,
    started: SystemTime,
    uptime: Instant,
    queue_depth: usize,
    poison_recoveries: AtomicU64,
    queue_overflows: Arc<AtomicU64>,
    flood_disconnects: Arc<AtomicU64>,
    flood_capacity: f64,
    flood_refill_per_second: f64,
    max_queued_bytes: usize,
    motd: Vec<String>,
    registration_timeout: Duration,
    idle_timeout: Duration,
    pong_timeout: Duration,
}

impl State {
    /// Take the shared-state lock, surviving a lock poisoned by an earlier
    /// panic. Recovering keeps one bad session from ending the process through
    /// a second panic during unwinding; the event is counted and logged.
    fn shared(&self) -> MutexGuard<'_, Shared> {
        match self.shared.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                let count = self.poison_recoveries.fetch_add(1, Ordering::Relaxed) + 1;
                eprintln!(
                    "Recovered shared state after a panic (total {count}); \
                     room and nickname state may be inconsistent"
                );
                poisoned.into_inner()
            }
        }
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            ids: AtomicU64::new(0),
            shared: Mutex::default(),
            started: SystemTime::now(),
            uptime: Instant::now(),
            queue_depth: QUEUE_DEPTH,
            poison_recoveries: AtomicU64::new(0),
            queue_overflows: Arc::new(AtomicU64::new(0)),
            flood_disconnects: Arc::new(AtomicU64::new(0)),
            max_queued_bytes: MAX_QUEUED_BYTES,
            motd: branding::motd(false),
            flood_capacity: FLOOD_BURST,
            flood_refill_per_second: FLOOD_REFILL_PER_SECOND,
            registration_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(120),
            pong_timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Default)]
struct Shared {
    nicks: HashSet<String>,
    hub: Hub,
}

/// Shared nickname and room state for overlapping connections.
#[derive(Default, Clone)]
pub struct Server(Arc<State>);

impl Server {
    /// Override loopback session timers, for example for integration tests.
    pub fn with_timeouts(registration: Duration, idle: Duration, pong: Duration) -> Self {
        Self(Arc::new(State {
            registration_timeout: registration,
            idle_timeout: idle,
            pong_timeout: pong,
            ..State::default()
        }))
    }

    /// Override the inbound command-rate limit for a session, for tests that
    /// need a deterministic flood cut-off.
    pub fn with_flood_limits(burst: f64, refill_per_second: f64) -> Self {
        Self(Arc::new(State {
            flood_capacity: burst,
            flood_refill_per_second: refill_per_second,
            ..State::default()
        }))
    }

    /// Serve an ASCII-only wordmark, for clients that mangle block characters.
    pub fn with_plain_art() -> Self {
        Self(Arc::new(State {
            motd: branding::motd(true),
            ..State::default()
        }))
    }

    /// Replace the message of the day with the given lines.
    pub fn with_motd(lines: Vec<String>) -> Self {
        Self(Arc::new(State {
            motd: lines,
            ..State::default()
        }))
    }

    /// Serve `422` instead of a message of the day.
    pub fn without_motd() -> Self {
        Self::with_motd(Vec::new())
    }

    /// The message of the day currently in effect.
    pub fn motd(&self) -> &[String] {
        &self.0.motd
    }

    /// Override the per-session ceiling on unacknowledged outbound bytes.
    pub fn with_outbound_byte_budget(bytes: usize) -> Self {
        Self(Arc::new(State {
            max_queued_bytes: bytes,
            ..State::default()
        }))
    }

    /// Number of sessions disconnected for exceeding the inbound rate limit.
    pub fn flood_disconnects(&self) -> u64 {
        self.0.flood_disconnects.load(Ordering::Relaxed)
    }

    /// Sessions closed because their outbound queue or byte budget was exceeded.
    pub fn queue_overflows(&self) -> u64 {
        self.0.queue_overflows.load(Ordering::Relaxed)
    }

    /// Times the shared-state lock was recovered after a panic.
    pub fn poison_recoveries(&self) -> u64 {
        self.0.poison_recoveries.load(Ordering::Relaxed)
    }

    /// One-line counter summary for operator logs.
    pub fn counters(&self) -> String {
        format!(
            "flood_disconnects={} queue_overflows={} poison_recoveries={}",
            self.flood_disconnects(),
            self.queue_overflows(),
            self.poison_recoveries()
        )
    }

    #[cfg(test)]
    fn poison_shared_state(&self) {
        let _guard = self.0.shared();
        panic!("test-induced panic while holding shared state");
    }

    /// Serve one plaintext TCP connection.
    pub fn serve(&self, stream: TcpStream) -> io::Result<()> {
        self.serve_session(Arc::new(stream))
    }

    /// Serve one connection over the given transport.
    ///
    /// The write timeout is applied here so every caller gets it, not just
    /// `main`. For plaintext TCP the transport shares the same underlying
    /// socket as the accepted stream, so one timeout setting covers both the
    /// reader and the writer thread (probed on Windows: a clone reports the
    /// timeout and a blocked write through it returns `TimedOut`).
    pub fn serve_session(&self, socket: Arc<dyn SessionIo>) -> io::Result<()> {
        socket.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let (queue, receiver) = sync_channel::<Vec<u8>>(self.0.queue_depth);
        // The byte budget is per session, not per server: one slow reader must
        // not consume another session's allowance.
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        thread::scope(|scope| {
            let writer_socket = Arc::clone(&socket);
            let writer_bytes = Arc::clone(&queued_bytes);
            let writer = thread::Builder::new().spawn_scoped(scope, move || {
                for frame in receiver {
                    // The bytes are accounted when queued and released once they
                    // have actually reached the socket.
                    writer_bytes.fetch_sub(frame.len(), Ordering::Relaxed);
                    if let Err(error) = writer_socket.write_all(&frame) {
                        writer_socket.close();
                        return Err(error);
                    }
                }
                Ok(())
            })?;
            let session_socket = Arc::clone(&socket);
            let result = serve(
                &self.0,
                &*socket,
                Output {
                    socket: session_socket,
                    queue,
                    overflow: Arc::clone(&self.0.queue_overflows),
                    queued_bytes: Arc::clone(&queued_bytes),
                    max_queued_bytes: self.0.max_queued_bytes,
                },
            );
            // A panicked writer thread is reported as a session error rather
            // than propagated as a panic in the accept path.
            match (result, writer.join()) {
                (Err(error), _) => Err(error),
                (Ok(()), Ok(Ok(()))) => Ok(()),
                (Ok(()), Ok(Err(error))) => Err(error),
                (Ok(()), Err(_)) => Err(io::Error::other("socket writer thread panicked")),
            }
        })
    }
}

/// Serve one connected socket with isolated state.
pub fn serve_connection(stream: TcpStream) -> io::Result<()> {
    Server::default().serve(stream)
}

enum Frame {
    Complete,
    Eof,
    Timeout,
}

fn read_frame(
    reader: &mut BufReader<SessionReader<'_>>,
    line: &mut Vec<u8>,
    deadline: Instant,
) -> io::Result<Frame> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Frame::Timeout);
        }
        if reader.buffer().is_empty() {
            reader
                .get_ref()
                .0
                .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))?;
        }
        let bytes = match reader.fill_buf() {
            Ok([]) if line.is_empty() => return Ok(Frame::Eof),
            Ok([]) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "incomplete IRC line",
                ));
            }
            Ok(bytes) => bytes,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(err) => return Err(err),
        };
        let count = bytes.len().min(MAX_LINE_BYTES - line.len());
        let end = bytes[..count].iter().position(|&byte| byte == b'\n');
        let used = end.map_or(count, |i| i + 1);
        line.extend_from_slice(&bytes[..used]);
        reader.consume(used);
        if end.is_some() {
            return Ok(Frame::Complete);
        }
        if line.len() == MAX_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected CRLF within 512 bytes",
            ));
        }
    }
}

fn serve(server: &State, stream: &dyn SessionIo, out: Output) -> io::Result<()> {
    let mut reader = BufReader::with_capacity(MAX_LINE_BYTES, SessionReader(stream));
    let mut line = Vec::with_capacity(MAX_LINE_BYTES);
    let mut reg = Registration {
        server,
        out,
        id: server.ids.fetch_add(1, Ordering::Relaxed),
        nick: None,
        user: None,
        realname: Vec::new(),
        reason: "Connection closed".to_owned(),
        registered: false,
        cap_pending: false,
        cap_notify: false,
        cap_302: false,
        multi_prefix: false,
    };
    let mut deadline = Instant::now() + server.registration_timeout;
    let mut sequence = 0_u64;
    let mut pending: Option<String> = None;
    let mut allowance = server.flood_capacity;
    let mut allowance_at = Instant::now();
    loop {
        match read_frame(&mut reader, &mut line, deadline)? {
            Frame::Eof => return Ok(()),
            Frame::Timeout if !reg.registered || pending.is_some() => {
                reg.reason = if reg.registered {
                    "Ping timeout"
                } else {
                    "Registration timeout"
                }
                .to_owned();
                reg.out
                    .offer(format!("ERROR :{}\r\n", reg.reason).as_bytes());
                return Ok(());
            }
            Frame::Timeout => {
                sequence += 1;
                let token = format!("saint-{}-{sequence}", reg.id);
                reg.out.offer(format!("PING :{token}\r\n").as_bytes());
                pending = Some(token);
                deadline = Instant::now() + server.pong_timeout;
                continue;
            }
            Frame::Complete => {}
        }
        let message = line.strip_suffix(b"\r\n").ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "expected CRLF within 512 bytes")
        })?;
        if message.contains(&b'\r') || message.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid IRC line",
            ));
        }
        let Some(message) = parse_client(message) else {
            line.clear();
            continue;
        };
        // Inbound rate limit: a client that floods is disconnected rather than
        // allowed to hold a session slot and a share of the state lock.
        let now = Instant::now();
        allowance = (allowance
            + now.duration_since(allowance_at).as_secs_f64() * server.flood_refill_per_second)
            .min(server.flood_capacity);
        allowance_at = now;
        if allowance < 1.0 {
            server.flood_disconnects.fetch_add(1, Ordering::Relaxed);
            reg.reason = "Excess flood".to_owned();
            reg.out.offer(b"ERROR :Excess flood\r\n");
            return Ok(());
        }
        allowance -= 1.0;

        let command = message.command;
        let params = message.params.as_slice();
        let before = if reg.registered { reg.prefix() } else { None };
        if command.eq_ignore_ascii_case(b"PONG") {
            if pending
                .as_ref()
                .is_some_and(|token| params.last() == Some(&token.as_bytes()))
            {
                pending = None;
            }
        } else if command.eq_ignore_ascii_case(b"CAP") {
            reg.cap(params);
        } else if command.eq_ignore_ascii_case(b"PING") {
            if let Some(token) = params.first().filter(|token| !token.is_empty()) {
                let mut response = Vec::with_capacity(MAX_LINE_BYTES);
                if b"PONG :\r\n".len() + token.len() > MAX_LINE_BYTES {
                    response.extend_from_slice(b"PONG ");
                } else {
                    response.extend_from_slice(b"PONG :");
                }
                response.extend_from_slice(token);
                response.extend_from_slice(b"\r\n");
                reg.out.offer(&response);
            } else {
                reg.numeric(409, ":No origin specified");
            }
        } else if command.eq_ignore_ascii_case(b"NICK") {
            match params.first().filter(|nick| !nick.is_empty()) {
                None => reg.numeric(431, ":No nickname given"),
                Some(nick) if valid_nick(nick) => {
                    let nick = std::str::from_utf8(nick).expect("validated ASCII");
                    if reg.target() != nick && !reg.reserve_nick(nick, before.as_deref()) {
                        reg.numeric(433, &format!("{nick} :Nickname is already in use"));
                    }
                }
                Some(_) => reg.numeric(432, "* :Erroneous nickname"),
            }
        } else if command.eq_ignore_ascii_case(b"USER") {
            if before.is_some() {
                reg.numeric(462, ":You already registered");
            } else if let [user, mode, _unused, realname] = params
                && valid_user(user)
                && realname.len() <= 128
                && !mode.is_empty()
                && mode.iter().all(u8::is_ascii_digit)
            {
                reg.user = Some(
                    std::str::from_utf8(user)
                        .expect("validated ASCII")
                        .to_owned(),
                );
                reg.realname = realname.to_vec();
            } else {
                reg.numeric(461, "USER :Invalid or missing parameters");
            }
        } else if command.eq_ignore_ascii_case(b"QUIT") {
            reg.reason = format!(
                "Quit: {}",
                String::from_utf8_lossy(params.first().copied().unwrap_or_default())
            );
            reg.out.offer(b"ERROR :Closing Link\r\n");
            return Ok(());
        } else if let Some(query) = server_queries::Query::parse(command) {
            if reg.registered {
                query.reply(&reg, params);
            } else {
                reg.numeric(451, ":You have not registered");
            }
        } else if [
            b"JOIN".as_slice(),
            b"PRIVMSG",
            b"NOTICE",
            b"PART",
            b"LIST",
            b"TOPIC",
            b"NAMES",
            b"MODE",
            b"WHO",
            b"WHOIS",
            b"MOTD",
            b"LUSERS",
            b"VERSION",
            b"AWAY",
            b"ISON",
            b"USERHOST",
            b"INVITE",
            b"KICK",
        ]
        .iter()
        .any(|name| command.eq_ignore_ascii_case(name))
        {
            if let Some(prefix) = &before {
                chat(&reg, prefix, command, params);
            } else if !command.eq_ignore_ascii_case(b"NOTICE") {
                reg.numeric(451, ":You have not registered");
            }
        } else {
            let command = ascii(command);
            let command = if command.len() <= 32 { command } else { "*" };
            reg.numeric(421, &format!("{command} :Unknown command"));
        }
        if !reg.registered
            && !reg.cap_pending
            && let Some(prefix) = reg.prefix()
        {
            let mut shared = server.shared();
            shared.hub.add(
                reg.id,
                reg.target().to_owned(),
                reg.user.clone().expect("registered user"),
                std::mem::take(&mut reg.realname),
                reg.out.clone(),
            );
            reg.registered = true;
            reg.welcome(&prefix, shared.hub.counts());
        }
        if reg.registered && pending.is_none() {
            deadline = Instant::now() + server.idle_timeout;
        }
        line.clear();
    }
}

fn ascii(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("validated ASCII")
}

fn channel_list(parameter: &[u8]) -> Option<Vec<&str>> {
    let mut channels = Vec::new();
    for field in parameter.split(|&b| b == b',') {
        if channels.len() == 16 || !valid_channel(field) {
            return None;
        }
        channels.push(ascii(field));
    }
    Some(channels)
}

fn chat(reg: &Registration<'_>, prefix: &str, command: &[u8], params: &[&[u8]]) {
    let mut shared = reg.server.shared();
    let hub = &mut shared.hub;
    if command.eq_ignore_ascii_case(b"KICK") {
        match params {
            [name, nick, ..] if params.len() <= 3 && valid_channel(name) && valid_nick(nick) => {
                if let Err((code, args)) = hub.kick(
                    reg.id,
                    prefix,
                    ascii(name),
                    ascii(nick),
                    params.get(2).copied(),
                ) {
                    reg.numeric(code, &args);
                }
            }
            _ => reg.numeric(461, "KICK :Expected a channel and nickname"),
        }
    } else if command.eq_ignore_ascii_case(b"INVITE") {
        match params {
            [nick, name] if valid_nick(nick) && valid_channel(name) => {
                if let Err((code, args)) = hub.invite(reg.id, prefix, ascii(nick), ascii(name)) {
                    reg.numeric(code, &args);
                }
            }
            _ => reg.numeric(461, "INVITE :Expected a nickname and channel"),
        }
    } else if command.eq_ignore_ascii_case(b"AWAY") {
        match params {
            [] | [b""] => {
                hub.away(reg.id, b"");
                reg.numeric(305, ":You are no longer marked as being away");
            }
            [text] if text.len() <= 250 => {
                hub.away(reg.id, text);
                reg.numeric(306, ":You have been marked as being away");
            }
            _ => reg.numeric(417, ":Expected one away message of at most 250 bytes"),
        }
    } else if command.eq_ignore_ascii_case(b"ISON") || command.eq_ignore_ascii_case(b"USERHOST") {
        let userhost = command.eq_ignore_ascii_case(b"USERHOST");
        let limit = if userhost { 5 } else { 15 };
        let nicks: Vec<_> = params
            .iter()
            .flat_map(|p| p.split(|&b| b == b' '))
            .filter(|p| !p.is_empty())
            .collect();
        if nicks.is_empty() || nicks.len() > limit || !nicks.iter().all(|nick| valid_nick(nick)) {
            let name = if userhost { "USERHOST" } else { "ISON" };
            reg.numeric(461, &format!("{name} :Expected up to {limit} nicknames"));
        } else {
            let nicks: Vec<_> = nicks.into_iter().map(ascii).collect();
            hub.presence(reg.id, &nicks, userhost);
        }
    } else if command.eq_ignore_ascii_case(b"MOTD") {
        reg.send_motd();
    } else if command.eq_ignore_ascii_case(b"VERSION") {
        reg.numeric(351, &format!("{VERSION} {SERVER} :SaintIRCd"));
    } else if command.eq_ignore_ascii_case(b"LUSERS") {
        let (users, rooms) = hub.counts();
        reg.lusers(users, rooms);
    } else if command.eq_ignore_ascii_case(b"MODE") {
        match params {
            [name] if valid_channel(name) => {
                let name = ascii(name);
                if let Some((display, modes)) = hub.channel_modes(reg.id, name) {
                    reg.numeric(324, &format!("{display} {modes}"));
                } else {
                    reg.numeric(403, &format!("{name} :No such channel"));
                }
            }
            [name] if valid_nick(name) && fold(ascii(name)) == fold(reg.target()) => {
                reg.numeric(221, "+")
            }
            [name] if valid_nick(name) => reg.numeric(502, ":Cannot view mode for other users"),
            [name, mode, ..]
                if params.len() <= 3
                    && valid_channel(name)
                    && mode.is_ascii()
                    && params.get(2).is_none_or(|argument| argument.is_ascii()) =>
            {
                if let Err((code, args)) = hub.change_mode(
                    reg.id,
                    prefix,
                    ascii(name),
                    ascii(mode),
                    params.get(2).map(|nick| ascii(nick)),
                ) {
                    reg.numeric(code, &args);
                }
            }
            [] => reg.numeric(461, "MODE :Not enough parameters"),
            _ => reg.numeric(481, ":Mode changes are not supported"),
        }
    } else if command.eq_ignore_ascii_case(b"NAMES") {
        match params {
            [] => hub.names(reg.id, "*", reg.multi_prefix),
            [names] => match channel_list(names) {
                Some(channels) => {
                    for name in channels {
                        hub.names(reg.id, name, reg.multi_prefix);
                    }
                }
                None => reg.numeric(461, "NAMES :Expected a channel list"),
            },
            _ => reg.numeric(461, "NAMES :Expected a channel list"),
        }
    } else if command.eq_ignore_ascii_case(b"WHO") {
        match params {
            [] => hub.who(reg.id, "0", reg.multi_prefix),
            [mask] if valid_channel(mask) || valid_nick(mask) || matches!(*mask, b"0" | b"*") => {
                hub.who(reg.id, ascii(mask), reg.multi_prefix)
            }
            _ => reg.numeric(461, "WHO :Expected one channel or nickname"),
        }
    } else if command.eq_ignore_ascii_case(b"WHOIS") {
        match params {
            [nick] if valid_nick(nick) => hub.whois(reg.id, ascii(nick), reg.multi_prefix),
            [server, nick]
                if server.eq_ignore_ascii_case(SERVER.as_bytes()) && valid_nick(nick) =>
            {
                hub.whois(reg.id, ascii(nick), reg.multi_prefix)
            }
            [] => reg.numeric(431, ":No nickname given"),
            _ => reg.numeric(461, "WHOIS :Expected one local nickname"),
        }
    } else if command.eq_ignore_ascii_case(b"TOPIC") {
        match params {
            [name, ..] if params.len() <= 2 && valid_channel(name) => {
                let name = std::str::from_utf8(name).expect("validated ASCII");
                if let Err(code) = hub.topic(reg.id, prefix, name, params.get(1).copied()) {
                    let text = match code {
                        403 => "No such channel",
                        442 => "You're not on that channel",
                        482 => "You're not channel operator",
                        _ => "Topic exceeds 350 bytes",
                    };
                    reg.numeric(code, &format!("{name} :{text}"));
                }
            }
            [] => reg.numeric(461, "TOPIC :Not enough parameters"),
            _ => reg.numeric(403, "* :Unsupported channel name or TOPIC form"),
        }
    } else if command.eq_ignore_ascii_case(b"LIST") {
        match params {
            [] => hub.list(reg.id, &[]),
            [names] => match channel_list(names) {
                Some(channels) => hub.list(reg.id, &channels),
                None => reg.numeric(461, "LIST :Expected a channel list"),
            },
            _ => reg.numeric(461, "LIST :Expected a channel list"),
        }
    } else if command.eq_ignore_ascii_case(b"PART") {
        match params {
            [names, ..] if params.len() <= 2 => {
                if let Some(channels) = channel_list(names) {
                    for name in channels {
                        if let Err(code) = hub.part(reg.id, prefix, name, params.get(1).copied()) {
                            let text = match code {
                                403 => "No such channel",
                                442 => "You're not on that channel",
                                _ => "Message too long after adding sender prefix",
                            };
                            reg.numeric(code, &format!("{name} :{text}"));
                        }
                    }
                } else {
                    reg.numeric(403, "* :Unsupported channel name or PART form");
                }
            }
            [] => reg.numeric(461, "PART :Not enough parameters"),
            _ => reg.numeric(403, "* :Unsupported channel name or PART form"),
        }
    } else if command.eq_ignore_ascii_case(b"JOIN") {
        match params {
            [b"0"] => hub.part_all(reg.id, prefix),
            [names, ..] if params.len() <= 2 => {
                if let Some(channels) = channel_list(names) {
                    let mut keys = params
                        .get(1)
                        .into_iter()
                        .flat_map(|keys| keys.split(|&b| b == b','));
                    for name in channels {
                        let key = keys.next().filter(|key| !key.is_empty());
                        if let Err(code) = hub.join(reg.id, prefix, name, key, reg.multi_prefix) {
                            let text = match code {
                                471 => "Cannot join channel (+l)",
                                473 => "Cannot join channel (+i)",
                                474 => "Cannot join channel (+b)",
                                475 => "Cannot join channel (+k)",
                                _ => "Too many channels",
                            };
                            reg.numeric(code, &format!("{name} :{text}"));
                        }
                    }
                } else {
                    reg.numeric(403, "* :Unsupported channel name or JOIN form");
                }
            }
            [] => reg.numeric(461, "JOIN :Not enough parameters"),
            _ => reg.numeric(403, "* :Unsupported channel name or JOIN form"),
        }
    } else {
        let notice = command.eq_ignore_ascii_case(b"NOTICE");
        let error = |code, args: &str| {
            if !notice {
                reg.numeric(code, args);
            }
        };
        let Some(target) = params.first().filter(|target| !target.is_empty()) else {
            error(411, ":No recipient given (PRIVMSG)");
            return;
        };
        let Some(body) = params.get(1).filter(|text| !text.is_empty()) else {
            error(412, ":No text to send");
            return;
        };
        let targets: Vec<_> = target.split(|&b| b == b',').collect();
        if targets.len() > 16 {
            error(407, "* :Too many targets");
            return;
        }
        let mut delivered = HashSet::new();
        for target in targets {
            if !valid_nick(target) && !valid_channel(target) {
                error(
                    if target.starts_with(b"#") { 403 } else { 401 },
                    "* :No such nick or channel",
                );
                continue;
            }
            let target = ascii(target);
            if !delivered.insert(fold(target)) {
                continue;
            }
            if let Err(code) = hub.message(
                reg.id,
                prefix,
                target,
                body,
                if notice { "NOTICE" } else { "PRIVMSG" },
            ) {
                let text = match code {
                    401 => "No such nick",
                    403 => "No such channel",
                    404 => "Cannot send to channel",
                    _ => "Message too long after adding sender prefix",
                };
                error(code, &format!("{target} :{text}"));
            }
        }
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use std::net::TcpListener;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        for stream in [&client, &server] {
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
        }
        (client, server)
    }

    /// A panic inside one session while it holds shared state must not become a
    /// process-wide abort through a second panic in `Drop` during unwinding.
    #[test]
    fn a_poisoned_lock_does_not_abort_the_server() {
        let server = Server::default();
        let victim = server.clone();
        let panicked = thread::spawn(move || victim.poison_shared_state())
            .join()
            .is_err();
        assert!(panicked, "the induced panic must unwind its thread");

        // The lock is now poisoned. A real session must still register, and its
        // `Registration` is dropped when the session ends, exercising the
        // cleanup path that previously re-panicked.
        let (client, socket) = pair();
        client
            .write_all(b"NICK Survivor\r\nUSER sailor 0 * :Still Here\r\n")
            .unwrap();
        let stream = socket.try_clone().unwrap();
        let worker = thread::spawn(move || server.clone().serve(socket));
        let mut reply = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let mut buffer = [0u8; 256];
            let read = client.read(&mut buffer).unwrap();
            if read == 0 {
                break;
            }
            reply.extend_from_slice(&buffer[..read]);
            if reply.windows(4).any(|window| window == b" 001") {
                break;
            }
        }
        assert!(
            String::from_utf8_lossy(&reply).contains(" 001 Survivor "),
            "a poisoned lock must not stop new registration: {reply:?}"
        );
        client.shutdown(Shutdown::Both).unwrap();
        // The point is that the session thread does not unwind: a panic there
        // would surface as an `Err` from `join`. The inner `Result` may be an
        // I/O error because the client has just gone away.
        let outcome = worker.join().expect("session thread must not panic");
        println!("session after a poisoned lock: {outcome:?}");
        drop(stream);
    }

    #[test]
    fn the_poisoned_lock_is_counted() {
        let server = Server::default();
        let victim = server.clone();
        assert!(
            thread::spawn(move || victim.poison_shared_state())
                .join()
                .is_err()
        );
        assert_eq!(
            server.poison_recoveries(),
            0,
            "no lock taken since the panic"
        );
        // The next lock attempt recovers the poisoned state and counts it.
        drop(server.0.shared());
        assert_eq!(server.poison_recoveries(), 1, "recovery is counted once");
        drop(server.0.shared());
        assert_eq!(
            server.poison_recoveries(),
            2,
            "state stays usable afterwards"
        );
    }

    /// A frame larger than the session's byte budget closes that client even
    /// when the queue itself would have accepted it.
    #[test]
    fn an_oversized_backlog_closes_the_client() {
        let (client, server_side) = pair();
        let overflow = Arc::new(AtomicU64::new(0));
        let (queue, _idle_receiver) = sync_channel::<Vec<u8>>(8);
        let output = Output {
            socket: Arc::new(server_side) as Arc<dyn SessionIo>,
            queue,
            overflow: Arc::clone(&overflow),
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            max_queued_bytes: 16,
        };

        output.offer_batch(vec![b'x'; 32]);

        assert_eq!(overflow.load(Ordering::Relaxed), 1);
        assert_eq!(
            output.queued_bytes.load(Ordering::Relaxed),
            0,
            "a refused batch must not stay accounted"
        );
        let mut buffer = [0u8; 1];
        assert_eq!(client.read(&mut buffer).unwrap(), 0);
    }

    /// A full outbound queue must close that one client and count the event.
    #[test]
    fn a_full_outbound_queue_closes_the_client() {
        let (client, _server_side) = pair();
        let overflow = Arc::new(AtomicU64::new(0));
        let (queue, _idle_receiver) = sync_channel::<Vec<u8>>(0);
        let output = Output {
            socket: Arc::new(_server_side) as Arc<dyn SessionIo>,
            queue,
            overflow: Arc::clone(&overflow),
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            max_queued_bytes: MAX_QUEUED_BYTES,
        };

        output.offer_batch(b"PING :test\r\n".to_vec());

        assert_eq!(
            overflow.load(Ordering::Relaxed),
            1,
            "the overflow is counted"
        );
        let mut buffer = [0u8; 1];
        assert_eq!(
            client.read(&mut buffer).unwrap(),
            0,
            "the peer must observe EOF instead of a stalled session"
        );
    }
}

#[cfg(test)]
mod write_timeout_tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    #[test]
    fn shared_serve_path_applies_the_default_write_timeout() {
        let server = Server::default();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (socket, _) = listener.accept().unwrap();
        // The transport handed to the session layer is the one that must be
        // configured: a `TcpStream` clone reports its own cached value, while
        // the kernel option the write actually observes is per socket.
        let served: Arc<dyn SessionIo> = Arc::new(socket.try_clone().unwrap());

        thread::scope(|scope| {
            let serving = Arc::clone(&served);
            let worker = scope.spawn(|| server.serve_session(serving));

            // Synchronize on the ordinary PING reply so the shared serve path
            // has configured the transport before we inspect it.
            client.write_all(b"PING :sync\r\n").unwrap();
            let mut reply = [0u8; b"PONG :sync\r\n".len()];
            client.read_exact(&mut reply).unwrap();
            assert_eq!(&reply, b"PONG :sync\r\n");

            let configured = served.write_timeout().unwrap();

            // Tear the session down before asserting so a failing check can
            // never leak the worker.
            drop(client);
            worker.join().unwrap().unwrap();

            assert_eq!(configured, Some(WRITE_TIMEOUT));
        });
    }
}
