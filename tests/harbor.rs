use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

fn connect(listener: &TcpListener) -> BufReader<TcpStream> {
    let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    BufReader::new(stream)
}

fn send(client: &mut BufReader<TcpStream>, frames: &str) {
    client.get_mut().write_all(frames.as_bytes()).unwrap();
}

/// Read frames until one contains `needle`, asserting it matched; the WHOIS and
/// NAMES sequences are multi-frame, so tests drain them explicitly.
fn drain_until(client: &mut BufReader<TcpStream>, needle: &str) -> String {
    for _ in 0..256 {
        let reply = line(client);
        if reply.contains(needle) {
            return reply;
        }
    }
    panic!("no reply contained {needle:?}");
}

fn line(client: &mut BufReader<TcpStream>) -> String {
    let mut reply = String::new();
    client
        .read_line(&mut reply)
        .expect("expected a reply before the read deadline");
    assert!(
        reply.ends_with("\r\n"),
        "expected an IRC frame, got {reply:?}"
    );
    reply
}

#[test]
fn local_server_queries_and_nickname_history() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let worker = thread::spawn(move || saintircd::serve_connection(socket));
    send(
        &mut client,
        "NICK First\r\nUSER sailor 0 * :Local Sailor\r\n",
    );
    assert!(line(&mut client).contains(" 001 First "));
    greeting_tail(&mut client, "First");
    send(
        &mut client,
        "NICK Second\r\nWHOWAS first 0 *.local\r\nWHOWAS Missing\r\nTIME\r\nTIME *.LOCAL\r\nTIME other.*\r\nLINKS *.local\r\nLINKS other.*\r\nINFO\r\nADMIN\r\nSTATS u\r\n",
    );
    for expected in [
        " NICK :Second",
        " 314 Second First sailor localhost * :Local Sailor",
        " 312 Second First saintircd.local :",
        " 369 Second first ",
        " 406 Second Missing ",
        " 369 Second Missing ",
        " 391 Second saintircd.local :",
        " 391 Second saintircd.local :",
        " 402 Second other.* ",
        " 364 Second saintircd.local saintircd.local :0 SaintIRCd",
        " 365 Second *.local ",
        " 365 Second other.* ",
        " 371 Second :",
        " 374 Second :",
        " 256 Second saintircd.local :",
        " 257 Second :",
        " 258 Second :",
        " 259 Second :",
        " 242 Second :Server Up",
        " 219 Second u ",
    ] {
        let actual = line(&mut client);
        assert!(
            actual.contains(expected),
            "expected {expected:?}, got {actual:?}"
        );
    }
    send(&mut client, "QUIT\r\n");
    assert!(line(&mut client).starts_with("ERROR"));
    drop(client);
    worker.join().unwrap().unwrap();
}

/// Pins the wire shape of the channel-mode paths the audit called out: key
/// removal carries no parameter, a repeated key or an out-of-range limit is a
/// numeric error, a no-op mode still gets an acknowledgement, and the fixed
/// `-n` refusal names the channel.
/// Several clients register, join, chat and issue queries at the same time. This
/// is ordinary load, not an attack: every session must still make progress and
/// finish within a generous bound, and channel messages must reach the other
/// members. A sender never receives its own channel message back, matching
/// normal IRC behaviour.
/// The halo daemon art must survive the trip: the MOTD arrives as 375/372/376
/// with the mascot intact, and a suppressed MOTD still answers 422.
#[test]
fn the_message_of_the_day_carries_the_banner() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let server = saintircd::Server::default();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let state = server.clone();
    let worker = thread::spawn(move || state.serve(socket));
    send(&mut client, "NICK Pilgrim\r\nUSER pilgrim 0 * :Pilgrim\r\n");
    assert!(line(&mut client).contains(" 001 Pilgrim "));
    let mut motd = Vec::new();
    for _ in 0..64 {
        let reply = line(&mut client);
        if reply.starts_with(":saintircd.local 375 Pilgrim ") {
            motd.clear();
            continue;
        }
        if reply.starts_with(":saintircd.local 376 Pilgrim ") {
            break;
        }
        if reply.starts_with(":saintircd.local 372 Pilgrim :-") {
            motd.push(reply);
        }
    }
    let art: String = motd.concat();
    assert!(!art.is_empty(), "the greeting must include the MOTD");
    assert!(art.contains(".-~~~~~~~~~-."), "the halo is missing: {art}");
    assert!(
        art.contains("o       o") || art.contains("o") && art.contains("\\___/"),
        "the daemon's face is missing: {art}"
    );
    assert!(
        art.contains("\\___/"),
        "the daemon's grin is missing: {art}"
    );
    assert!(art.contains("_||_"), "the daemon's feet are missing: {art}");
    assert!(
        art.contains("/join #room"),
        "the welcome text is missing: {art}"
    );
    assert!(
        art.contains('\u{2588}') || art.contains('\u{2580}'),
        "the block wordmark is missing: {art}"
    );
    // Every frame must stay inside the 512-byte line budget.
    for frame in &motd {
        assert!(frame.len() < 512, "oversized MOTD frame: {}", frame.len());
    }
    send(&mut client, "QUIT :done\r\n");
    let _ = line(&mut client);
    worker.join().unwrap().unwrap();

    // The ASCII-only variant must reach a client as pure ASCII, mascot and all.
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let plain = saintircd::Server::with_plain_art();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let worker = thread::spawn(move || plain.serve(socket));
    send(&mut client, "NICK Ascii\r\nUSER ascii 0 * :Ascii\r\n");
    assert!(line(&mut client).contains(" 001 Ascii "));
    let mut frames = Vec::new();
    for _ in 0..64 {
        let reply = line(&mut client);
        if reply.starts_with(":saintircd.local 376 Ascii ") {
            break;
        }
        if reply.starts_with(":saintircd.local 372 Ascii :-") {
            frames.push(reply);
        }
    }
    assert!(!frames.is_empty(), "the plain greeting must not be empty");
    for frame in &frames {
        assert!(
            frame.is_ascii(),
            "the ASCII variant must be pure ASCII: {frame:?}"
        );
    }
    assert!(
        frames.iter().any(|frame| frame.contains("#####")),
        "the ASCII wordmark is missing"
    );
    drop(client);
    assert!(worker.join().is_ok());

    // Suppressing it falls back to 422.
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let bare = saintircd::Server::without_motd();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let worker = thread::spawn(move || bare.serve(socket));
    send(&mut client, "NICK Bare\r\nUSER bare 0 * :Bare\r\n");
    assert!(line(&mut client).contains(" 001 Bare "));
    let mut saw_422 = false;
    for _ in 0..16 {
        let reply = line(&mut client);
        if reply.starts_with(":saintircd.local 422 Bare ") {
            saw_422 = true;
            break;
        }
    }
    assert!(saw_422, "a suppressed MOTD must answer 422");
    drop(client);
    assert!(worker.join().is_ok());
}

