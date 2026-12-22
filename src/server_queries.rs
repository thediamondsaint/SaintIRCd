use std::time::{SystemTime, UNIX_EPOCH};

use crate::{Registration, SERVER, VERSION, ascii, hub::glob_matches, valid_nick};

#[derive(Clone, Copy)]
pub(super) enum Query {
    Time,
    Admin,
    Info,
    Links,
    Stats,
    Whowas,
}

impl Query {
    pub(super) fn parse(command: &[u8]) -> Option<Self> {
        [
            Self::Time,
            Self::Admin,
            Self::Info,
            Self::Links,
            Self::Stats,
            Self::Whowas,
        ]
        .into_iter()
        .find(|query| command.eq_ignore_ascii_case(query.name().as_bytes()))
    }

    fn name(self) -> &'static str {
        match self {
            Self::Time => "TIME",
            Self::Admin => "ADMIN",
            Self::Info => "INFO",
            Self::Links => "LINKS",
            Self::Stats => "STATS",
            Self::Whowas => "WHOWAS",
        }
    }

    fn invalid(self, reg: &Registration<'_>) {
        reg.numeric(
            461,
            &format!("{} :Invalid or missing parameters", self.name()),
        );
    }

    fn local(self, reg: &Registration<'_>, target: Option<&[u8]>) -> bool {
        let Some(target) = target else {
            return true;
        };
        if server_mask(target) {
            if glob_matches(&target.to_ascii_lowercase(), SERVER.as_bytes()) {
                return true;
            }
            reg.numeric(402, &format!("{} :No such server", ascii(target)));
        } else {
            self.invalid(reg);
        }
        false
    }

    pub(super) fn reply(self, reg: &Registration<'_>, params: &[&[u8]]) {
        match self {
            Self::Time | Self::Admin | Self::Info => {
                if params.len() > 1 {
                    self.invalid(reg);
                    return;
                }
                if !self.local(reg, params.first().copied()) {
                    return;
                }
                match self {
                    Self::Time => {
                        let now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        reg.numeric(391, &format!("{SERVER} :Unix time {now} UTC"));
                    }
                    Self::Admin => {
                        reg.numeric(256, &format!("{SERVER} :Administrative info"));
                        reg.numeric(257, ":Local SaintIRCd instance");
                        reg.numeric(258, ":SaintIRCd project");
                        reg.numeric(259, ":https://github.com/thediamondsaint/SaintIRCd/issues");
                    }
                    Self::Info => {
                        let start = reg
                            .server
                            .started
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        reg.numeric(
                            371,
                            &format!(":{VERSION}; started at Unix time {start}; single-server IRC"),
                        );
                        reg.numeric(374, ":End of INFO list");
                    }
                    _ => unreachable!(),
                }
            }
            Self::Links => {
                let (remote, mask) = match params {
                    [] => (None, b"*".as_slice()),
                    [mask] => (None, *mask),
                    [remote, mask] => (Some(*remote), *mask),
                    _ => {
                        self.invalid(reg);
                        return;
                    }
                };
                if !server_mask(mask) {
                    self.invalid(reg);
                    return;
                }
                if self.local(reg, remote) {
                    let pattern = mask.to_ascii_lowercase();
                    if glob_matches(&pattern, SERVER.as_bytes()) {
                        reg.numeric(364, &format!("{SERVER} {SERVER} :0 SaintIRCd"));
                    }
                    reg.numeric(365, &format!("{} :End of LINKS list", ascii(mask)));
                }
            }
            Self::Stats => {
                if params.len() > 2 {
                    self.invalid(reg);
                    return;
                }
                let selector = match params.first().copied() {
                    None => '*',
                    Some([byte]) if byte.is_ascii_alphabetic() => char::from(*byte),
                    _ => {
                        self.invalid(reg);
                        return;
                    }
                };
                if self.local(reg, params.get(1).copied()) {
                    if selector.eq_ignore_ascii_case(&'u') {
                        let seconds = reg.server.uptime.elapsed().as_secs();
                        reg.numeric(
                            242,
                            &format!(
                                ":Server Up {} days, {:02}:{:02}:{:02}",
                                seconds / 86400,
                                seconds / 3600 % 24,
                                seconds / 60 % 60,
                                seconds % 60
                            ),
                        );
                    }
                    reg.numeric(219, &format!("{selector} :End of STATS report"));
                }
            }
            Self::Whowas => {
                let Some(nicks) = params.first().filter(|nicks| !nicks.is_empty()) else {
                    reg.numeric(431, ":No nickname given");
                    return;
                };
                let nicks: Vec<_> = nicks.split(|&byte| byte == b',').collect();
                if params.len() > 3 || nicks.len() > 8 || !nicks.iter().all(|nick| valid_nick(nick))
                {
                    self.invalid(reg);
                    return;
                }
                let limit = match params.get(1) {
                    None => 8,
                    Some(count) => match std::str::from_utf8(count)
                        .ok()
                        .and_then(|value| value.parse::<i32>().ok())
                    {
                        Some(n @ 1..=8) => n as usize,
                        // RFC 2812 treats nonpositive counts as unlimited; apply our response cap.
                        Some(_) => 8,
                        None => {
                            self.invalid(reg);
                            return;
                        }
                    },
                };
                if self.local(reg, params.get(2).copied()) {
                    let names: Vec<_> = nicks.into_iter().map(ascii).collect();
                    reg.server
                        .shared
                        .lock()
                        .expect("server state poisoned")
                        .hub
                        .whowas(reg.id, &names, limit);
                }
            }
        }
    }
}

fn server_mask(target: &[u8]) -> bool {
    (1..=253).contains(&target.len())
        && target
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'*' | b'?'))
}
