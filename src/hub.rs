use std::collections::{BTreeSet, HashMap};

use crate::{MAX_LINE_BYTES, Output, SERVER, fold};

#[derive(Default)]
pub(crate) struct Hub {
    peers: HashMap<u64, Peer>,
    rooms: HashMap<String, Room>,
}

struct Peer {
    nick: String,
    out: Output,
}

struct Room {
    name: String,
    members: BTreeSet<u64>,
    topic: Vec<u8>,
}

// Leave room for the longest channel name, sender prefix, and numeric fields.
const MAX_TOPIC_BYTES: usize = 350;

impl Hub {
    pub(crate) fn list(&self, id: u64) {
        let peer = &self.peers[&id];
        let nick = &peer.nick;
        let mut frames = format!(":{SERVER} 321 {nick} Channel :Users Name\r\n").into_bytes();
        let mut rooms: Vec<_> = self.rooms.values().collect();
        rooms.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        for room in rooms {
            frames.extend(trailing(
                format!(
                    ":{SERVER} 322 {nick} {} {} :",
                    room.name,
                    room.members.len()
                ),
                &room.topic,
            ));
        }
        frames.extend_from_slice(format!(":{SERVER} 323 {nick} :End of LIST\r\n").as_bytes());
        // The listener and per-client channel caps bound the snapshot size.
        peer.out.offer_batch(frames);
    }

    pub(crate) fn topic(
        &mut self,
        id: u64,
        prefix: &str,
        name: &str,
        text: Option<&[u8]>,
    ) -> Result<(), u16> {
        let room = self.rooms.get_mut(&fold(name)).ok_or(403_u16)?;
        let peer = &self.peers[&id];
        match text {
            Some(_) if !room.members.contains(&id) => return Err(442),
            Some(text) if text.len() > MAX_TOPIC_BYTES => return Err(417),
            Some(text) => {
                room.topic = text.to_vec();
                let frame = trailing(format!(":{prefix} TOPIC {} :", room.name), text);
                for member in &room.members {
                    self.peers[member].out.offer(&frame);
                }
            }
            None => peer.out.offer(&topic_reply(&peer.nick, room)),
        }
        Ok(())
    }

    pub(crate) fn part(
        &mut self,
        id: u64,
        prefix: &str,
        name: &str,
        reason: Option<&[u8]>,
    ) -> Result<(), u16> {
        let key = fold(name);
        let room = self.rooms.get_mut(&key).ok_or(403_u16)?;
        if !room.members.contains(&id) {
            return Err(442);
        }
        let mut frame = format!(":{prefix} PART {}", room.name).into_bytes();
        if let Some(reason) = reason {
            if frame.len() + reason.len() + 4 > MAX_LINE_BYTES {
                return Err(417);
            }
            frame.extend_from_slice(b" :");
            frame.extend_from_slice(reason);
        }
        frame.extend_from_slice(b"\r\n");
        for member in &room.members {
            self.peers[member].out.offer(&frame);
        }
        room.members.remove(&id);
        if room.members.is_empty() {
            self.rooms.remove(&key);
        }
        Ok(())
    }

    pub(crate) fn add(&mut self, id: u64, nick: String, out: Output) {
        self.peers.insert(id, Peer { nick, out });
    }

    pub(crate) fn rename(&mut self, id: u64, old_prefix: &str, nick: &str) {
        let Some(peer) = self.peers.get_mut(&id) else {
            return;
        };
        peer.nick = nick.to_owned();
        let mut recipients = self.shared_peers(id);
        recipients.insert(id);
        self.broadcast(
            recipients,
            &format!(":{old_prefix} NICK :{nick}\r\n").into_bytes(),
        );
    }

