use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{MAX_LINE_BYTES, Output, SERVER, fold};

mod moderation;
pub(crate) use moderation::glob_matches;

#[derive(Default)]
pub(crate) struct Hub {
    peers: HashMap<u64, Peer>,
    rooms: HashMap<String, Room>,
    history: VecDeque<PastNick>,
}

struct PastNick {
    nick: String,
    folded: String,
    user: String,
    realname: Vec<u8>,
    at: u64,
}

impl From<&Peer> for PastNick {
    fn from(peer: &Peer) -> Self {
        Self {
            nick: peer.nick.clone(),
            folded: fold(&peer.nick),
            user: peer.user.clone(),
            realname: peer.realname.clone(),
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }
}

struct Peer {
    nick: String,
    user: String,
    realname: Vec<u8>,
    away: Vec<u8>,
    out: Output,
}

#[derive(Default)]
struct Room {
    name: String,
    members: BTreeSet<u64>,
    topic: Vec<u8>,
    operators: BTreeSet<u64>,
    voiced: BTreeSet<u64>,
    invitations: BTreeSet<u64>,
    invite_only: bool,
    moderated: bool,
    topic_locked: bool,
    key: Option<Vec<u8>>,
    limit: Option<usize>,
    bans: Vec<String>,
}

impl Room {
    fn remove(&mut self, id: u64) {
        self.members.remove(&id);
        self.operators.remove(&id);
        self.voiced.remove(&id);
        self.invitations.remove(&id);
    }

    fn status(&self, id: u64, multi_prefix: bool) -> &'static str {
        if self.operators.contains(&id) {
            if multi_prefix && self.voiced.contains(&id) {
                "@+"
            } else {
                "@"
            }
        } else if self.voiced.contains(&id) {
            "+"
        } else {
            ""
        }
    }
}

// Leave room for the longest channel name, sender prefix, and numeric fields.
const MAX_TOPIC_BYTES: usize = 350;

