use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

fn session(check: impl FnOnce(TcpStream)) -> io::Result<()> {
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
    let worker = thread::spawn(move || saintircd::serve_connection(server));
    check(client);
    worker.join().unwrap()
}

#[test]
fn responds_only_after_the_complete_crlf_line() {
    session(|mut client| {
        client.write_all(b"pInG :hello world\r").unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let err = client.read(&mut [0]).unwrap_err();
        assert!(matches!(
            err.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ));
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(b"\n").unwrap();
        let mut reply = [0; b"PONG :hello world\r\n".len()];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"PONG :hello world\r\n");
    })
    .unwrap();
}

#[test]
fn handles_two_commands_in_one_write() {
    session(|mut client| {
        client.write_all(b"PING first\r\nPING :second\r\n").unwrap();
        let mut replies = [0; b"PONG :first\r\nPONG :second\r\n".len()];
        client.read_exact(&mut replies).unwrap();
        assert_eq!(&replies, b"PONG :first\r\nPONG :second\r\n");
    })
    .unwrap();
}

#[test]
fn accepts_a_line_of_exactly_512_bytes() {
    session(|mut client| {
        let token = "x".repeat(504);
        client
            .write_all(format!("PING :{token}\r\n").as_bytes())
            .unwrap();
        let mut reply = Vec::new();
        BufReader::new(client)
            .read_until(b'\n', &mut reply)
            .unwrap();
        assert_eq!(reply, format!("PONG :{token}\r\n").as_bytes());
    })
    .unwrap();
}

#[test]
fn pong_for_a_max_length_bare_token_fits_the_wire_limit() {
    session(|mut client| {
        let token = "x".repeat(505);
        client
            .write_all(format!("PING {token}\r\n").as_bytes())
            .unwrap();
        let mut reply = Vec::new();
        BufReader::new(client)
            .read_until(b'\n', &mut reply)
            .unwrap();
        assert_eq!(reply, format!("PONG {token}\r\n").as_bytes());
    })
    .unwrap();
}

#[test]
fn rejects_an_oversized_line_without_waiting_for_a_terminator() {
    let error = session(|mut client| {
        client.write_all(&[b'x'; 513]).unwrap();
        match client.read(&mut [0]) {
            Ok(0) => {}
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
            other => panic!("expected server disconnect, got {other:?}"),
        }
    })
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}