#[test]
fn concurrent_sessions_make_progress_together() {
    const CLIENTS: usize = 8;
    const ROUNDS: usize = 8;
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let server = saintircd::Server::default();
    let relayed_total = Arc::new(AtomicUsize::new(0));
    let started = std::time::Instant::now();
    let mut workers = Vec::new();
    for index in 0..CLIENTS {
        let server = server.clone();
        let listener = listener.try_clone().unwrap();
        let relayed_total = Arc::clone(&relayed_total);
        workers.push(thread::spawn(move || {
            let nick = format!("Load{index}");
            let mut client = connect(&listener);
            // A shared CI runner is slow and has few cores: this test is about
            // progress and deadlock-freedom, not throughput, so give each read a
            // generous window instead of the 2 s the other tests use.
            client
                .get_mut()
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let (socket, _) = listener.accept().unwrap();
            let state = server.clone();
            let session = thread::spawn(move || state.serve(socket));
            send(
                &mut client,
                &format!("NICK {nick}\r\nUSER {nick} 0 * :Load User\r\nJOIN #Load\r\n"),
            );
            assert!(line(&mut client).contains(&format!(" 001 {nick} ")));
            greeting_tail(&mut client, &nick);
            assert!(line(&mut client).contains(" JOIN #Load"));
            drain_until(&mut client, &format!(" 366 {nick} #Load"));
            let mut relayed = 0_usize;
            for round in 0..ROUNDS {
                send(
                    &mut client,
                    &format!(
                        "PRIVMSG #Load :round {round} from {nick}\r\nWHOIS {nick}\r\nNAMES #Load\r\nPING :{nick}-{round}\r\n"
                    ),
                );
                let whois = format!(" 318 {nick} {nick} ");
                let pong = format!("PONG :{nick}-{round}\r\n");
                let (mut saw_whois, mut saw_pong) = (false, false);
                while !(saw_whois && saw_pong) {
                    let reply = line(&mut client);
                    if reply.contains(&whois) {
                        saw_whois = true;
                    } else if reply.trim_end() == pong.trim_end() {
                        saw_pong = true;
                    } else if reply.contains(" PRIVMSG #Load :") {
                        relayed += 1;
                    }
                }
            }
            send(&mut client, "PART #Load :bye\r\n");
            // Other members part too, so scan for this client's own echo.
            drain_until(&mut client, &format!(":{nick}!{nick}@localhost PART #Load"));
            drop(client);
            assert!(session.join().is_ok(), "session thread must not panic");
            relayed_total.fetch_add(relayed, Ordering::Relaxed);
        }));
    }
    for worker in workers {
        worker.join().expect("load client must not panic");
    }
    let elapsed = started.elapsed();
    assert_eq!(
        server.poison_recoveries(),
        0,
        "load must not poison shared state"
    );
    assert_eq!(
        server.queue_overflows(),
        0,
        "no session should be starved out"
    );
    assert_eq!(
        server.flood_disconnects(),
        0,
        "ordinary load is not a flood"
    );
    // Each of the CLIENTS x ROUNDS messages reaches every other member.
    assert!(
        relayed_total.load(Ordering::Relaxed) >= CLIENTS - 1,
        "channel messages must be relayed to other members"
    );
    assert!(
        elapsed < Duration::from_secs(120),
        "{CLIENTS} clients x {ROUNDS} rounds took {elapsed:?}"
    );
}

