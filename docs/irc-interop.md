# SaintIRCd acceptance and client interoperability

Companion to [the RFC extraction](irc-protocol.md). The target is a **loopback-only, two-client IRC server**. Finish the raw TCP milestone first, then test a real client.

Use RFC 2812 for client wire rules, RFC 2811 for channel behavior, and RFC 1459 for historical comparisons.[1][3][2]
Use Modern IRC and the IRCv3 CAP specification for the compatibility pass.[4][5]

## A. Raw TCP milestone

The loopback smoke test against two Harbor connection instances covered `001`, `JOIN`, `353`/`366`, channel and private messages, and peer `QUIT`. The separate Tk desktop smoke test exercised browser `LIST` (`321`/`322`/`323`), joining a selected channel, member display, rendered chat, and `PART` cleanup. Topics are shown in the browser and on joining, and live updates reach both windows. Harbor uses a bare `LIST` and filters locally; explicit comma-separated channel names are also supported on the server. The tables below describe the broader acceptance checklist, not just shipped commands.

| Area | What must be exercised |
| --- | --- |
| Parser and serializer | Existing fragmented and batched reads; 512 accepted / 513 rejected; empty CRLF ignored; NUL rejected; non-UTF-8 parameter bytes preserved; repeated separators tolerated; empty trailing parameter preserved; all legal parameter slots; malformed command, forged prefix, and client-originated numeric cannot affect state. Check the complete **outbound** frame length after adding server/client prefixes. See RFC 2812 §§2.2–2.4.[1] |
| Registration | Both orders of `NICK` and `USER`; one `001` only; missing/invalid nick (`431`/`432`), duplicate (`433`), short `USER` (`461`), repeated registered `USER` (`462`), chat before registration (`451`). Test a simultaneous duplicate before either client completes registration, then retry after the owner disconnects. Use connection IDs for membership and keep case-folded names as lookup keys. See RFC 2812 §§3.1, 5.2.[1] |
| Join and names | Canonicalize a channel lookup but retain its display spelling. `JOIN` is visible to the joining client and peers; send the joiner names (`353` plus `366`), including itself. Send topic `332` if present; no fake topic in an empty room. Test repeated JOIN as a project-defined no-op; batch long NAMES output into multiple `353` lines before one `366`. See RFC 2812 §§3.2.1, 5.1 and RFC 2811 §§2.1, 3.1.[1][3] |
| Delivery | Start with channel `PRIVMSG`, then add a direct nickname target and `NOTICE` for the real-client pass. Choose `403` for a nonexistent channel in this project, `404` for an existing channel the sender cannot write to, `401` for an unknown nickname, `411` for no target, and `412` for no text. `NOTICE` must not trigger automatic replies, including errors.[1][4] Do not echo channel sends to their origin in this slice or relay them to nonmembers. Reject a relay that cannot fit in one frame; do not silently emit an oversized frame. |
| Departure and renaming | `PART` removes only the specified membership and notifies the leaver and other members. Use `403` if the channel is absent and `442` if it exists but the sender is not in it. `QUIT` gets `ERROR` then closes; EOF runs the same state cleanup without attempting a reply. Emit one QUIT per shared peer even when there are multiple shared channels. Delete the room on last departure. When adding post-registration `NICK`, notify the user and shared peers using the **old** prefix and preserve memberships. See RFC 2812 §§3.1.2, 3.1.7, 3.2.2 and RFC 2811 §3.1.[1][3][4] |

**Concurrency gates (project policy):** One owner for state mutations; socket writers use bounded queues. Set finite connection/registration/idle limits and keep storage for partial lines bounded. Test that an unwritable or stalled client cannot block another client's PING or chat; test quit, read failure, write failure, and queue overflow through the same cleanup path. Use deadlines in socket tests rather than sleeping to assume a client is registered.

## B. Real-client compatibility pass

Implemented and wire-tested: CAP negotiation pauses registration, rejects unsupported requests, and releases a single welcome sequence on `CAP END`. Legacy registration does not wait for CAP. The greeting sends `001`–`005`, `251`/`254`/`255`, then `422`. `NOTICE`, presence, and bounded channel/recipient lists work on loopback. `WHO` supports exact channels or nicks and an all-users query, not arbitrary masks; `WHOIS` handles one local nick.

**Channel moderation profile:** The creator gets `@`. Operators can give or revoke `+o` and `+v`, change `+i`/`+m`/`+t`, and `KICK` a member. `+n` remains fixed; MODE changes one flag at a time. Invitations for `+i` rooms are issued by an operator, consumed only on successful JOIN, and attached to a connection. Nick changes preserve roles; PART, KICK, and disconnect remove them. Roles in a nonempty room are not reassigned automatically. Harbor's desktop smoke test verified the roster marker, KICK updating both windows, and rejoining an open room.

