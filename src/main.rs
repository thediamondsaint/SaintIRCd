use std::io;
use std::net::{Shutdown, TcpListener};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::Duration;

const MAX_CLIENTS: usize = 32;

struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn main() -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 6667))?;
    eprintln!("SaintIRCd listening on {}", listener.local_addr()?);
    let active = Arc::new(AtomicUsize::new(0));
    let server = saintircd::Server::default();
    for stream in listener.incoming() {
        let stream = stream?;
        // Only the accept loop increments the count; workers only release slots.
        if active.load(Ordering::Relaxed) >= MAX_CLIENTS {
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        active.fetch_add(1, Ordering::Relaxed);
        let slot = Slot(Arc::clone(&active));
        let server = server.clone();
        thread::Builder::new().spawn(move || {
            let _slot = slot;
            if let Err(error) = stream
                .set_write_timeout(Some(Duration::from_secs(3)))
                .and_then(|()| server.serve(stream))
            {
                eprintln!("Closed client connection: {error}");
            }
        })?;
    }
    Ok(())
}