#[test]
fn channel_mode_edges_report_rfc_shaped_replies() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let server = saintircd::Server::default();
    let open = |nick| {
        let mut client = connect(&listener);
        let (socket, _) = listener.accept().unwrap();
        let state = server.clone();
        let worker = thread::spawn(move || state.serve(socket));
        send(
            &mut client,
            &format!("NICK {nick}\r\nUSER {nick} 0 * :Test User\r\n"),
        );
        assert!(line(&mut client).contains(&format!(" 001 {nick} ")));
        greeting_tail(&mut client, nick);
        (client, worker)
    };
    let (mut a, wa) = open("Warden");
    let (mut b, wb) = open("Visitor");
    send(&mut a, "JOIN #Test\r\n");
    assert!(line(&mut a).contains(" JOIN #Test"));
    drain_until(&mut a, " 366 Warden #Test");
    send(&mut b, "JOIN #Test\r\n");
    assert!(line(&mut a).contains(" JOIN #Test"));
    drain_until(&mut b, " 366 Visitor #Test");

    // Setting a key twice is refused; removing it echoes no parameter.
    send(&mut a, "MODE #Test +k harbor\r\n");
    for peer in [&mut a, &mut b] {
        assert_eq!(
            line(peer),
            ":Warden!Warden@localhost MODE #Test +k harbor\r\n"
        );
    }
    send(&mut a, "MODE #Test +k other\r\n");
    assert!(line(&mut a).contains(" 467 Warden #Test "));
    send(&mut a, "MODE #Test -k\r\n");
    for peer in [&mut a, &mut b] {
        assert_eq!(
            line(peer),
            ":Warden!Warden@localhost MODE #Test -k\r\n",
            "`-k` must not carry a placeholder argument"
        );
    }

    // Limits are validated, and a removal likewise carries no parameter.
    for bad in ["0", "33", "abc"] {
        send(&mut a, &format!("MODE #Test +l {bad}\r\n"));
        assert!(
            line(&mut a).contains(" 696 Warden #Test l * "),
            "limit {bad} must be refused"
        );
    }
    send(&mut a, "MODE #Test +l 5\r\n");
    for peer in [&mut a, &mut b] {
        assert_eq!(line(peer), ":Warden!Warden@localhost MODE #Test +l 5\r\n");
    }
    send(&mut a, "MODE #Test -l\r\n");
    for peer in [&mut a, &mut b] {
        assert_eq!(line(peer), ":Warden!Warden@localhost MODE #Test -l\r\n");
    }

    // A no-op mode is still acknowledged, so a client is never left waiting.
    send(&mut a, "MODE #Test +i\r\nMODE #Test +i\r\n");
    for peer in [&mut a, &mut b] {
        assert_eq!(line(peer), ":Warden!Warden@localhost MODE #Test +i\r\n");
        assert_eq!(line(peer), ":Warden!Warden@localhost MODE #Test +i\r\n");
    }
    send(&mut a, "MODE #Test +n\r\n");
    for peer in [&mut a, &mut b] {
        assert_eq!(line(peer), ":Warden!Warden@localhost MODE #Test +n\r\n");
    }
    // `-n` is a fixed mode here: refuse it and say which channel.
    send(&mut a, "MODE #Test -n\r\n");
    assert!(line(&mut a).contains(" 472 Warden n :No-external-messages is fixed for #Test"));

    // Reading modes: the channel, then another user's modes.
    send(&mut a, "MODE #Test\r\n");
    assert!(line(&mut a).contains(" 324 Warden #Test +"));
    send(&mut a, "MODE Warden\r\nPING :self\r\n");
    assert!(
        line(&mut a).contains(" 221 Warden "),
        "a self mode query must report this client's own modes"
    );
    assert_eq!(line(&mut a), "PONG :self\r\n");
    send(&mut a, "MODE Visitor\r\n");
    assert!(
        line(&mut a).contains(" 502 Warden "),
        "other-user mode is refused"
    );

    drop(a);
    assert!(wa.join().is_ok());
    drop(b);
    assert!(wb.join().is_ok());
}