    pub(crate) fn join(&mut self, id: u64, prefix: &str, name: &str) -> Result<(), u16> {
        let key = fold(name);
        if self
            .rooms
            .get(&key)
            .is_some_and(|room| room.members.contains(&id))
        {
            return Ok(());
        }
        if self
            .rooms
            .values()
            .filter(|room| room.members.contains(&id))
            .count()
            >= 16
        {
            return Err(405);
        }
        let room = self.rooms.entry(key).or_insert_with(|| Room {
            name: name.to_owned(),
            members: BTreeSet::new(),
            topic: Vec::new(),
        });
        room.members.insert(id);
        let room = &*room;
        let msg = format!(":{prefix} JOIN {}\r\n", room.name);
        for recipient in &room.members {
            self.peers[recipient].out.offer(msg.as_bytes());
        }
        let peer = &self.peers[&id];
        if !room.topic.is_empty() {
            peer.out.offer(&topic_reply(&peer.nick, room));
        }
        let head = format!(":{SERVER} 353 {} = {} :", peer.nick, room.name);
        let mut row = head.clone();
        for member in &room.members {
            let nick = &self.peers[member].nick;
            if row.len() + nick.len() + 3 > MAX_LINE_BYTES {
                row.push_str("\r\n");
                peer.out.offer(row.as_bytes());
                row = head.clone();
            }
            if row.len() > head.len() {
                row.push(' ');
            }
            row.push_str(nick);
        }
        row.push_str("\r\n");
        peer.out.offer(row.as_bytes());
        peer.out.offer(
            format!(
                ":{SERVER} 366 {} {} :End of NAMES list\r\n",
                peer.nick, room.name
            )
            .as_bytes(),
        );
        Ok(())
    }

    pub(crate) fn message(
        &self,
        id: u64,
        prefix: &str,
        target: &str,
        body: &[u8],
    ) -> Result<(), u16> {
        if target.starts_with('#') {
            let room = self.rooms.get(&fold(target)).ok_or(403_u16)?;
            if !room.members.contains(&id) {
                return Err(404);
            }
            let frame = relay(prefix, &room.name, body)?;
            self.broadcast(
                room.members.iter().copied().filter(|&other| other != id),
                &frame,
            );
        } else {
            let key = fold(target);
            let peer = self
                .peers
                .values()
                .find(|peer| fold(&peer.nick) == key)
                .ok_or(401_u16)?;
            peer.out.offer(&relay(prefix, &peer.nick, body)?);
        }
        Ok(())
    }

    pub(crate) fn leave(&mut self, id: u64, prefix: &str, reason: &str) {
        let recipients = self.shared_peers(id);
        self.peers.remove(&id);
        self.rooms.retain(|_, room| {
            room.members.remove(&id);
            !room.members.is_empty()
        });
        let head = format!(":{prefix} QUIT :");
        let reason = if head.len() + reason.len() + 2 <= MAX_LINE_BYTES {
            reason
        } else {
            "Leaving"
        };
        self.broadcast(recipients, format!("{head}{reason}\r\n").as_bytes());
    }

    fn shared_peers(&self, id: u64) -> BTreeSet<u64> {
        self.rooms
            .values()
            .filter(|room| room.members.contains(&id))
            .flat_map(|room| room.members.iter().copied())
            .filter(|&peer| peer != id)
            .collect()
    }

    fn broadcast(&self, recipients: impl IntoIterator<Item = u64>, frame: &[u8]) {
        for id in recipients {
            self.peers[&id].out.offer(frame);
        }
    }
}

fn topic_reply(nick: &str, room: &Room) -> Vec<u8> {
    if room.topic.is_empty() {
        trailing(
            format!(":{SERVER} 331 {nick} {} :", room.name),
            b"No topic is set",
        )
    } else {
        trailing(format!(":{SERVER} 332 {nick} {} :", room.name), &room.topic)
    }
}

fn trailing(head: String, text: &[u8]) -> Vec<u8> {
    let mut frame = head.into_bytes();
    frame.extend_from_slice(text);
    frame.extend_from_slice(b"\r\n");
    debug_assert!(frame.len() <= MAX_LINE_BYTES);
    frame
}

fn relay(prefix: &str, target: &str, text: &[u8]) -> Result<Vec<u8>, u16> {
    let mut frame = format!(":{prefix} PRIVMSG {target} :").into_bytes();
    if frame.len() + text.len() + 2 > MAX_LINE_BYTES {
        return Err(417);
    }
    frame.extend_from_slice(text);
    frame.extend_from_slice(b"\r\n");
    Ok(frame)
}
