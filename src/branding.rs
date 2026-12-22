//! Branding: the terminal banner and the in-session message of the day.
//!
//! The ASCII halo daemon mirrors `docs/assets/halo-daemon.svg` so the terminal,
//! the project site and the README show the same mascot. Every art line stays
//! under 76 columns: an IRC line is capped at 512 bytes including the numeric
//! prefix, and narrow client windows wrap anything wider.

/// Printed once when the daemon starts, in a terminal.
pub const BANNER: &str = r#"
                    .-"""""-.
                 .-'  .---.  '-.
                /     /   \     \
               |     | o o |     |
               |     |  ^  |     |
                \     \ '-' /     /
                 '-._  '---'  _.-'
                     '-.....-'

    ____    _    ___ _   _ _____ ___ ____   ____ ____
   / ___|  / \  |_ _| \ | |_   _|_ _|  _ \ / ___|  _ \
   \___ \ / _ \  | ||  \| | | |  | || |_) | |   | | | |
    ___) / ___ \ | || |\  | | |  | ||  _ <| |___| |_| |
   |____/_/   \_\___|_| \_| |_| |___|_| \_\\____|____/

   a small single-server IRC daemon
"#;

/// The message of the day delivered as `375`/`372`/`376` on registration.
///
/// Kept as plain ASCII with no colour escapes so it renders identically in a
/// terminal client, a GUI client and a pager.
pub fn motd() -> Vec<String> {
    let art = [
        r#"                    .-"""""-."#,
        r#"                 .-'  .---.  '-."#,
        r#"                /     /   \     \"#,
        r#"               |     | o o |     |"#,
        r#"               |     |  ^  |     |"#,
        r#"                \     \ '-' /     /"#,
        r#"                 '-._  '---'  _.-'"#,
        r#"                     '-.....-'"#,
    ];
    let mut lines: Vec<String> = art.iter().map(|line| (*line).to_owned()).collect();
    lines.push(String::new());
    lines.push(format!("{VERSION} is up and watching over this channel."));
    lines.push(String::new());
    lines.push("  join        /join #room              walk into a room".to_owned());
    lines.push("  talk        hello                    type and press enter".to_owned());
    lines.push("  topic       /topic #room :text       set what the room is about".to_owned());
    lines.push("  invite only /quote MODE #room +i     only invited people get in".to_owned());
    lines.push("  keyed       /quote MODE #room +k s3cret   needs the key to enter".to_owned());
    lines.push("  capped      /quote MODE #room +l 5   at most five people".to_owned());
    lines.push("  banned      /quote MODE #room +b *!*@host   keep a host out".to_owned());
    lines.push("  leaving     /part #room  or  /quit :reason".to_owned());
    lines.push(String::new());
    lines.push("  rooms are in memory only: a restart clears them.".to_owned());
    lines.push("  be kind, and mind the halo.".to_owned());
    lines
}

/// The version string, shared by the banner, `VERSION` and `004`.
pub const VERSION: &str = concat!("SaintIRCd-", env!("CARGO_PKG_VERSION"));