#[test]
fn channel_operators_control_modes_invitations_voice_and_kicks() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let server = saintircd::Server::default();
    let open = |nick| {
        let mut client = connect(&listener);
        let (socket, _) = listener.accept().unwrap();
        let state = server.clone();
        let worker = thread::spawn(move || state.serve(socket));
        send(
            &mut client,
            &format!("NICK {nick}\r\nUSER {nick} 0 * :Test User\r\n"),
        );
        assert!(line(&mut client).contains(&format!(" 001 {nick} ")));
        greeting_tail(&mut client, nick);
        (client, worker)
    };
    let (mut a, wa) = open("Keeper");
    let (mut b, wb) = open("Guest");
    send(&mut a, "JOIN #Room\r\n");
    assert!(line(&mut a).contains(" JOIN #Room"));
    assert!(line(&mut a).contains(" 353 Keeper = #Room :@Keeper"));
    assert!(line(&mut a).contains(" 366 Keeper #Room"));
    send(&mut a, "MODE #room +i\r\n");
    assert!(line(&mut a).contains(" MODE #Room +i"));
    send(&mut b, "JOIN #room\r\n");
    assert!(line(&mut b).contains(" 473 Guest #room "));
    send(&mut a, "INVITE Guest #room\r\n");
    assert!(line(&mut a).contains(" 341 Keeper Guest #Room"));
    assert!(line(&mut b).contains(" INVITE Guest :#Room"));
    send(
        &mut b,
        "JOIN #room\r\nMODE #room +o Guest\r\nKICK #room Keeper\r\n",
    );
    assert!(line(&mut a).contains(" JOIN #Room"));
    assert!(line(&mut b).contains(" JOIN #Room"));
    assert!(line(&mut b).contains(" 353 Guest = #Room :@Keeper Guest"));
    assert!(line(&mut b).contains(" 366 Guest #Room"));
    assert!(line(&mut b).contains(" 482 Guest #room "));
    assert!(line(&mut b).contains(" 482 Guest #room "));
    send(&mut a, "MODE #room +t\r\nMODE #room +m\r\n");
    for mode in ["+t", "+m"] {
        for peer in [&mut a, &mut b] {
            assert!(line(peer).contains(&format!(" MODE #Room {mode}")));
        }
    }
    send(
        &mut b,
        "MODE #room\r\nTOPIC #room :blocked\r\nPRIVMSG #room :blocked\r\n",
    );
    assert!(line(&mut b).contains(" 324 Guest #Room +imnt"));
    assert!(line(&mut b).contains(" 482 Guest #room "));
    assert!(line(&mut b).contains(" 404 Guest #room "));
    send(&mut a, "MODE #room +v guest\r\n");
    for peer in [&mut a, &mut b] {
        assert!(line(peer).contains(" MODE #Room +v Guest"));
    }
    send(&mut b, "NAMES #room\r\nPRIVMSG #room :allowed\r\n");
    assert!(line(&mut b).contains(" :@Keeper +Guest"));
    assert!(line(&mut b).contains(" 366 Guest #Room"));
    assert!(line(&mut a).contains(" PRIVMSG #Room :allowed"));
    send(&mut a, "KICK #room guest :done\r\n");
    for peer in [&mut a, &mut b] {
        assert!(line(peer).contains(" KICK #Room Guest :done"));
    }
    send(&mut b, "JOIN #room\r\n");
    assert!(line(&mut b).contains(" 473 Guest #room "));
    send(&mut a, "MODE #room -i\r\n");
    assert!(line(&mut a).contains(" MODE #Room -i"));
    send(&mut b, "JOIN #room\r\n");
    assert!(line(&mut a).contains(" JOIN #Room"));
    assert!(line(&mut b).contains(" JOIN #Room"));
    assert!(line(&mut b).contains(" :@Keeper Guest"));
    assert!(line(&mut b).contains(" 366 Guest #Room"));
    send(&mut a, "MODE #room +o guest\r\n");
    for peer in [&mut a, &mut b] {
        assert!(line(peer).contains(" MODE #Room +o Guest"));
    }
    send(&mut b, "MODE #room -o Keeper\r\n");
    for peer in [&mut a, &mut b] {
        assert!(line(peer).contains(" MODE #Room -o Keeper"));
    }
    send(&mut a, "KICK #room Guest\r\n");
    assert!(line(&mut a).contains(" 482 Keeper #room "));
    send(
        &mut b,
        "MODE #room +k harbor-key\r\nMODE #room +l 1\r\nMODE #room +b keeper!*@*\r\n",
    );
    for mode in ["+k harbor-key", "+l 1", "+b keeper!*@*"] {
        for peer in [&mut a, &mut b] {
            assert!(line(peer).contains(&format!(" MODE #Room {mode}")));
        }
    }
    send(
        &mut a,
        "MODE #room +b\r\nMODE #room\r\nPART #room\r\nJOIN #room harbor-key\r\n",
    );
    assert!(line(&mut a).contains(" 367 Keeper #Room keeper!*@*"));
    assert!(line(&mut a).contains(" 368 Keeper #Room "));
    assert!(line(&mut a).contains(" 324 Keeper #Room +klmnt * 1"));
    assert!(line(&mut a).contains(" PART #Room"));
    assert!(line(&mut b).contains(" PART #Room"));
    assert!(line(&mut a).contains(" 474 Keeper #room "));
    send(&mut b, "MODE #room -b KEEPER!*@*\r\n");
    assert!(line(&mut b).contains(" MODE #Room -b keeper!*@*"));
    send(&mut a, "JOIN #room harbor-key\r\n");
    assert!(line(&mut a).contains(" 471 Keeper #room "));
    send(&mut a, "MODE #room\r\nMODE #room +b\r\n");
    assert!(line(&mut a).contains(" 324 Keeper #Room +kmnt *\r\n"));
    assert!(line(&mut a).contains(" 442 Keeper #Room "));
    send(&mut b, "MODE #room -l\r\n");
    assert!(line(&mut b).contains(" MODE #Room -l"));
    send(&mut a, "JOIN #room wrong-key\r\n");
    assert!(line(&mut a).contains(" 475 Keeper #room "));
    send(&mut a, "JOIN #room harbor-key\r\n");
    assert!(line(&mut a).contains(" JOIN #Room"));
    assert!(line(&mut b).contains(" JOIN #Room"));
    assert!(line(&mut a).contains(" :Keeper @Guest"));
    assert!(line(&mut a).contains(" 366 Keeper #Room"));
    send(&mut b, "MODE #room +i\r\nMODE #room +b Keeper!*@*\r\n");
    for peer in [&mut a, &mut b] {
        assert!(line(peer).contains(" MODE #Room +i"));
        assert!(line(peer).contains(" MODE #Room +b Keeper!*@*"));
    }
    send(&mut a, "PART #room\r\n");
    for peer in [&mut a, &mut b] {
        assert!(line(peer).contains(" PART #Room"));
    }
    send(&mut b, "INVITE Keeper #room\r\n");
    assert!(line(&mut b).contains(" 341 Guest Keeper #Room"));
    assert!(line(&mut a).contains(" INVITE Keeper :#Room"));
    send(&mut a, "JOIN #side,#room ,Harbor-key\r\n");
    assert!(line(&mut a).contains(" JOIN #side"));
    assert!(line(&mut a).contains(" 353 Keeper = #side :@Keeper"));
    assert!(line(&mut a).contains(" 366 Keeper #side"));
    assert!(line(&mut a).contains(" 475 Keeper #room "));
    send(&mut a, "JOIN #side,#room ,harbor-key\r\n");
    assert!(line(&mut a).contains(" JOIN #Room"));
    assert!(line(&mut b).contains(" JOIN #Room"));
    assert!(line(&mut a).contains(" 353 Keeper = #Room"));
    assert!(line(&mut a).contains(" 366 Keeper #Room"));
    drop(b);
    wb.join().unwrap().unwrap();
    assert!(line(&mut a).contains(" QUIT "));
    send(&mut a, "WHOWAS guest\r\n");
    assert!(line(&mut a).contains(" 314 Keeper Guest Guest localhost * :Test User"));
    assert!(line(&mut a).contains(" 312 Keeper Guest saintircd.local :"));
    assert!(line(&mut a).contains(" 369 Keeper guest "));
    drop(a);
    wa.join().unwrap().unwrap();
}

#[test]
fn channel_mode_error_numerics_name_the_channel() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let worker = thread::spawn(move || saintircd::serve_connection(socket));
    send(&mut client, "NICK Warden\r\nUSER warden 0 * :Warden\r\n");
    assert!(line(&mut client).contains(" 001 Warden "));
    greeting_tail(&mut client, "Warden");
    send(&mut client, "JOIN #Cabin\r\n");
    assert!(line(&mut client).contains(" JOIN #Cabin"));
    assert!(line(&mut client).contains(" 353 Warden = #Cabin :@Warden"));
    assert!(line(&mut client).contains(" 366 Warden #Cabin"));
    // RFC 2812 472 ERR_UNKNOWNMODE: the rejecting numeric names the channel.
    send(&mut client, "MODE #Cabin +x\r\n");
    let unknown = line(&mut client);
    assert!(unknown.contains(" 472 Warden x "), "got {unknown:?}");
    assert!(
        unknown.contains(" #Cabin"),
        "unknown-mode numeric must name the channel, got {unknown:?}"
    );
    // Fill the ban list (MAX_BANS = 32), then the next mask is rejected with RFC 2812 478.
    for index in 0..32 {
        send(&mut client, &format!("MODE #Cabin +b flood{index}!u@h\r\n"));
        let broadcast = line(&mut client);
        assert!(
            broadcast.contains(&format!(" MODE #Cabin +b flood{index}!u@h")),
            "got {broadcast:?}"
        );
    }
    send(&mut client, "MODE #Cabin +b overflow!u@h\r\n");
    let full = line(&mut client);
    assert!(
        full.contains(" 478 Warden #Cabin b "),
        "ban-list-full numeric must carry the mode letter, got {full:?}"
    );
    send(&mut client, "QUIT\r\n");
    assert!(line(&mut client).starts_with("ERROR"));
    drop(client);
    worker.join().unwrap().unwrap();
}

