use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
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
fn cap_delays_welcome_and_reports_unsupported_capabilities() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = connect(&listener);
    let (socket, _) = listener.accept().unwrap();
    let worker = thread::spawn(move || saintircd::serve_connection(socket));
    send(
        &mut client,
        "CAP LS 302\r\nNICK Modern\r\nUSER modern 0 * :Modern Client\r\nCAP REQ :sasl message-tags\r\nPING :waiting\r\n",
    );
    assert_eq!(line(&mut client), ":saintircd.local CAP * LS :\r\n");
    assert_eq!(
        line(&mut client),
        ":saintircd.local CAP Modern NAK :sasl message-tags\r\n"
    );
    assert_eq!(line(&mut client), "PONG :waiting\r\n");
    send(&mut client, "CAP END\r\nCAP END\r\nPING :ready\r\n");
    assert!(line(&mut client).starts_with(":saintircd.local 001 Modern "));
    greeting_tail(&mut client, "Modern");
    assert_eq!(line(&mut client), "PONG :ready\r\n");
    drop(client);
    worker.join().unwrap().unwrap();
}

fn greeting_tail(client: &mut BufReader<TcpStream>, nick: &str) {
    for code in ["002", "003", "004", "005", "422"] {
        let reply = line(client);
        assert!(
            reply.starts_with(&format!(":saintircd.local {code} {nick} ")),
            "{reply:?}"
        );
        if code == "005" {
            assert!(reply.contains("CASEMAPPING=rfc1459 CHANTYPES=# NICKLEN=9"));
        }
    }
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
        ":saintircd.local 353 Alice = #Rust :Alice\r\n"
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
    send(&mut b, "JOIN #rust\r\n");
    assert_eq!(line(&mut a), ":Bob!Bob@localhost JOIN #Rust\r\n");
    assert_eq!(line(&mut b), ":Bob!Bob@localhost JOIN #Rust\r\n");
    assert_eq!(
        line(&mut b),
        ":saintircd.local 332 Bob #Rust :Harbor notices\r\n"
    );
    assert_eq!(
        line(&mut b),
        ":saintircd.local 353 Bob = #Rust :Alice Bob\r\n"
    );
    assert!(line(&mut b).starts_with(":saintircd.local 366 Bob #Rust "));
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