**Channel access controls:** `+b` holds up to 32 `nick!user@host` masks per room, with `*` and `?` wildcards and RFC1459 case folding. `MODE #room +b` lists masks with `367`/`368` for members only. An operator invitation can override a ban or `+i` for one successful JOIN, but not a key or a member limit. Banned members still cannot send unless voiced or opped.[3] `+l` sets a limit of 1–32, visible in `324` only to members; `-l` takes no argument. `+k` sets a case-sensitive key, masked in `324` but visible to existing members in the key-setting MODE broadcast. Clear it with `-k` before setting a replacement (`+k` returns `467` if one is already set).[1] Keys are not a substitute for transport security. `JOIN #one,#two key1,key2` uses positional keys; empty entries skip a key. JOIN sends `471`, `473`, `474`, or `475` for a full, invite-only, banned, or keyed rejection respectively. An unrecognized channel mode letter returns `472` naming the channel; adding a `+b` past the 32-mask ceiling returns `478` with the `b` mode letter.

**Greeting:** registration ends with the message of the day as `375` (header), one `372` per line, and `376` (end). The default is the halo daemon art plus a short command card, each line prefixed `- `; `--motd FILE` serves a file instead and `--no-motd` answers `422`. Frames stay well inside the 512-byte line budget.

**TLS:** a `rustls` listener on port 6697 (`--tls-cert`, `--tls-key`, `--tls-port`) negotiates TLS 1.3 and carries the same session protocol as the plaintext port. Harbor's connection code is verified against it with certificate verification switched on, and a plaintext client on the encrypted port is refused. Self-signed certificates are for loopback only; a public listener needs a real certificate, and `--generate-self-signed` exists to make that test possible without external tooling.

**Admission control:** the listener accepts 32 sessions overall and 4 per source address by default (`--max-clients`, `--max-per-address`); a refused connection is closed before a session starts. These caps bound connection exhaustion and are separate from the per-session command-rate limit below.

**Rate limiting and modes:** a session may burst 60 inbound commands and then sustains 20 per second before it is sent `ERROR :Excess flood` and disconnected. Channel-mode replies follow RFC 2812 §3.2.3: `MODE <channel> -k` and `-l` carry no parameter, a repeated `+k` is `467`, an out-of-range `+l` is `696`, and `-n` is refused with `472` naming the channel. Every accepted MODE request is echoed to members, including a no-op such as `+i` on an already-invite-only room.

**Deliberate departures:** `INVITE` requires the inviter to be a member of the channel (`442`) even when the channel is not invite-only, which is stricter than RFC 2812 §3.2.7; the project keeps the restriction so invitations always come from inside the room. `MODE <other-nick>` is answered with `502` using different trailing text than RFC 2812 suggests. Bare-LF lines end the connection rather than being accepted, and a client-supplied prefix drops the whole line. Statistics are limited to `STATS u`, and `WHOWAS` is a bounded in-memory ring rather than a persistent log.

**Input hygiene and lifecycle:** a client-supplied prefix is refused outright (the whole line is dropped) and a client-sent numeric is not a command, so neither can forge an origin or change state; a wire test covers both plus byte-exact relay of non-UTF-8 payload bytes. `NOTICE` reaches channel members. The accept loop retries transient failures with bounded backoff, a failed session thread stops only that client, a poisoned shared-state lock is recovered and counted, and a session whose outbound queue overflows is closed and counted.[1]

Tested clients: Harbor desktop and two sessions of Python `irc` 20.5.0. The independent library exercised registration, joining, `MODE`/`WHO`/`WHOIS`, chat, notices, `PART`, and `QUIT`. It is not a second desktop client. Socket tests exercise the 60-second registration policy and the 120-second idle/30-second PONG policy with shorter test timers. The server keeps partial lines across an idle probe and drops stale sessions when a matching PONG does not arrive.

- **Greeting:** Emit `001`, `002`, `003`, `004`, then at least one `005 RPL_ISUPPORT`; finish with `422 ERR_NOMOTD` if no message of the day is configured, or `375`, one or more `372`, then `376`. Modern IRC also recommends a LUSERS response, which SaintIRCd now sends.[4] RFC 2812 calls `005` `RPL_BOUNCE`; use the modern `005 ISUPPORT` meaning, not both.[1][4]
- **Feature advertisement:** Advertise values that match the implementation, e.g. `CASEMAPPING=rfc1459 CHANTYPES=# NICKLEN=9`. Align prefix and mode declarations with actual behavior; don't advertise operator/voice machinery or optional commands we don't ship. The case mapping here folds `^` and `~` too; it is not `rfc1459-strict`.[4]
- **CAP handshake:** `CAP LS` offers `multi-prefix` and `cap-notify`. `CAP LIST` reports enabled capabilities; `CAP REQ` changes the requested set as a unit or sends `NAK`. With CAP 302, `cap-notify` is enabled implicitly; there are no runtime capability additions or removals to signal.[5] Opt-in `multi-prefix` shows all applicable roles in descending rank in `NAMES`, channel `WHO`, and `WHOIS` channel lists.[6] No SASL or tags.
- **Keepalive:** Modern client PING carries a nonempty token; a server PONG carries its server name and that same token. For server-originated PING, accept the client-side `PONG <token>` form and close stale sessions when the matching token does not arrive by the deadline.[4] Keep the current bare echo test for the first milestone; update the wire expectation consciously when the server starts sending the server parameter.
- **Client smoke test:** Use two local connections on the plaintext port (TLS disabled), join the same room, exchange a message in each direction, and verify that each client displays the other in the member list, removes it on PART/QUIT, and can reconnect. Capture the wire log to decide whether the chosen client needs `MODE` queries (`324`/optional `329`), explicit `NAMES`, `WHO`, or other commands beyond the initial scope.[4] Do not mark compatibility verified from raw TCP tests alone.