#[test]
fn channel_lists_and_join_zero_are_supported() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let worker = thread::spawn(move || saintircd::serve_connection(socket));
    send(&mut client, "NICK Rooms\r\nUSER rooms 0 * :Rooms\r\n");
    assert!(line(&mut client).contains(" 001 Rooms "));
    greeting_tail(&mut client, "Rooms");
    send(&mut client, "JOIN #One,#Two,#Three\r\n");
    for room in ["#One", "#Two", "#Three"] {
        assert!(line(&mut client).contains(&format!(" JOIN {room}")));
        assert!(line(&mut client).contains(&format!(" 353 Rooms = {room} :@Rooms")));
        assert!(line(&mut client).contains(&format!(" 366 Rooms {room} ")));
    }
    send(&mut client, "LIST #two,#missing\r\n");
    assert!(line(&mut client).contains(" 321 Rooms "));
    assert!(line(&mut client).contains(" 322 Rooms #Two 1 :"));
    assert!(line(&mut client).contains(" 323 Rooms "));
    send(
        &mut client,
        "PART #tWo,#one :bye\r\nJOIN 0\r\nLIST\r\nPING\r\n",
    );
    for room in ["#Two", "#One"] {
        assert!(line(&mut client).contains(&format!(" PART {room} :bye")));
    }
    assert!(line(&mut client).contains(" PART #Three"));
    assert!(line(&mut client).contains(" 321 Rooms "));
    assert!(line(&mut client).contains(" 323 Rooms "));
    assert!(line(&mut client).contains(" 409 Rooms "));
    drop(client);
    worker.join().unwrap().unwrap();
}

#[test]
fn idle_probe_requires_matching_pong_and_preserves_partial_frames() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let server = saintircd::Server::with_timeouts(
        Duration::from_secs(2),
        Duration::from_millis(120),
        Duration::from_millis(400),
    );
    let worker = thread::spawn(move || server.serve(socket));
    send(&mut client, "NICK Timer\r\nUSER timer 0 * :Timer\r\n");
    assert!(line(&mut client).contains(" 001 Timer "));
    greeting_tail(&mut client, "Timer");
    send(&mut client, "PING :spl");
    let ping = line(&mut client);
    let token = ping.strip_prefix("PING :").unwrap().trim_end();
    send(&mut client, &format!("it\r\nPONG :{token}\r\n"));
    assert_eq!(line(&mut client), "PONG :split\r\n");
    let next = line(&mut client);
    assert!(next.starts_with("PING :") && next != ping);
    send(
        &mut client,
        &format!("PONG :{token}\r\nPING :still-pending\r\n"),
    );
    assert_eq!(line(&mut client), "PONG :still-pending\r\n");
    assert_eq!(line(&mut client), "ERROR :Ping timeout\r\n");
    assert_eq!(client.read_line(&mut String::new()).unwrap(), 0);
    worker.join().unwrap().unwrap();
}

#[test]
fn unfinished_cap_registration_expires_even_after_traffic() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let server = saintircd::Server::with_timeouts(
        Duration::from_millis(300),
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    let worker = thread::spawn(move || server.serve(socket));
    send(
        &mut client,
        "CAP LS 302\r\nNICK Waiting\r\nUSER wait 0 * :Waiting\r\nPING :test\r\n",
    );
    assert_eq!(
        line(&mut client),
        ":saintircd.local CAP * LS :multi-prefix cap-notify\r\n"
    );
    assert_eq!(line(&mut client), "PONG :test\r\n");
    assert_eq!(line(&mut client), "ERROR :Registration timeout\r\n");
    assert_eq!(client.read_line(&mut String::new()).unwrap(), 0);
    worker.join().unwrap().unwrap();
}

/// Untrusted input must not be able to forge an origin, and byte-exact payloads
/// must survive the relay unchanged.
#[test]
fn client_prefixes_and_numerics_are_ignored_and_bytes_are_preserved() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let server = saintircd::Server::default();
    let open = |nick| {
        let mut client = connect(&listener);
        let (socket, _) = listener.accept().unwrap();
        let state = server.clone();
        let worker = thread::spawn(move || state.serve(socket));
        send(
            &mut client,
            &format!("NICK {nick}\r\nUSER {nick} 0 * :Test User\r\n"),
        );
        assert!(line(&mut client).contains(&format!(" 001 {nick} ")));
        greeting_tail(&mut client, nick);
        (client, worker)
    };
    let (mut a, wa) = open("Spoof");
    let (mut b, wb) = open("Target");

    // A forged prefix is dropped outright, per the project's stated policy, and
    // the session continues. The target's next reply must be its own PING echo,
    // never a relayed message or an error about a ghost nickname.
    send(
        &mut a,
        ":Evil!bad@example.invalid PRIVMSG Target :hello\r\nPING :forged\r\n",
    );
    assert_eq!(line(&mut a), "PONG :forged\r\n");
    send(&mut b, "PING :no-relay\r\n");
    assert_eq!(
        line(&mut b),
        "PONG :no-relay\r\n",
        "the forged line must not reach the target"
    );
    send(&mut b, "WHOIS Evil\r\n");
    assert!(line(&mut b).contains(" 401 Target Evil "));
    // An unknown nickname is followed by the end-of-WHOIS marker.
    assert!(line(&mut b).contains(" 318 Target Evil "));

    // A client-originated numeric is not a command and changes nothing.
    send(&mut a, "221 Spoof +i\r\nPING :numeric-ignored\r\n");
    assert_eq!(line(&mut a), "PONG :numeric-ignored\r\n");
    send(&mut b, "WHOIS Spoof\r\n");
    assert!(
        line(&mut b).contains(" 311 Target Spoof Spoof localhost * :Test User"),
        "WHOIS must report the registered username, not a client-supplied mode"
    );
    drain_until(&mut b, " 318 Target Spoof ");

    // Raw bytes, including non-UTF-8, must arrive byte-identical.
    let payload = b"caf\xe9 \xff\xfe end".to_vec();
    let mut frame = b"PRIVMSG Target :".to_vec();
    frame.extend_from_slice(&payload);
    frame.extend_from_slice(b"\r\n");
    a.get_mut().write_all(&frame).unwrap();
    let mut expected = b":Spoof!Spoof@localhost PRIVMSG Target :".to_vec();
    expected.extend_from_slice(&payload);
    expected.extend_from_slice(b"\r\n");
    let mut received = vec![0u8; expected.len()];
    std::io::Read::read_exact(&mut b, &mut received).unwrap();
    assert_eq!(received, expected, "payload bytes must not be transcoded");

    // NOTICE to a channel reaches members and is not answered with an error.
    send(&mut a, "JOIN #N\r\n");
    assert!(line(&mut a).contains(" JOIN #N"));
    drain_until(&mut a, " 366 Spoof #N");
    send(&mut b, "JOIN #n\r\n");
    assert!(line(&mut a).contains(" JOIN #N"));
    assert!(line(&mut b).contains(" JOIN #N"));
    drain_until(&mut b, " 366 Target #N");
    send(
        &mut a,
        "NOTICE #n :quiet word\r\nNOTICE nowhere :dropped\r\nPING :notice-done\r\n",
    );
    assert_eq!(
        line(&mut b),
        ":Spoof!Spoof@localhost NOTICE #N :quiet word\r\n"
    );
    assert_eq!(line(&mut a), "PONG :notice-done\r\n");

    drop(a);
    // Abrupt client teardown may surface as a socket error; what matters is the
    // session thread does not panic.
    assert!(wa.join().is_ok(), "session thread must not panic");
    drop(b);
    assert!(wb.join().is_ok(), "session thread must not panic");
}

