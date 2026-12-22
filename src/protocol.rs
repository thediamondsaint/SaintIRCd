pub(crate) struct Message<'a> {
    pub(crate) command: &'a [u8],
    pub(crate) params: Vec<&'a [u8]>,
}

fn split_field(bytes: &[u8]) -> (&[u8], &[u8]) {
    match bytes.iter().position(|&byte| byte == b' ') {
        Some(at) => (&bytes[..at], &bytes[at + 1..]),
        None => (bytes, &[]),
    }
}

fn skip_spaces(bytes: &[u8]) -> &[u8] {
    let offset = bytes
        .iter()
        .position(|&byte| byte != b' ')
        .unwrap_or(bytes.len());
    &bytes[offset..]
}

pub(crate) fn parse_client(line: &[u8]) -> Option<Message<'_>> {
    let (command, mut tail) = split_field(skip_spaces(line));
    // Client prefixes and numeric commands aren't accepted by this local profile.
    if command.is_empty() || !command.iter().all(u8::is_ascii_alphabetic) {
        return None;
    }
    let mut params = Vec::new();
    while !skip_spaces(tail).is_empty() {
        tail = skip_spaces(tail);
        if let Some(trailing) = tail.strip_prefix(b":") {
            params.push(trailing);
            break;
        }
        if params.len() == 14 {
            params.push(tail);
            break;
        }
        let (middle, remaining) = split_field(tail);
        params.push(middle);
        tail = remaining;
    }
    Some(Message { command, params })
}
