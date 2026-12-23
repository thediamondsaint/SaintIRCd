# SaintIRCd

<img src="docs/assets/halo-daemon.svg" alt="A rust-orange daemon with a golden halo" width="176" align="right">

**A little daemon with a halo.**

A small, single-server IRC daemon written from scratch in Rust. The current build supports local, in-memory chat. Harbor IRC is the first compatibility target; this is not a public or fully IRC-compatible server.

[Project site](https://thediamondsaint.github.io/SaintIRCd/) · [Illustrated wire guide](https://thediamondsaint.github.io/SaintIRCd/wire-guide.html) · [Build roadmap](#build-order)

## Download for Windows

Grab `saintircd-0.2.0-windows-x86_64.zip` from the [latest release](https://github.com/thediamondsaint/SaintIRCd/releases/latest), unpack it, and run it in a terminal:

```sh
saintircd.exe
```

The halo daemon appears on the start screen, followed by the listening address and the limits in force:

```
       .-~~~~~~~~~-.
     .'             '.
     (               )
     '.             .'
       '-.........-'

   \                   /
    \\               //
       .-'''''''''-.
     .'             '.
     (               )
     (               )
         o       o
     (               )
         \       /
           \___/
      (             )
       '.         .'
        '-.......-'
       _||_     _||_
     ~~~~~~~~~~~~~~~~~

   ▄█▀▀▀    ▄██▄   ▀▀██▀▀  ██▄ ██  ▀▀██▀▀
   ▀█▄▄▄   ██░░██    ██    ██▀███    ██
    ░░░██  ██▀▀██    ██    ██ ░██    ██
    ▀▀▀▀░  ▀▀  ▀▀  ▀▀▀▀▀▀  ▀▀  ▀▀    ▀▀

   ▀▀██▀▀  ██▀▀█▄  ▄█▀▀▀▀  ██▀▀█▄
     ██    ██▄▄█▀  ██      ██  ██
     ██    ██░▀█▄  ██      ██  ██
   ▀▀▀▀▀▀  ▀▀  ▀▀  ░▀▀▀▀▀  ▀▀▀▀▀░

   a small single-server IRC daemon
  version    SaintIRCd-0.2.0  (release build)
  plaintext  127.0.0.1:6667
  limits     32 clients, 4 per address
  stop       press Ctrl+C

SaintIRCd listening on 127.0.0.1:6667 (plaintext)
```

The same daemon greets every client that connects, as the message of the day: `375`/`372`/`376` carrying the imp, the wordmark and a short command card. `--motd FILE` serves your own greeting instead, `--no-motd` answers `422`, `--plain-art` swaps the block wordmark for an ASCII one for clients that mangle multi-byte characters, `--version` prints the banner and `--help` lists every option.

SAINT is set over IRCD in a bold 6x7 bitmap font defined in `src/branding.rs` with a drop shadow, so the letterforms have identical weight and spacing and the lockup stays narrow, and the imp is placed with mirrored coordinates so its silhouette is symmetric. The glyphs and the imp are the project's own drawing: the popular heavy banner FIGfonts (`ansi_shadow`, `ansi_regular`) ship with no author or licence line, so only the *technique* of heavy stems plus a drop shadow is borrowed from them. Both are covered by tests.

`SHA256SUMS.txt` accompanies the download. The build is a single executable with no runtime dependency beyond Windows itself.

## Run from source

```sh
cargo run --locked            # plaintext on 127.0.0.1:6667
cargo run --locked -- --tls-cert cert.pem --tls-key key.pem --generate-self-signed
```


The server listens on `127.0.0.1:6667`. In Harbor IRC, choose **Connect**, enter that address and port, and **turn off TLS**. Connect with two different nicknames, join the same `#channel` directly or through **Browse channels**, and try channel and private messages or `/part`. The browser shows live rooms, member counts, and topics. Channel members can use `/quote TOPIC #channel :Welcome aboard` to set a topic or `/quote TOPIC #channel :` to clear it.

Harbor connects over TLS too: point it at the TLS port with **TLS on** once its certificate is trusted, or keep TLS off for the plaintext listener. The server supports legacy and IRCv3 CAP registration, including opt-in `multi-prefix` for `NAMES`, `WHO`, and `WHOIS`. `TIME`, `INFO`, `ADMIN`, `LINKS`, `STATS u`, and bounded in-memory `WHOWAS` work on the local server. `JOIN`, `PART`, `LIST`, `NAMES`, and message targets accept bounded comma-separated lists; `JOIN 0` leaves all rooms. Idle clients are probed with `PING`, and every accepted connection gets a 3-second socket write timeout from the shared serve path, so a wedged peer is reaped instead of stalling its writer thread. TLS is available on a second listener. See the [protocol support checklist](docs/irc-interop.md#current-support-and-gaps) for exact coverage. No SASL, federation, persistence, or IRCv3 message tagging yet.

**TLS:** `--tls-cert PATH --tls-key PATH` opens a TLS listener (default port `6697`) alongside plaintext. Add `--generate-self-signed` and the daemon writes a certificate for `localhost` and `127.0.0.1` if the files are missing, which is enough for a loopback test with a client that trusts it. Add `--no-plaintext` to serve only TLS. The transport is `rustls` with the `ring` provider, so no OpenSSL is needed; that makes TLS the project's only non-standard dependency, and it is used for nothing else.

**Listening options:** `saintircd [--bind ADDR] [--port PORT] [--tls-port PORT] [--tls-cert PATH --tls-key PATH] [--generate-self-signed] [--no-plaintext] [--max-clients N] [--max-per-address N] [--allow-public]`. The default stays `127.0.0.1:6667`. A non-loopback bind is refused unless `--allow-public` is also passed, because this build has no TLS and traffic would be in the clear.

**Admission limits:** 32 sessions overall and 4 per source address by default, so one host cannot take every slot by opening connections in a loop. A refused connection is closed immediately, before a session thread starts, and the reason is logged.

**Outbound limits:** a session that stops reading is closed once its outbound queue (512 batches) or its unacknowledged byte budget (1 MiB) is exceeded, with the reason logged and counted. The daemon also logs a counters line every 60 seconds while running.

**Rate limits:** each session may burst 60 inbound commands and then sustains 20 per second; a client past that is sent `ERROR :Excess flood` and disconnected, with the count reported. The idle timer still ends a session that stalls while holding a slot.

**Operational behaviour:** the accept loop survives transient failures (a signal, a per-connection abort, or running out of descriptors) by logging and retrying with bounded backoff instead of exiting, and a failed session thread drops only that client. A panic inside one session no longer ends the process: the shared-state lock is recovered, counted, and logged, with a warning that room state may be inconsistent. A client whose outbound queue overflows is closed and counted rather than left to stall others.

**Moderation:** the first person in a new channel becomes an operator (`@`). In Harbor, use `/quote MODE #channel +i` for invite-only, `+m` for moderated chat, `+t` for operator-only topic changes, `+v Nick` to grant voice, or `+o Nick` to grant operator status. Use `/quote INVITE Nick #channel` or `/quote KICK #channel Nick :reason`. Set a room key with `/quote MODE #channel +k yourkey`, cap membership with `+l 10`, and manage ban masks with `+b Nick!*@*` or `-b Nick!*@*` (omit the mask to list bans). A keyed join is `/quote JOIN #channel yourkey`. Modes change one at a time; `+n` is fixed. An unrecognized channel mode letter returns `472` and a `+b` past the 32-mask ceiling returns `478`, both naming the channel. Channel keys are access controls, not encrypted secrets. Grant another operator before leaving if the room needs to remain manageable; roles are removed when a member leaves.

```sh
cargo test --offline
cargo fmt -- --check
cargo clippy --offline --all-targets -- -D warnings
```

That suite is 47 tests: 12 unit tests over the library, 12 over the binary's
argument handling, and integration tests for framing and ping, the Harbor client
flows, and TLS. `cargo fmt --check` and Clippy with `-D warnings` are part of the
gate, not suggestions. CI runs all three on Windows and Ubuntu for every push.

With Harbor's Python source and Tk available, the desktop smoke test can run against a fresh server process (leave port 6667 free): `python -B tests/harbor_ui.py PATH_TO_HARBOR target/debug/saintircd.exe`. Build the debug executable with `cargo build --offline` first.

The separate client-library smoke test uses Python `irc==20.5.0` (test-only): `python -B tests/independent_irc.py target/debug/saintircd.exe`. It verifies a second IRC implementation's event parsing and session flow, not another graphical client.

## Concepts

- **Framing.** TCP is a byte stream, not a stream of messages. Buffer incoming bytes until a CRLF (`\r\n`) ends a line. One read may contain half a line or several lines. For the initial untagged protocol, cap each line at 512 bytes including CRLF; reject an overlong line without continuing to grow the buffer.
- **Parsing.** Turn a line into a command and parameters. In `PRIVMSG #rust :hello world`, the colon starts a trailing parameter that preserves spaces. The parser does not know about sockets or users.
- **State.** A new connection is unregistered. Once it has a valid `NICK` and `USER`, send welcome numeric `001`. Keep one authoritative map for nicknames and one for channel membership. Derive sender identity from the connection, not from a prefix supplied by the client.
- **Routing.** Commands update state and produce replies for one or more connections. Keep protocol state independent of I/O so routing can be tested without sockets. Start with one state owner and bounded per-client outbound queues so a slow reader does not stall everyone.

## Protocol reference

The [in-depth wire guide](docs/irc-wire-guide.md) explains framing, session state, channel behavior, and exact request/reply examples. It marks the original source snapshot and the subsequent registration changes separately.

[IRC protocol notes](docs/irc-protocol.md) map the RFC wire rules, commands, and numerics to the SaintIRCd milestones. The original RFC texts are saved under `docs/rfc/`. The [acceptance and interoperability checklist](docs/irc-interop.md) adds concrete wire fixtures, concurrency checks, and the real-client test plan.

## Build order

See the [file-sharing design](docs/file-sharing-design.md) for options after core client compatibility.

| Slice | Acceptance check |
| --- | --- |
| 1. Framing and `PING` | Over loopback, `PING :hello\r\n` returns `PONG :hello\r\n`, including when the command is split across reads. Two commands in one write get two replies. An oversized line is rejected. |
| 2. Registration | `NICK` and `USER` in either order produce one `001`; a second client cannot claim an active nickname. |
| 3. Two-client chat | Two registered clients `JOIN #rust`; a `PRIVMSG` from one reaches the other. `QUIT` or disconnect removes the departing client from the state. |

Start with the Rust standard library and bind to `127.0.0.1`. No TLS, persistence, federation, or IRCv3 capability negotiation in the first milestone. Use raw TCP integration tests before trying full IRC clients; those clients may require more registration and channel replies than this milestone provides.