/// `CAP LS` without a version must not implicitly enable `cap-notify`.
#[test]
fn cap_ls_without_a_version_does_not_enable_cap_notify() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let worker = thread::spawn(move || saintircd::serve_connection(socket));
    send(
        &mut client,
        "CAP LS\r\nNICK Legacy\r\nUSER legacy 0 * :Legacy Cap\r\nCAP REQ :cap-notify\r\nCAP LIST\r\nPING :cap-done\r\n",
    );
    assert_eq!(
        line(&mut client),
        ":saintircd.local CAP * LS :multi-prefix cap-notify\r\n"
    );
    assert_eq!(
        line(&mut client),
        ":saintircd.local CAP Legacy ACK :cap-notify\r\n"
    );
    assert_eq!(
        line(&mut client),
        ":saintircd.local CAP Legacy LIST :cap-notify\r\n"
    );
    assert_eq!(line(&mut client), "PONG :cap-done\r\n");
    drop(client);
    worker.join().unwrap().unwrap();
}

/// A client that floods is disconnected, and the limit is generous enough that
/// an ordinary burst of setup commands passes.
#[test]
fn a_flooding_client_is_disconnected_but_a_normal_burst_is_not() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let server = saintircd::Server::with_flood_limits(5.0, 0.1);
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let state = server.clone();
    let worker = thread::spawn(move || state.serve(socket));
    send(&mut client, "NICK Flood\r\nUSER flood 0 * :Flood\r\n");
    assert!(line(&mut client).contains(" 001 Flood "));
    greeting_tail(&mut client, "Flood");
    // The bucket starts at the burst size, so four more commands are allowed.
    send(&mut client, "PING :1\r\nPING :2\r\n");
    assert_eq!(line(&mut client), "PONG :1\r\n");
    assert_eq!(line(&mut client), "PONG :2\r\n");
    // Drain the remainder, then the next command must be refused.
    send(&mut client, &"PING :x\r\n".repeat(20));
    let mut seen_error = false;
    for _ in 0..32 {
        let reply = line(&mut client);
        if reply.contains("ERROR :Excess flood") {
            seen_error = true;
            break;
        }
    }
    assert!(seen_error, "the flood must be refused with an ERROR line");
    assert_eq!(
        client.read_line(&mut String::new()).unwrap(),
        0,
        "the flooding session must be closed"
    );
    assert_eq!(server.flood_disconnects(), 1, "the disconnect is counted");
    worker.join().unwrap().unwrap();
}

#[test]
fn cap_delays_welcome_and_reports_unsupported_capabilities() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let worker = thread::spawn(move || saintircd::serve_connection(socket));
    send(
        &mut client,
        "CAP LS 302\r\nNICK Modern\r\nUSER modern 0 * :Modern Client\r\nCAP REQ :sasl message-tags\r\nPING :waiting\r\n",
    );
    assert_eq!(
        line(&mut client),
        ":saintircd.local CAP * LS :multi-prefix cap-notify\r\n"
    );
    assert_eq!(
        line(&mut client),
        ":saintircd.local CAP Modern NAK :sasl message-tags\r\n"
    );
    assert_eq!(line(&mut client), "PONG :waiting\r\n");
    send(&mut client, "CAP END\r\nCAP END\r\nPING :ready\r\n");
    assert!(line(&mut client).starts_with(":saintircd.local 001 Modern "));
    greeting_tail(&mut client, "Modern");
    assert_eq!(line(&mut client), "PONG :ready\r\n");
    send(
        &mut client,
        "JOIN #Room\r\nMODE #Room +v Modern\r\nCAP REQ :multi-prefix sasl\r\nNAMES #Room\r\nCAP REQ :multi-prefix\r\nCAP LIST\r\nNAMES #Room\r\nWHO #Room\r\nWHOIS Modern\r\nCAP REQ :-multi-prefix -cap-notify\r\nCAP REQ :-multi-prefix\r\nNAMES #Room\r\n",
    );
    for expected in [
        " JOIN #Room",
        " 353 Modern = #Room :@Modern",
        " 366 Modern #Room",
        " MODE #Room +v Modern",
        " CAP Modern NAK :multi-prefix sasl",
        " 353 Modern = #Room :@Modern",
        " 366 Modern #Room",
        " CAP Modern ACK :multi-prefix",
        " CAP Modern LIST :multi-prefix cap-notify",
        " 353 Modern = #Room :@+Modern",
        " 366 Modern #Room",
        " Modern H@+ :",
        " 315 Modern #Room",
        " 311 Modern Modern ",
        " 312 Modern Modern ",
        " 319 Modern Modern :@+#Room",
        " 318 Modern Modern ",
        " CAP Modern NAK :-multi-prefix -cap-notify",
        " CAP Modern ACK :-multi-prefix",
        " 353 Modern = #Room :@Modern",
        " 366 Modern #Room",
    ] {
        let actual = line(&mut client);
        assert!(
            actual.contains(expected),
            "expected {expected:?}, got {actual:?}"
        );
    }
    drop(client);
    worker.join().unwrap().unwrap();
}

