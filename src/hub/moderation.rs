use super::{Hub, MAX_LINE_BYTES, Room, SERVER, fold, trailing};

const MAX_BANS: usize = 32;

impl Room {
    pub(super) fn banned(&self, prefix: &str) -> bool {
        if self.bans.is_empty() {
            return false;
        }
        let prefix = fold(prefix);
        self.bans
            .iter()
            .any(|mask| glob_matches(fold(mask).as_bytes(), prefix.as_bytes()))
    }
}

pub(crate) fn glob_matches(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t, mut star) = (0, 0, None);
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                p += 1;
                star = Some((p, t));
            }
            Some(&c) if c == b'?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((next, start)) => {
                    t = start + 1;
                    p = next;
                    star = Some((p, t));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&b| b == b'*')
}

fn ban_mask(mask: &str) -> Option<String> {
    if mask.is_empty()
        || mask.len() > 120
        || !mask
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b',' | b':'))
    {
        return None;
    }
    let (nick, userhost) = mask.split_once('!').unwrap_or(if mask.contains('@') {
        ("*", mask)
    } else {
        (mask, "*@*")
    });
    let (user, host) = userhost.split_once('@').unwrap_or((userhost, "*"));
    let fields = [nick, user, host];
    fields
        .iter()
        .all(|s| !s.is_empty() && !s.contains(['!', '@']))
        .then(|| format!("{nick}!{user}@{host}"))
}

type ModeError = (u16, String);

impl Hub {
    pub(crate) fn channel_modes(&self, id: u64, channel: &str) -> Option<(&str, String)> {
        let room = self.rooms.get(&fold(channel))?;
        let limit = room.limit.filter(|_| room.members.contains(&id));
        let mut modes = String::from("+");
        if room.invite_only {
            modes.push('i');
        }
        if room.key.is_some() {
            modes.push('k');
        }
        if limit.is_some() {
            modes.push('l');
        }
        if room.moderated {
            modes.push('m');
        }
        modes.push('n');
        if room.topic_locked {
            modes.push('t');
        }
        if room.key.is_some() {
            modes.push_str(" *");
        }
        if let Some(limit) = limit {
            modes.push_str(&format!(" {limit}"));
        }
        Some((&room.name, modes))
    }