impl Hub {
    pub(crate) fn list(&self, id: u64, filter: &[&str]) {
        let peer = &self.peers[&id];
        let nick = &peer.nick;
        let mut frames = format!(":{SERVER} 321 {nick} Channel :Users Name\r\n").into_bytes();
        let keys: Vec<_> = filter.iter().map(|name| fold(name)).collect();
        let mut rooms: Vec<_> = self
            .rooms
            .iter()
            .filter_map(|(key, room)| (keys.is_empty() || keys.contains(key)).then_some(room))
            .collect();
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

    pub(crate) fn invite(
        &mut self,
        id: u64,
        prefix: &str,
        nick: &str,
        channel: &str,
    ) -> Result<(), (u16, String)> {
        let room = self
            .rooms
            .get_mut(&fold(channel))
            .ok_or_else(|| (403, format!("{channel} :No such channel")))?;
        if !room.members.contains(&id) {
            return Err((442, format!("{channel} :You're not on that channel")));
        }
        if room.invite_only && !room.operators.contains(&id) {
            return Err((482, format!("{channel} :You're not channel operator")));
        }
        let target = fold(nick);
        let (other_id, other) = self
            .peers
            .iter()
            .find(|(_, p)| fold(&p.nick) == target)
            .ok_or_else(|| (401, format!("{nick} :No such nick")))?;
        if room.members.contains(other_id) {
            return Err((
                443,
                format!("{} {} :is already on channel", other.nick, room.name),
            ));
        }
        if room.operators.contains(&id) {
            room.invitations.insert(*other_id);
        }
        let peer = &self.peers[&id];
        peer.out.offer(
            format!(
                ":{SERVER} 341 {} {} {}\r\n",
                peer.nick, other.nick, room.name
            )
            .as_bytes(),
        );
        other
            .out
            .offer(format!(":{prefix} INVITE {} :{}\r\n", other.nick, room.name).as_bytes());
        Ok(())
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
            Some(_) if room.topic_locked && !room.operators.contains(&id) => return Err(482),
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
        room.remove(id);
        if room.members.is_empty() {
            self.rooms.remove(&key);
        }
        Ok(())
    }

    pub(crate) fn part_all(&mut self, id: u64, prefix: &str) {
        let mut channels: Vec<_> = self
            .rooms
            .values()
            .filter(|room| room.members.contains(&id))
            .map(|room| room.name.clone())
            .collect();
        channels.sort_unstable();
        for channel in channels {
            let _ = self.part(id, prefix, &channel, None);
        }
    }

    pub(crate) fn add(
        &mut self,
        id: u64,
        nick: String,
        user: String,
        realname: Vec<u8>,
        out: Output,
    ) {
        self.peers.insert(
            id,
            Peer {
                nick,
                user,
                realname,
                away: Vec::new(),
                out,
            },
        );
    }

    pub(crate) fn counts(&self) -> (usize, usize) {
        (self.peers.len(), self.rooms.len())
    }

    pub(crate) fn away(&mut self, id: u64, text: &[u8]) {
        self.peers.get_mut(&id).expect("registered peer").away = text.to_vec();
    }

    pub(crate) fn presence(&self, id: u64, nicks: &[&str], userhost: bool) {
        let peer = &self.peers[&id];
        let code = if userhost { "302" } else { "303" };
        let list = nicks
            .iter()
            .filter_map(|nick| self.find_peer(nick))
            .map(|other| {
                if userhost {
                    let status = if other.away.is_empty() { '+' } else { '-' };
                    format!("{}={status}{}@localhost", other.nick, other.user)
                } else {
                    other.nick.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        peer.out.offer(&trailing(
            format!(":{SERVER} {code} {} :", peer.nick),
            list.as_bytes(),
        ));
    }

    pub(crate) fn names(&self, id: u64, channel: &str, multi_prefix: bool) {
        let peer = &self.peers[&id];
        let room = self.rooms.get(&fold(channel));
        let mut frames = Vec::new();
        if channel == "*" {
            let mut rooms: Vec<_> = self.rooms.values().collect();
            rooms.sort_unstable_by(|a, b| a.name.cmp(&b.name));
            for room in rooms {
                self.names_rows(
                    &peer.nick,
                    "=",
                    &room.name,
                    room.members.iter().copied(),
                    multi_prefix,
                    &mut frames,
                );
            }
            let unjoined = self
                .peers
                .keys()
                .filter(|id| !self.rooms.values().any(|room| room.members.contains(id)))
                .copied();
            self.names_rows(&peer.nick, "*", "*", unjoined, multi_prefix, &mut frames);
        } else if let Some(room) = room {
            self.names_rows(
                &peer.nick,
                "=",
                &room.name,
                room.members.iter().copied(),
                multi_prefix,
                &mut frames,
            );
        }
        let name = room.map_or(channel, |room| &room.name);
        frames.extend_from_slice(
            format!(":{SERVER} 366 {} {name} :End of NAMES list\r\n", peer.nick).as_bytes(),
        );
        peer.out.offer_batch(frames);
    }

    pub(crate) fn who(&self, id: u64, mask: &str, multi_prefix: bool) {
        let peer = &self.peers[&id];
        let mut frames = Vec::new();
        let mut append = |channel: &str, other: &Peer, role: &str| {
            let status = if other.away.is_empty() { 'H' } else { 'G' };
            frames.extend(trailing(
                format!(
                    ":{SERVER} 352 {} {channel} {} localhost {SERVER} {} {status}{role} :0 ",
                    peer.nick, other.user, other.nick
                ),
                &other.realname,
            ));
        };
        if let Some(room) = self.rooms.get(&fold(mask)) {
            for member in &room.members {
                append(
                    &room.name,
                    &self.peers[member],
                    room.status(*member, multi_prefix),
                );
            }
        } else if mask == "0" || mask == "*" {
            for other in self.peers.values() {
                append("*", other, "");
            }
        } else if let Some(other) = self.find_peer(mask) {
            append("*", other, "");
        }
        frames.extend_from_slice(
            format!(":{SERVER} 315 {} {mask} :End of WHO list\r\n", peer.nick).as_bytes(),
        );
        peer.out.offer_batch(frames);
    }

    pub(crate) fn whois(&self, id: u64, target: &str, multi_prefix: bool) {
        let peer = &self.peers[&id];
        let req = &peer.nick;
        let mut frames = Vec::new();
        if let Some((other_id, other)) = self
            .peers
            .iter()
            .find(|(_, p)| fold(&p.nick) == fold(target))
        {
            let nick = &other.nick;
            if !other.away.is_empty() {
                frames.extend(trailing(
                    format!(":{SERVER} 301 {req} {nick} :"),
                    &other.away,
                ));
            }
            frames.extend(trailing(
                format!(":{SERVER} 311 {req} {nick} {} localhost * :", other.user),
                &other.realname,
            ));
            frames.extend_from_slice(
                format!(":{SERVER} 312 {req} {nick} {SERVER} :SaintIRCd\r\n").as_bytes(),
            );
            let mut channels: Vec<_> = self
                .rooms
                .values()
                .filter(|r| r.members.contains(other_id))
                .map(|r| (r.name.as_str(), r.status(*other_id, multi_prefix)))
                .collect();
            channels.sort_unstable();
            let head = format!(":{SERVER} 319 {req} {nick} :");
            let mut row = head.clone();
            for (channel, role) in channels {
                if row.len() + channel.len() + role.len() + 3 > MAX_LINE_BYTES {
                    frames.extend(trailing(row, b""));
                    row = head.clone();
                }
                if row.len() > head.len() {
                    row.push(' ');
                }
                row.push_str(role);
                row.push_str(channel);
            }
            if row.len() > head.len() {
                frames.extend(trailing(row, b""));
            }
            frames.extend_from_slice(
                format!(":{SERVER} 318 {req} {nick} :End of WHOIS list\r\n").as_bytes(),
            );
        } else {
            frames.extend_from_slice(format!(":{SERVER} 401 {req} {target} :No such nick\r\n:{SERVER} 318 {req} {target} :End of WHOIS list\r\n").as_bytes());
        }
        peer.out.offer_batch(frames);
    }

    pub(crate) fn whowas(&self, id: u64, names: &[&str], limit: usize) {
        let peer = &self.peers[&id];
        let req = &peer.nick;
        let mut frames = Vec::new();
        for nick in names {
            let key = fold(nick);
            let mut matches = self
                .history
                .iter()
                .rev()
                .filter(|past| past.folded == key)
                .take(limit)
                .peekable();
            if matches.peek().is_none() {
                frames.extend(trailing(
                    format!(":{SERVER} 406 {req} {nick} :"),
                    b"There was no such nickname",
                ));
            }
            for past in matches {
                frames.extend(trailing(
                    format!(
                        ":{SERVER} 314 {req} {} {} localhost * :",
                        past.nick, past.user
                    ),
                    &past.realname,
                ));
                frames.extend(trailing(
                    format!(
                        ":{SERVER} 312 {req} {} {SERVER} :Unix time {}",
                        past.nick, past.at
                    ),
                    b"",
                ));
            }
        }
        frames.extend(trailing(
            format!(":{SERVER} 369 {req} {} :End of WHOWAS", names.join(",")),
            b"",
        ));
        peer.out.offer_batch(frames);
    }

    fn remember(&mut self, past: PastNick) {
        if self.history.len() == 128 {
            self.history.pop_front();
        }
        self.history.push_back(past);
    }

    fn find_peer(&self, nick: &str) -> Option<&Peer> {
        let key = fold(nick);
        self.peers.values().find(|peer| fold(&peer.nick) == key)
    }

    pub(crate) fn rename(&mut self, id: u64, old_prefix: &str, nick: &str) {
        let Some(peer) = self.peers.get_mut(&id) else {
            return;
        };
        let past = (fold(nick) != fold(&peer.nick)).then(|| PastNick::from(&*peer));
        peer.nick = nick.to_owned();
        if let Some(past) = past {
            self.remember(past);
        }
        let mut recipients = self.shared_peers(id);
        recipients.insert(id);
        self.broadcast(
            recipients,
            &format!(":{old_prefix} NICK :{nick}\r\n").into_bytes(),
        );
    }

    pub(crate) fn join(
        &mut self,
        id: u64,
        prefix: &str,
        name: &str,
        key_arg: Option<&[u8]>,
        multi_prefix: bool,
    ) -> Result<(), u16> {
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
            operators: BTreeSet::from([id]),
            ..Room::default()
        });
        let invited = room.invitations.contains(&id);
        if !invited && room.banned(prefix) {
            return Err(474);
        }
        if room.invite_only && !invited {
            return Err(473);
        }
        if room.limit.is_some_and(|limit| room.members.len() >= limit) {
            return Err(471);
        }
        if room.key.as_deref().is_some_and(|key| Some(key) != key_arg) {
            return Err(475);
        }
        room.invitations.remove(&id);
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
        self.names(id, name, multi_prefix);
        Ok(())
    }

    fn names_rows(
        &self,
        target: &str,
        symbol: &str,
        room: &str,
        members: impl IntoIterator<Item = u64>,
        multi_prefix: bool,
        frames: &mut Vec<u8>,
    ) {
        let head = format!(":{SERVER} 353 {target} {symbol} {room} :");
        let mut row = head.clone();
        let room = self.rooms.get(&fold(room));
        for member in members {
            let nick = &self.peers[&member].nick;
            let status = room.map_or("", |room| room.status(member, multi_prefix));
            if row.len() + nick.len() + status.len() + 3 > MAX_LINE_BYTES {
                row.push_str("\r\n");
                frames.extend_from_slice(row.as_bytes());
                row = head.clone();
            }
            if row.len() > head.len() {
                row.push(' ');
            }
            row.push_str(status);
            row.push_str(nick);
        }
        if row.len() > head.len() {
            row.push_str("\r\n");
            frames.extend_from_slice(row.as_bytes());
        }
    }

    pub(crate) fn message(
        &self,
        id: u64,
        prefix: &str,
        target: &str,
        body: &[u8],
        command: &str,
    ) -> Result<(), u16> {
        if target.starts_with('#') {
            let room = self.rooms.get(&fold(target)).ok_or(403_u16)?;
            if !room.members.contains(&id)
                || (room.status(id, false).is_empty() && (room.moderated || room.banned(prefix)))
            {
                return Err(404);
            }
            let frame = relay(prefix, command, &room.name, body)?;
            self.broadcast(
                room.members.iter().copied().filter(|&other| other != id),
                &frame,
            );
        } else {
            let peer = self.find_peer(target).ok_or(401_u16)?;
            let frame = relay(prefix, command, &peer.nick, body)?;
            if command == "PRIVMSG" && !peer.away.is_empty() {
                let sender = &self.peers[&id];
                sender.out.offer(&trailing(
                    format!(":{SERVER} 301 {} {} :", sender.nick, peer.nick),
                    &peer.away,
                ));
            }
            peer.out.offer(&frame);
        }
        Ok(())
    }

    pub(crate) fn leave(&mut self, id: u64, prefix: &str, reason: &str) {
        let recipients = self.shared_peers(id);
        if let Some(peer) = self.peers.remove(&id) {
            self.remember(PastNick::from(&peer));
        }
        self.rooms.retain(|_, room| {
            room.remove(id);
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

fn relay(prefix: &str, command: &str, target: &str, text: &[u8]) -> Result<Vec<u8>, u16> {
    let mut frame = format!(":{prefix} {command} {target} :").into_bytes();
    if frame.len() + text.len() + 2 > MAX_LINE_BYTES {
        return Err(417);
    }
    frame.extend_from_slice(text);
    frame.extend_from_slice(b"\r\n");
    Ok(frame)
}