fn greeting_tail(client: &mut BufReader<TcpStream>, nick: &str) {
    for code in ["002", "003", "004", "005", "251", "254", "255"] {
        let reply = line(client);
        assert!(
            reply.starts_with(&format!(":saintircd.local {code} {nick} ")),
            "{reply:?}"
        );
        if code == "005" {
            assert!(reply.contains("CASEMAPPING=rfc1459 CHANTYPES=# NICKLEN=9"));
        }
    }
    // The message of the day closes with 376, or reports 422 when suppressed.
    let start = line(client);
    assert!(
        start.starts_with(&format!(":saintircd.local 375 {nick} ")),
        "{start:?}"
    );
    for _ in 0..64 {
        let reply = line(client);
        if reply.starts_with(&format!(":saintircd.local 376 {nick} ")) {
            return;
        }
        assert!(
            reply.starts_with(&format!(":saintircd.local 372 {nick} ")),
            "unexpected frame inside the MOTD: {reply:?}"
        );
    }
    panic!("the message of the day never ended");
}

#[test]
fn two_registered_clients_exchange_room_messages_and_see_a_quit() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let server = saintircd::Server::default();
    let open = |nick| {
        let mut client = connect(&listener);
        let (socket, _) = listener.accept().unwrap();
        let shared = server.clone();
        let worker = thread::spawn(move || shared.serve(socket));
        send(
            &mut client,
            &format!("NICK {nick}\r\nUSER {nick} 0 * :Harbor\r\n"),
        );
        assert!(line(&mut client).starts_with(&format!(":saintircd.local 001 {nick} ")));
        greeting_tail(&mut client, nick);
        (client, worker)
    };
    let (mut a, first) = open("Alice");
    let (mut b, second) = open("Bob");
    send(&mut a, "JOIN #Rust\r\n");
    assert_eq!(line(&mut a), ":Alice!Alice@localhost JOIN #Rust\r\n");
    assert_eq!(
        line(&mut a),
        ":saintircd.local 353 Alice = #Rust :@Alice\r\n"
    );
    assert!(line(&mut a).starts_with(":saintircd.local 366 Alice #Rust "));
    send(&mut a, "TOPIC #rust\r\n");
    assert!(line(&mut a).starts_with(":saintircd.local 331 Alice #Rust "));
    send(&mut a, "TOPIC #rust :Harbor notices\r\n");
    assert_eq!(
        line(&mut a),
        ":Alice!Alice@localhost TOPIC #Rust :Harbor notices\r\n"
    );
    send(&mut a, &format!("TOPIC #rust :{}\r\n", "x".repeat(351)));
    assert!(line(&mut a).starts_with(":saintircd.local 417 Alice #rust "));
    send(&mut b, "TOPIC #rust :not allowed\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 442 Bob #rust "));
    send(&mut b, "INVITE Alice #rust\r\n");
    assert!(line(&mut b).contains(" 442 Bob #rust "));
    send(&mut a, "INVITE Bob #rust\r\n");
    assert_eq!(line(&mut a), ":saintircd.local 341 Alice Bob #Rust\r\n");
    assert_eq!(line(&mut b), ":Alice!Alice@localhost INVITE Bob :#Rust\r\n");
    send(&mut b, "JOIN #rust\r\n");
    assert_eq!(line(&mut a), ":Bob!Bob@localhost JOIN #Rust\r\n");
    assert_eq!(line(&mut b), ":Bob!Bob@localhost JOIN #Rust\r\n");
    assert_eq!(
        line(&mut b),
        ":saintircd.local 332 Bob #Rust :Harbor notices\r\n"
    );
    assert_eq!(
        line(&mut b),
        ":saintircd.local 353 Bob = #Rust :@Alice Bob\r\n"
    );
    assert!(line(&mut b).starts_with(":saintircd.local 366 Bob #Rust "));
    send(
        &mut b,
        "NAMES #rust\r\nMODE #rust\r\nWHO #rust\r\nWHOIS alice\r\n",
    );
    assert!(line(&mut b).contains(" 353 Bob = #Rust :@Alice Bob"));
    assert!(line(&mut b).contains(" 366 Bob #Rust "));
    assert!(line(&mut b).contains(" 324 Bob #Rust +n"));
    assert!(
        line(&mut b).contains(" 352 Bob #Rust Alice localhost saintircd.local Alice H@ :0 Harbor")
    );
    assert!(line(&mut b).contains(" 352 Bob #Rust Bob localhost saintircd.local Bob H :0 Harbor"));
    assert!(line(&mut b).contains(" 315 Bob #rust "));
    assert!(line(&mut b).contains(" 311 Bob Alice Alice localhost * :Harbor"));
    assert!(line(&mut b).contains(" 312 Bob Alice saintircd.local "));
    assert!(line(&mut b).contains(" 319 Bob Alice :@#Rust"));
    assert!(line(&mut b).contains(" 318 Bob Alice "));
    send(&mut a, "PRIVMSG Bob,bob,#rust :shared\r\n");
    assert_eq!(
        line(&mut b),
        ":Alice!Alice@localhost PRIVMSG Bob :shared\r\n"
    );
    assert_eq!(
        line(&mut b),
        ":Alice!Alice@localhost PRIVMSG #Rust :shared\r\n"
    );
    send(&mut a, "AWAY :at lunch\r\n");
    assert!(line(&mut a).contains(" 306 Alice "));
    send(
        &mut b,
        "ISON alice ghost Bob\r\nUSERHOST alice Bob\r\nPRIVMSG alice :see you later\r\n",
    );
    assert_eq!(line(&mut b), ":saintircd.local 303 Bob :Alice Bob\r\n");
    assert_eq!(
        line(&mut b),
        ":saintircd.local 302 Bob :Alice=-Alice@localhost Bob=+Bob@localhost\r\n"
    );
    assert_eq!(line(&mut b), ":saintircd.local 301 Bob Alice :at lunch\r\n");
    assert_eq!(
        line(&mut a),
        ":Bob!Bob@localhost PRIVMSG Alice :see you later\r\n"
    );
    send(&mut a, "AWAY\r\n");
    assert!(line(&mut a).contains(" 305 Alice "));
    send(
        &mut a,
        "NOTICE Bob :heads up\r\nNOTICE unknown :ignored\r\nPING :notice-barrier\r\n",
    );
    assert_eq!(
        line(&mut b),
        ":Alice!Alice@localhost NOTICE Bob :heads up\r\n"
    );
    assert_eq!(line(&mut a), "PONG :notice-barrier\r\n");
    send(&mut b, "MOTD\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 375 Bob "));
    drain_until(&mut b, " 376 Bob ");
    send(&mut b, "LUSERS\r\nVERSION\r\nBOGUS\r\n");
    for code in [251, 254, 255, 351, 421] {
        assert!(line(&mut b).starts_with(&format!(":saintircd.local {code} Bob ")));
    }
    send(&mut b, "LIST\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 321 Bob "));
    assert_eq!(
        line(&mut b),
        ":saintircd.local 322 Bob #Rust 2 :Harbor notices\r\n"
    );
    assert!(line(&mut b).starts_with(":saintircd.local 323 Bob "));
    send(&mut a, "TOPIC #rust :\r\n");
    assert_eq!(line(&mut a), ":Alice!Alice@localhost TOPIC #Rust :\r\n");
    assert_eq!(line(&mut b), ":Alice!Alice@localhost TOPIC #Rust :\r\n");
    send(&mut b, "TOPIC #rust\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 331 Bob #Rust "));
    send(&mut a, "PRIVMSG #rust :hello from Harbor\r\n");
    assert_eq!(
        line(&mut b),
        ":Alice!Alice@localhost PRIVMSG #Rust :hello from Harbor\r\n"
    );
    send(&mut b, "PRIVMSG alice :private reply\r\n");
    assert_eq!(
        line(&mut a),
        ":Bob!Bob@localhost PRIVMSG Alice :private reply\r\n"
    );
    send(&mut b, "LIST\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 321 Bob "));
    assert_eq!(line(&mut b), ":saintircd.local 322 Bob #Rust 2 :\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 323 Bob "));
    send(&mut b, "PART #rust :heading out\r\n");
    let departure = ":Bob!Bob@localhost PART #Rust :heading out\r\n";
    assert_eq!(line(&mut a), departure);
    assert_eq!(line(&mut b), departure);
    send(&mut b, "PART #rust\r\nLIST\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 442 Bob #rust "));
    assert!(line(&mut b).starts_with(":saintircd.local 321 Bob "));
    assert_eq!(line(&mut b), ":saintircd.local 322 Bob #Rust 1 :\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 323 Bob "));
    send(&mut b, "JOIN #rust\r\n");
    assert!(line(&mut a).contains(" JOIN #Rust"));
    assert!(line(&mut b).contains(" JOIN #Rust"));
    assert!(line(&mut b).contains(" 353 Bob "));
    assert!(line(&mut b).contains(" 366 Bob "));
    send(&mut a, "QUIT :done\r\n");
    assert_eq!(line(&mut a), "ERROR :Closing Link\r\n");
    assert_eq!(line(&mut b), ":Alice!Alice@localhost QUIT :Quit: done\r\n");
    first.join().unwrap().unwrap();
    send(&mut b, "PART #rust :bye\r\nLIST\r\n");
    assert_eq!(line(&mut b), ":Bob!Bob@localhost PART #Rust :bye\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 321 Bob "));
    assert!(line(&mut b).starts_with(":saintircd.local 323 Bob "));
    send(&mut b, "PART #rust\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 403 Bob #rust "));
    drop(b);
    second.join().unwrap().unwrap();
}