    pub(crate) fn change_mode(
        &mut self,
        id: u64,
        prefix: &str,
        channel: &str,
        mode: &str,
        argument: Option<&str>,
    ) -> Result<(), ModeError> {
        let room = self
            .rooms
            .get_mut(&fold(channel))
            .ok_or_else(|| (403, format!("{channel} :No such channel")))?;
        if matches!(mode, "b" | "+b") && argument.is_none() {
            if !room.members.contains(&id) {
                return Err((442, format!("{} :You're not on that channel", room.name)));
            }
            let peer = &self.peers[&id];
            let mut frames = Vec::new();
            for mask in &room.bans {
                frames.extend_from_slice(
                    format!(":{SERVER} 367 {} {} {mask}\r\n", peer.nick, room.name).as_bytes(),
                );
            }
            frames.extend_from_slice(
                format!(
                    ":{SERVER} 368 {} {} :End of channel ban list\r\n",
                    peer.nick, room.name
                )
                .as_bytes(),
            );
            peer.out.offer_batch(frames);
            return Ok(());
        }
        if !room.operators.contains(&id) {
            return Err((482, format!("{channel} :You're not channel operator")));
        }
        let [sign @ (b'+' | b'-'), flag] = mode.as_bytes() else {
            return Err((461, "MODE :Expected one signed mode letter".to_owned()));
        };
        if !flag.is_ascii_alphabetic() {
            return Err((461, "MODE :Expected one signed mode letter".to_owned()));
        }
        let enable = *sign == b'+';
        let (_changed, target) = match (*flag, argument) {
            (b'o' | b'v', Some(nick)) if crate::valid_nick(nick.as_bytes()) => {
                let key = fold(nick);
                let (&other, peer) = self
                    .peers
                    .iter()
                    .find(|(_, p)| fold(&p.nick) == key)
                    .ok_or_else(|| (401, format!("{nick} :No such nick")))?;
                if !room.members.contains(&other) {
                    return Err((
                        441,
                        format!("{} {channel} :They aren't on that channel", peer.nick),
                    ));
                }
                let set = if *flag == b'o' {
                    &mut room.operators
                } else {
                    &mut room.voiced
                };
                let changed = if enable {
                    set.insert(other)
                } else {
                    set.remove(&other)
                };
                (changed, Some(peer.nick.clone()))
            }
            (b'b', Some(mask)) => {
                let mask = ban_mask(mask)
                    .ok_or_else(|| (696, format!("{channel} b * :Invalid ban mask")))?;
                let key = fold(&mask);
                let position = room.bans.iter().position(|old| fold(old) == key);
                match (enable, position) {
                    (true, None) if room.bans.len() == MAX_BANS => {
                        return Err((478, format!("{channel} b :Channel ban list is full")));
                    }
                    (true, None) => {
                        room.bans.push(mask.clone());
                        (true, Some(mask))
                    }
                    (false, Some(at)) => (true, Some(room.bans.remove(at))),
                    _ => (false, None),
                }
            }
            (b'k', Some(key))
                if enable
                    && (1..=64).contains(&key.len())
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_graphic() && !matches!(b, b',' | b':' | b'*')) =>
            {
                if room.key.is_some() {
                    return Err((467, format!("{channel} :Channel key already set")));
                }
                room.key = Some(key.as_bytes().to_vec());
                (true, Some(key.to_owned()))
            }
            // RFC 2812 defines `-k` with no parameter, so the removal echo must
            // not carry a placeholder argument.
            (b'k', _) if !enable => (room.key.take().is_some(), None),
            (b'l', Some(limit)) if enable => {
                let limit = limit
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=32).contains(n))
                    .ok_or_else(|| {
                        (
                            696,
                            format!("{channel} l * :Member limit must be 1 through 32"),
                        )
                    })?;
                (
                    room.limit.replace(limit) != Some(limit),
                    Some(limit.to_string()),
                )
            }
            (b'l', None) if !enable => (room.limit.take().is_some(), None),
            (b'i' | b'm' | b't', None) => {
                let state = match flag {
                    b'i' => &mut room.invite_only,
                    b'm' => &mut room.moderated,
                    _ => &mut room.topic_locked,
                };
                let changed = *state != enable;
                *state = enable;
                (changed, None)
            }
            (b'n', None) if enable => (false, None),
            (b'n', None) => {
                return Err((
                    472,
                    format!("n :No-external-messages is fixed for {channel}"),
                ));
            }
            (b'o' | b'v' | b'i' | b'm' | b't' | b'n' | b'b' | b'k' | b'l', _) => {
                return Err((
                    461,
                    "MODE :Wrong number of parameters for that mode".to_owned(),
                ));
            }
            _ => {
                return Err((
                    472,
                    format!("{} :Unknown channel mode for {channel}", char::from(*flag)),
                ));
            }
        };
        // The MODE line is echoed for every accepted request, including a no-op
        // such as `+i` on an already-invite-only room: client UIs commonly treat
        // that acknowledgement as confirmation and would otherwise hang.
        let mut message = format!(":{prefix} MODE {} {mode}", room.name);
        if let Some(nick) = target {
            message.push(' ');
            message.push_str(&nick);
        }
        message.push_str("\r\n");
        for member in &room.members {
            self.peers[member].out.offer(message.as_bytes());
        }
        Ok(())
    }

    pub(crate) fn kick(
        &mut self,
        id: u64,
        prefix: &str,
        channel: &str,
        nick: &str,
        reason: Option<&[u8]>,
    ) -> Result<(), ModeError> {
        let key = fold(channel);
        let room = self
            .rooms
            .get_mut(&key)
            .ok_or_else(|| (403, format!("{channel} :No such channel")))?;
        if !room.operators.contains(&id) {
            return Err((482, format!("{channel} :You're not channel operator")));
        }
        let target = fold(nick);
        let (&other, peer) = self
            .peers
            .iter()
            .find(|(_, p)| fold(&p.nick) == target)
            .ok_or_else(|| (401, format!("{nick} :No such nick")))?;
        if !room.members.contains(&other) {
            return Err((
                441,
                format!("{} {channel} :They aren't on that channel", peer.nick),
            ));
        }
        let head = format!(":{prefix} KICK {} {} :", room.name, peer.nick);
        let reason = reason.unwrap_or_else(|| self.peers[&id].nick.as_bytes());
        if head.len() + reason.len() + 2 > MAX_LINE_BYTES {
            return Err((417, format!("{channel} :Kick reason too long")));
        }
        let frame = trailing(head, reason);
        for member in &room.members {
            self.peers[member].out.offer(&frame);
        }
        room.remove(other);
        if room.members.is_empty() {
            self.rooms.remove(&key);
        }
        Ok(())
    }
}
