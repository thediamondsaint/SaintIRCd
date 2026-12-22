use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;

const MAX_LINE_BYTES: usize = 512;

/// Serve the initial IRC subset on one connected socket until EOF or invalid framing.
pub fn serve_connection(stream: TcpStream) -> io::Result<()> {
    let mut reader = BufReader::with_capacity(MAX_LINE_BYTES, stream);
    let mut line = Vec::with_capacity(MAX_LINE_BYTES);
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

        if let Some(token) = ping_token(message) {
            let writer = reader.get_mut();
            let prefix = if b"PONG :\r\n".len() + token.len() > MAX_LINE_BYTES {
                b"PONG ".as_slice()
            } else {
                b"PONG :".as_slice()
            };
            writer.write_all(prefix)?;
            writer.write_all(token)?;
            writer.write_all(b"\r\n")?;
        }
    }
}

fn ping_token(message: &[u8]) -> Option<&[u8]> {
    let separator = message.iter().position(|&byte| byte == b' ')?;
    if !message[..separator].eq_ignore_ascii_case(b"PING") {
        return None;
    }
    let params = &message[separator + 1..];
    let start = params.iter().position(|&byte| byte != b' ')?;
    let params = &params[start..];
    if let Some(trailing) = params.strip_prefix(b":") {
        Some(trailing)
    } else {
        params.split(|&byte| byte == b' ').next()
    }
}