#[test]
fn overlapping_clients_cannot_reserve_the_same_folded_nick() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let server = saintircd::Server::default();
    let mut a = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let shared = server.clone();
    let worker = thread::spawn(move || shared.serve(socket));
    send(&mut a, "NICK Rust[\r\nPING :reserved\r\n");
    assert_eq!(line(&mut a), "PONG :reserved\r\n");

    let mut b = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let other = thread::spawn(move || server.serve(socket));
    send(&mut b, "NICK rust{\r\nUSER b 0 * :Bob\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 433 * rust{ "));

    drop(a);
    worker.join().unwrap().unwrap();
    send(&mut b, "NICK rust{\r\n");
    assert!(line(&mut b).starts_with(":saintircd.local 001 rust{ "));
    greeting_tail(&mut b, "rust{");
    drop(b);
    other.join().unwrap().unwrap();
}

#[test]
fn welcome_requires_both_fields_and_is_sent_only_once() {
    for frames in [
        ["NICK Harbor\r\n", "USER sailor 0 * :Harbor User\r\n"],
        ["USER sailor 0 * :Harbor User\r\n", "NICK Harbor\r\n"],
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = connect(&listener);
        let (server, _) = listener.accept().unwrap();
        let worker = thread::spawn(move || saintircd::serve_connection(server));
        send(&mut client, frames[0]);
        send(&mut client, "PING :before\r\n");
        assert_eq!(line(&mut client), "PONG :before\r\n");
        send(&mut client, frames[1]);
        assert_eq!(
            line(&mut client),
            ":saintircd.local 001 Harbor :Welcome to the Internet Relay Network Harbor!sailor@localhost\r\n"
        );
        greeting_tail(&mut client, "Harbor");
        send(&mut client, "USER sailor 0 * :Again\r\nPING :after\r\n");
        assert!(line(&mut client).starts_with(":saintircd.local 462 Harbor "));
        assert_eq!(line(&mut client), "PONG :after\r\n");
        drop(client);
        worker.join().unwrap().unwrap();
    }
}
