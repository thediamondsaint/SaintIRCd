# IRC protocol notes for SaintIRCd

Use **RFC 2812** as the client-wire baseline. It is Informational and updates **RFC 1459**, the original Experimental IRC specification. Use **RFC 2811** for channel rules and lifecycle.[1][2][3] Local originals: [2812](rfc/rfc2812.txt), [1459](rfc/rfc1459.txt), [2811](rfc/rfc2811.txt). The targets below are an MVP subset, not a claim of RFC compliance.

## 1. Wire format and parser

| Extracted rule | SaintIRCd implication |
| --- | --- |
| RFC 2812 §§2.2–2.3.1: octet stream, no required character encoding, CRLF delimiter, 512 octets total including CRLF. Ignore empty lines; NUL is not permitted.[1] | Keep framing byte-based. Keep the existing bounded reader; test empty lines and non-UTF-8 parameter bytes without converting the entire wire message to UTF-8. Retain disconnect-on-invalid-framing as local policy. |
| §2.3.1: optional leading `:prefix`, ASCII-letter or three-digit command, up to 15 parameters. A colon can introduce an empty or space-containing final parameter. The ABNF also permits an unprefixed trailing field after 14 middle parameters.[1] | Introduce a parser that returns prefix, command, and parameter slices. Test trailing spaces, an empty trailing parameter, the fifteenth field, and a colon inside a middle field. Parse numeric syntax but do not accept client-originated numerics (§2.4).[1] |
| RFC 2812 §2.3 specifies one ASCII space separator; RFC 1459 §2.3 permits repeated ASCII spaces.[1][2] | Emit one space; tolerate repeated separators on input as a compatibility choice. Do not collapse spaces inside the trailing parameter. |
| RFC 2812 §§2.3–2.4: a prefix denotes origin; server numerics carry a sender prefix, three-digit code and reply target.[1] | Derive origin from the connection. Ignore a command with a spoofed prefix. Serialize `:<server> <numeric> <target> ...`; use the current nickname or `*` before one is set, as a project convention. |

**PING milestone:** RFC 2812 §§3.7.2–3.7.3 specify `PING <server1> [<server2>]`, `PONG <server> [<server2>]`, prompt replies, and idle keepalive behavior.[1] SaintIRCd echoes client tokens and sends its own idle probes. It does not implement forwarding or the RFC's full server-name semantics.

## 2. Registration — core implemented

| Command or event | Extracted rule and chosen scope |
| --- | --- |
| `NICK <nickname>` | Assigns or changes a nickname. RFC 2812 §§1.2.1, 2.2, 2.3.1, 3.1.2: a nickname is unique, up to 9 ASCII characters, starts with a letter or IRC special character, and can subsequently include digits and `-`. The special set is the ASCII ranges `0x5B–0x60` and `0x7B–0x7D`.[1] Preserve display spelling; compare ASCII case and fold `[]\~` with `{}|^` as specified. Example: `Rust[` and `rust{` are the same lookup key. |
| `USER <user> <mode> <unused> <realname>` | RFC 2812 §3.1.3 uses a numeric mode field and permits spaces in the real name; RFC 1459 §4.1.3 named the middle fields hostname/servername instead.[1][2] Adopt the RFC 2812 shape (`USER guest 0 * :Guest User`). Require the four fields; use the connection for host identity and defer applying user modes. |
| Second valid registration field | `NICK` and `USER` together complete registration; RFC 2812 §3.1 recommends NICK first and specifies `001 RPL_WELCOME` with the full `nick!user@host` identifier.[1][2] Accept either order; send `001` once, on the transition to registered. `PASS` is optional in the RFC; do not require or implement it in this localhost slice.[1] |
| Invalid input / state | RFC 2812 §§3.1.2–3.1.3, 5.2: `431 ERR_NONICKNAMEGIVEN`, `432 ERR_ERRONEUSNICKNAME`, `433 ERR_NICKNAMEINUSE`, `461 ERR_NEEDMOREPARAMS`, `462 ERR_ALREADYREGISTRED`; `451 ERR_NOTREGISTERED` is available for pre-registration commands.[1] Use `433` for local duplicate requests, not the network nickname-collision path. Gate chat commands on registration. |

