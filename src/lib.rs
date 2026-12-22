use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc::{SyncSender, sync_channel},
};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

mod hub;
mod protocol;
use hub::Hub;
use protocol::parse_client;

const MAX_LINE_BYTES: usize = 512;
const SERVER: &str = "saintircd.local";
const QUEUE_DEPTH: usize = 64;

#[derive(Clone)]
struct Output {
    socket: Arc<TcpStream>,
    queue: SyncSender<Vec<u8>>,
}

impl Output {
    fn offer(&self, frame: &[u8]) {
        debug_assert!(frame.len() <= MAX_LINE_BYTES);
        self.offer_batch(frame.to_vec());
    }

    fn offer_batch(&self, frames: Vec<u8>) {
        if self.queue.try_send(frames).is_err() {
            let _ = self.socket.shutdown(Shutdown::Both);
        }
    }
}

struct Registration<'a> {
    server: &'a State,
    id: u64,
    out: Output,
    nick: Option<String>,
    user: Option<String>,
    reason: String,
    registered: bool,
    cap_pending: bool,
    cap_notify: bool,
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
            self.cap_notify |= params
                .get(1)
                .and_then(|v| std::str::from_utf8(v).ok())
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|v| v >= 302);
            self.cap_reply("LS", b"");
        } else if sub.eq_ignore_ascii_case(b"LIST") {
            self.cap_reply("LIST", b"");
        } else if sub.eq_ignore_ascii_case(b"REQ") {
            self.cap_pending |= !self.registered;
            if let Some(request) = params.get(1) {
                let action = if self.cap_notify && *request == b"cap-notify" {
                    "ACK"
                } else {
                    "NAK"
                };
                self.cap_reply(action, request);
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

    fn welcome(&self, prefix: &str) {
        let version = concat!("SaintIRCd-", env!("CARGO_PKG_VERSION"));
        self.numeric(
            1,
            &format!(":Welcome to the Internet Relay Network {prefix}"),
        );
        self.numeric(
            2,
            &format!(":Your host is {SERVER}, running version {version}"),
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
        self.numeric(4, &format!("{SERVER} {version} - -"));
        self.numeric(5, "CASEMAPPING=rfc1459 CHANTYPES=# NICKLEN=9 CHANNELLEN=50 TOPICLEN=350 :are supported by this server");
        self.numeric(422, ":MOTD File is missing");
    }

    fn reserve_nick(&mut self, nick: &str, old_prefix: Option<&str>) -> bool {
        let key = fold(nick);
        let old = self.nick.as_deref().map(fold);
        let mut shared = self.server.shared.lock().expect("server state poisoned");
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
        let mut shared = self.server.shared.lock().expect("server state poisoned");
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
}

impl Default for State {
    fn default() -> Self {
        Self {
            ids: AtomicU64::new(0),
            shared: Mutex::default(),
            started: SystemTime::now(),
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
    pub fn serve(&self, stream: TcpStream) -> io::Result<()> {
        let socket = Arc::new(stream.try_clone()?);
        let (queue, receiver) = sync_channel::<Vec<u8>>(QUEUE_DEPTH);
        thread::scope(|scope| {
            let writer_socket = Arc::clone(&socket);
            let writer = thread::Builder::new().spawn_scoped(scope, move || {
                let mut writer = &*writer_socket;
                for frame in receiver {
                    if let Err(error) = writer.write_all(&frame) {
                        let _ = writer_socket.shutdown(Shutdown::Both);
                        return Err(error);
                    }
                }
                Ok(())
            })?;
            let result = serve(&self.0, stream, Output { socket, queue });
            result.and(writer.join().expect("socket writer panicked"))
        })
    }
}

/// Serve one connected socket with isolated state.
pub fn serve_connection(stream: TcpStream) -> io::Result<()> {
    Server::default().serve(stream)
}

fn serve(server: &State, stream: TcpStream, out: Output) -> io::Result<()> {
    let mut reader = BufReader::with_capacity(MAX_LINE_BYTES, stream);
    let mut line = Vec::with_capacity(MAX_LINE_BYTES);
    let mut reg = Registration {
        server,
        out,
        id: server.ids.fetch_add(1, Ordering::Relaxed),
        nick: None,
        user: None,
        reason: "Connection closed".to_owned(),
        registered: false,
        cap_pending: false,
        cap_notify: false,
    };
    loop {
        line.clear();
        if (&mut reader)
            .take(MAX_LINE_BYTES as u64)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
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
            continue;
        };
        let command = message.command;
        let params = message.params.as_slice();
        let before = if reg.registered { reg.prefix() } else { None };
        if command.eq_ignore_ascii_case(b"CAP") {
            reg.cap(params);
        } else if command.eq_ignore_ascii_case(b"PING") {
            if let Some(token) = params.first() {
                let mut response = Vec::with_capacity(MAX_LINE_BYTES);
                if b"PONG :\r\n".len() + token.len() > MAX_LINE_BYTES {
                    response.extend_from_slice(b"PONG ");
                } else {
                    response.extend_from_slice(b"PONG :");
                }
                response.extend_from_slice(token);
                response.extend_from_slice(b"\r\n");
                reg.out.offer(&response);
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
            } else if let [user, mode, _unused, _realname] = params
                && valid_user(user)
                && !mode.is_empty()
                && mode.iter().all(u8::is_ascii_digit)
            {
                reg.user = Some(
                    std::str::from_utf8(user)
                        .expect("validated ASCII")
                        .to_owned(),
                );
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
        } else if [b"JOIN".as_slice(), b"PRIVMSG", b"PART", b"LIST", b"TOPIC"]
            .iter()
            .any(|name| command.eq_ignore_ascii_case(name))
        {
            if let Some(prefix) = &before {
                chat(&reg, prefix, command, params);
            } else {
                reg.numeric(451, ":You have not registered");
            }
        }
        if !reg.registered
            && !reg.cap_pending
            && let Some(prefix) = reg.prefix()
        {
            let mut shared = server.shared.lock().expect("server state poisoned");
            shared
                .hub
                .add(reg.id, reg.target().to_owned(), reg.out.clone());
            reg.registered = true;
            reg.welcome(&prefix);
        }
    }
}

fn chat(reg: &Registration<'_>, prefix: &str, command: &[u8], params: &[&[u8]]) {
    let mut shared = reg.server.shared.lock().expect("server state poisoned");
    let hub = &mut shared.hub;
    if command.eq_ignore_ascii_case(b"TOPIC") {
        match params {
            [name, ..] if params.len() <= 2 && valid_channel(name) => {
                let name = std::str::from_utf8(name).expect("validated ASCII");
                if let Err(code) = hub.topic(reg.id, prefix, name, params.get(1).copied()) {
                    let text = match code {
                        403 => "No such channel",
                        442 => "You're not on that channel",
                        _ => "Topic exceeds 350 bytes",
                    };
                    reg.numeric(code, &format!("{name} :{text}"));
                }
            }
            [] => reg.numeric(461, "TOPIC :Not enough parameters"),
            _ => reg.numeric(403, "* :Unsupported channel name or TOPIC form"),
        }
    } else if command.eq_ignore_ascii_case(b"LIST") {
        if params.is_empty() {
            hub.list(reg.id);
        } else {
            reg.numeric(461, "LIST :Only unfiltered LIST is supported");
        }
    } else if command.eq_ignore_ascii_case(b"PART") {
        match params {
            [name, ..] if params.len() <= 2 && valid_channel(name) => {
                let name = std::str::from_utf8(name).expect("validated ASCII");
                if let Err(code) = hub.part(reg.id, prefix, name, params.get(1).copied()) {
                    let text = match code {
                        403 => "No such channel",
                        442 => "You're not on that channel",
                        _ => "Message too long after adding sender prefix",
                    };
                    reg.numeric(code, &format!("{name} :{text}"));
                }
            }
            [] => reg.numeric(461, "PART :Not enough parameters"),
            _ => reg.numeric(403, "* :Unsupported channel name or PART form"),
        }
    } else if command.eq_ignore_ascii_case(b"JOIN") {
        match params {
            [name] if valid_channel(name) => {
                let name = std::str::from_utf8(name).expect("validated ASCII");
                if let Err(code) = hub.join(reg.id, prefix, name) {
                    reg.numeric(code, &format!("{name} :Too many channels"));
                }
            }
            [] => reg.numeric(461, "JOIN :Not enough parameters"),
            _ => reg.numeric(403, "* :Unsupported channel name or JOIN form"),
        }
    } else {
        let Some(target) = params.first().filter(|target| !target.is_empty()) else {
            reg.numeric(411, ":No recipient given (PRIVMSG)");
            return;
        };
        let Some(body) = params.get(1).filter(|text| !text.is_empty()) else {
            reg.numeric(412, ":No text to send");
            return;
        };
        if !valid_nick(target) && !valid_channel(target) {
            reg.numeric(
                if target.starts_with(b"#") { 403 } else { 401 },
                "* :No such nick or channel",
            );
            return;
        }
        let target = std::str::from_utf8(target).expect("validated ASCII");
        if let Err(code) = hub.message(reg.id, prefix, target, body) {
            let text = match code {
                401 => "No such nick",
                403 => "No such channel",
                404 => "Cannot send to channel",
                _ => "Message too long after adding sender prefix",
            };
            reg.numeric(code, &format!("{target} :{text}"));
        }
    }
}
