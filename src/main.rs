use std::io;
use std::net::TcpListener;

fn main() -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 6667))?;
    eprintln!("SaintIRCd listening on {}", listener.local_addr()?);
    for stream in listener.incoming() {
        if let Err(error) = saintircd::serve_connection(stream?) {
            eprintln!("Closed client connection: {error}");
        }
    }
    Ok(())
}