**Verified:** neither field alone emits `001`; both orders emit exactly one `001`; a second socket cannot reserve the same case-folded nickname, even before registration; repeated `USER` after registration yields `462`; disconnect releases the reserved nickname. Further input-error coverage and `002`–`004` remain separate work (the latter are defined in RFC 2812 §5.1).[1]

## 3. Two-client channel chat — basic flow implemented

**Current additions:** the [interoperability profile](irc-interop.md#current-support-and-gaps) lists current `MODE`, `JOIN` with keys, IRCv3 capability negotiation, client queries, and comma-separated lists. The table below preserves the original first-chat slice boundaries; limits such as a single `JOIN` or `PRIVMSG` target describe that slice, not current behavior.

| Command or event | Extracted rule and chosen scope |
| --- | --- |
| `JOIN #rust` | RFC 2812 §§2.3.1, 3.2.1, 5.1 specifies JOIN confirmation, topic and names on success; the joining user must appear in the names list. The RFC also supports channel/key lists and `JOIN 0`.[1] For the first chat test, accept one `#` channel, send JOIN, `332` when a topic is set, then `353`/`366` for the membership list. Defer keys, list handling, and `JOIN 0`. |
| Channel names and lifetime | RFC 2811 §§2.1, 3.1: names are case-insensitive and up to 50 characters; standard channels are created on first join and disappear after the last user leaves. RFC 2812 §2.3.1 specifies the channel token grammar.[1][3] Start with unmasked `#` names only, using the same lookup folding as nicknames. |
| `PRIVMSG #rust :hello world` | RFC 2812 §3.3.1 supports nickname and channel destinations; §5.2 defines `401`, `404`, `411`, and `412` for missing target, blocked channel send, absent recipient argument, and absent text respectively (see numeric names below).[1] Start with a single channel destination, a server-generated sender prefix and relay to the other channel members. Require membership by project policy; RFC 2811 §4.2.4 describes this behavior for mode `+n`.[3] |
| `QUIT [:reason]` or EOF | RFC 2812 §3.1.7 specifies an `ERROR` acknowledgement for explicit `QUIT`; §3.2.1 identifies QUIT as a channel membership event.[1] Use one cleanup path to release the nickname and remove memberships on either QUIT or disconnect. Notify peers that shared a channel. |

For routing errors, keep the numeric distinctions explicit: `401 ERR_NOSUCHNICK`, `404 ERR_CANNOTSENDTOCHAN`, `411 ERR_NORECIPIENT`, `412 ERR_NOTEXTTOSEND`. `403 ERR_NOSUCHCHANNEL` is also defined; the [acceptance profile](irc-interop.md) chooses it for an otherwise valid but nonexistent channel.[1]

**First chat test:** register two clients, join the same case-folded `#rust` channel, and verify that the recipient sees `:<sender>!<user>@<host> PRIVMSG #rust :hello world`. Then disconnect one client and verify the nickname can be reclaimed and the channel membership is gone. When serializing relays, budget the added sender prefix against the same 512-octet limit.[1]

## Sources

[1] https://www.rfc-editor.org/rfc/rfc2812.txt
[2] https://www.rfc-editor.org/rfc/rfc1459.txt
[3] https://www.rfc-editor.org/rfc/rfc2811.txt

## Beyond the RFC

Behaviour that RFC 2812 does not specify, and that a client will nonetheless see:

| Area | SaintIRCd |
| --- | --- |
| Message of the day | The mascot, wordmark and a command card are served as `375` / `372` (one per line) / `376`. `--motd FILE` replaces it, `--no-motd` answers `422`. |
| Flood control | A 60-command burst with a 20-per-second refill. Exceeding it closes the session with `ERROR :Excess flood` rather than a numeric, since there is no numeric for it. |
| Admission | 32 sessions and 4 per source address by default, `--max-clients` and `--max-per-address` to change. A refused connection gets `ERROR :Too many connections` before registration. |
| Backpressure | Each session has a bounded outbound budget (512 batches or 1 MiB). A session that will not drain is dropped rather than allowed to grow the process. |
| Unknown input | An unrecognized channel mode letter answers `472`, and `+b` past the 32-mask ceiling answers `478`, both naming the channel. |
| Sender identity | Always derived from the connection. A client-supplied prefix is refused, so a client cannot forge another's messages. |
