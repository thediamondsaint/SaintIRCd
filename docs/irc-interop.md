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

**Channel moderation profile:** `MODE` queries show current channel flags. The room creator gets `@`; operators can give or revoke `+o` and `+v`, change `+i`/`+m`/`+t` one at a time, and `KICK` a member. `+n` remains fixed. Invitations for `+i` rooms are issued by an operator, consumed on join, and attached to a connection rather than a nickname. Nick changes preserve roles; PART, KICK, and disconnect remove them. Roles in a nonempty room are not reassigned automatically. Harbor's desktop smoke test verified the roster marker, KICK updating both windows, and rejoining an open room. Wire tests also cover authorization, voice, invitation reuse, and topic locks. Ban lists and channel keys are not implemented.

Tested clients: Harbor desktop and two sessions of Python `irc` 20.5.0. The independent library exercised registration, joining, `MODE`/`WHO`/`WHOIS`, chat, notices, `PART`, and `QUIT`. It is not a second desktop client. Socket tests exercise the 60-second registration policy and the 120-second idle/30-second PONG policy with shorter test timers. The server keeps partial lines across an idle probe and drops stale sessions when a matching PONG does not arrive.

- **Greeting:** Emit `001`, `002`, `003`, `004`, then at least one `005 RPL_ISUPPORT`; finish with `422 ERR_NOMOTD` if no message of the day is configured, or `375`, one or more `372`, then `376`. Modern IRC also recommends a LUSERS response, which SaintIRCd now sends.[4] RFC 2812 calls `005` `RPL_BOUNCE`; use the modern `005 ISUPPORT` meaning, not both.[1][4]
- **Feature advertisement:** Advertise values that match the implementation, e.g. `CASEMAPPING=rfc1459 CHANTYPES=# NICKLEN=9`. Align prefix and mode declarations with actual behavior; don't advertise operator/voice machinery or optional commands we don't ship. The case mapping here folds `^` and `~` too; it is not `rfc1459-strict`.[4]
- **CAP handshake only, no optional feature set yet:** When implementing CAP, test legacy registration (no CAP) separately from a client sending `CAP LS 302`. Respond with an empty capability list if none are offered, collect `NICK`/`USER` while registration is paused, and send the welcome only after `CAP END`. `LIST` lists enabled capabilities, `REQ` for an unsupported set returns `NAK`, and 302 has built-in `cap-notify` semantics that must be accounted for before claiming support.[5] No SASL, tags, or additional capabilities in this milestone.
- **Keepalive:** Modern client PING carries a nonempty token; a server PONG carries its server name and that same token. For server-originated PING, accept the client-side `PONG <token>` form and close stale sessions when the matching token does not arrive by the deadline.[4] Keep the current bare echo test for the first milestone; update the wire expectation consciously when the server starts sending the server parameter.
- **Client smoke test:** Use two local connections with TLS disabled, join the same room, exchange a message in each direction, and verify that each client displays the other in the member list, removes it on PART/QUIT, and can reconnect. Capture the wire log to decide whether the chosen client needs `MODE` queries (`324`/optional `329`), explicit `NAMES`, `WHO`, or other commands beyond the initial scope.[4] Do not mark compatibility verified from raw TCP tests alone.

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

For `353`, assert membership as a set, not a particular order. The fixture intentionally shows no channel status prefixes because mode support is deferred. For the CAP pass, send `CAP LS 302`, then `NICK` and `USER`, assert an empty `CAP * LS :` reply (with the server prefix) and no `001` before `CAP END`, then check the greeting and MOTD completion order.[4][5]

**Not required for this target:** public binding, TLS, password authentication, federation, services, operator privileges, channel mode changes and keys, persistence, IRCv3 message tags, or comprehensive client compatibility. Public deployment is a separate engineering milestone, not a configuration toggle for these fixtures.

## Sources

[1] https://www.rfc-editor.org/rfc/rfc2812.txt
[2] https://www.rfc-editor.org/rfc/rfc1459.txt
[3] https://www.rfc-editor.org/rfc/rfc2811.txt
[4] https://modern.ircdocs.horse
[5] https://ircv3.net/specs/extensions/capability-negotiation.html