## Proposed wire fixtures

These are expectations for future tests, not a capture from the current executable. Lines below omit their final CRLF for readability. `A>`/`B>` are writes by clients A/B; `A<`/`B<` are selected lines they receive. Match protocol fields rather than human-facing numeric text unless testing the serializer itself. Fixture nicknames, usernames, host, server name, and messages are project test values.

```text
A> NICK Rust[
B> NICK rust{
B< :saintircd.local 433 * rust{ :Nickname is already in use
A> USER alice 0 * :Alice Example
A< :saintircd.local 001 Rust[ :Welcome to the Internet Relay Network Rust[!alice@localhost
B> USER bob 0 * :Bob Example
B> NICK Bob
B< :saintircd.local 001 Bob :Welcome to the Internet Relay Network Bob!bob@localhost
A> JOIN #Rust
A< :Rust[!alice@localhost JOIN #Rust
A< :saintircd.local 353 Rust[ = #Rust :Rust[
A< :saintircd.local 366 Rust[ #Rust :End of NAMES list
B> JOIN #rust
B< :Bob!bob@localhost JOIN #Rust
A< :Bob!bob@localhost JOIN #Rust
B< :saintircd.local 353 Bob = #Rust :Rust[ Bob
B< :saintircd.local 366 Bob #Rust :End of NAMES list
A> PRIVMSG #rust :hello world
B< :Rust[!alice@localhost PRIVMSG #Rust :hello world
A> QUIT :done
A< ERROR :Closing Link
B< :Rust[!alice@localhost QUIT :Quit: done
```

For `353`, assert membership as a set, not a particular order. This historical fixture predates channel role support. For the current CAP pass, assert that `CAP LS 302` lists `multi-prefix` and `cap-notify`, with no `001` before `CAP END`, then check the greeting and MOTD completion order.[4][5]

## Current support and gaps

| Area | Available on loopback | Incomplete or not implemented |
| --- | --- | --- |
| Connection and registration | `CAP`, `NICK`, `USER`, `QUIT`, `PING`, `PONG`, server `ERROR`, welcome and keepalive, TLS listener | `PASS`, SASL, account identity; no forwarded PING/PONG |
| Chat and channels | `PRIVMSG`, `NOTICE`, `JOIN`, `PART`, `TOPIC`, `NAMES`, `LIST`, `INVITE`, `KICK`, channel `MODE` | Only `#` channels; no multi-flag MODE, user-mode changes, secret/private channels, ban exceptions, or invite exceptions |
| Presence and server queries | `AWAY`, `ISON`, `USERHOST`, `WHO`, `WHOIS`, `WHOWAS`, `MOTD`, `LUSERS`, `VERSION`, `TIME`, `INFO`, `ADMIN`, `LINKS`, `STATS u` | WHO masks and multi-target WHOIS not implemented; no MOTD file, only local routing, no STATS selectors other than uptime. `WHOWAS` keeps 128 departures/renames in RAM and returns at most eight records per nick for up to eight nicks. |
| Services, operator, and federation | Single server only | `OPER`, `KILL`, `CONNECT`, `SQUIT`, `TRACE`, `SERVICE`, `SERVLIST`, `SQUERY`, server links; no operator accounts |
| IRCv3 and extras | CAP negotiation, static `cap-notify`, opt-in `multi-prefix` | Tags, most optional capabilities, and persistent state; file transfers deferred |

`WHOWAS` is readable by any registered client. It returns the former nickname, user-provided username and real name, synthesized `localhost` host, and last-seen time. An omitted or nonpositive count requests the maximum retained results, subject to the per-query cap.[1] Nickname history is cleared when the daemon stops.

Public deployment is a separate engineering milestone, not a configuration toggle for these fixtures. The public GitHub Pages site does not host an IRC daemon.

## Sources

[1] https://www.rfc-editor.org/rfc/rfc2812.txt
[2] https://www.rfc-editor.org/rfc/rfc1459.txt
[3] https://www.rfc-editor.org/rfc/rfc2811.txt
[4] https://modern.ircdocs.horse
[5] https://ircv3.net/specs/extensions/capability-negotiation.html
[6] https://ircv3.net/specs/extensions/multi-prefix.html