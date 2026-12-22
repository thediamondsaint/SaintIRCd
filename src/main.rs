use std::io;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::Duration;

const MAX_CLIENTS: usize = 32;
const MAX_ACCEPT_BACKOFF: u32 = 6;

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
fn admit(active: &AtomicUsize, stream: &TcpStream) -> bool {
    // Only the accept loop increments the count; workers only release slots.
    if active.load(Ordering::Relaxed) >= MAX_CLIENTS {
        let _ = stream.shutdown(Shutdown::Both);
        return false;
    }
    active.fetch_add(1, Ordering::Relaxed);
    true
}

fn main() -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 6667))?;
    eprintln!("SaintIRCd listening on {}", listener.local_addr()?);
    let active = Arc::new(AtomicUsize::new(0));
    let server = saintircd::Server::default();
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
        if !admit(&active, &stream) {
            eprintln!("Refused a connection: {MAX_CLIENTS} clients already connected");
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

#[cfg(test)]
mod tests {
    use super::*;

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

        assert!(admit(&active, &stream));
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
        let active = AtomicUsize::new(MAX_CLIENTS);

        assert!(
            !admit(&active, &stream),
            "a full table must refuse the client"
        );
        assert_eq!(
            active.load(Ordering::Relaxed),
            MAX_CLIENTS,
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
        let active = AtomicUsize::new(MAX_CLIENTS - 1);
        assert!(admit(&active, &stream));
        assert_eq!(active.load(Ordering::Relaxed), MAX_CLIENTS);
    }
}
