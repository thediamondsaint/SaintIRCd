use super::{Hub, MAX_LINE_BYTES, fold, trailing};

type ModeError = (u16, String);

impl Hub {
    pub(crate) fn channel_modes(&self, channel: &str) -> Option<(&str, String)> {
        let room = self.rooms.get(&fold(channel))?;
        let mut modes = String::from("+");
        if room.invite_only {
            modes.push('i');
        }
        if room.moderated {
            modes.push('m');
        }
        modes.push('n');
        if room.topic_locked {
            modes.push('t');
        }
        Some((&room.name, modes))
    }

    pub(crate) fn change_mode(
        &mut self,
        id: u64,
        prefix: &str,
        channel: &str,
        mode: &str,
        nick: Option<&str>,
    ) -> Result<(), ModeError> {
        let room = self
            .rooms
            .get_mut(&fold(channel))
            .ok_or_else(|| (403, format!("{channel} :No such channel")))?;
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
        let (changed, target) = match (*flag, nick) {
            (b'o' | b'v', Some(nick)) => {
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
                (changed, Some(peer.nick.as_str()))
            }
            (b'i' | b'm' | b't', None) => {
                let state = match flag {
                    b'i' => &mut room.invite_only,
                    b'm' => &mut room.moderated,
                    _ => &mut room.topic_locked,
                };
                let changed = *state != enable;
                *state = enable;
                if *flag == b'i' && !enable {
                    room.invitations.clear();
                }
                (changed, None)
            }
            (b'n', None) if enable => (false, None),
            (b'n', None) => return Err((472, "n :No-external-messages is fixed".to_owned())),
            (b'o' | b'v' | b'i' | b'm' | b't' | b'n', _) => {
                return Err((
                    461,
                    "MODE :Wrong number of parameters for that mode".to_owned(),
                ));
            }
            _ => return Err((472, format!("{} :Unknown channel mode", char::from(*flag)))),
        };
        if changed {
            let mut message = format!(":{prefix} MODE {} {mode}", room.name);
            if let Some(nick) = target {
                message.push(' ');
                message.push_str(nick);
            }
            message.push_str("\r\n");
            for member in &room.members {
                self.peers[member].out.offer(message.as_bytes());
            }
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
