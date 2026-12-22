# SaintIRCd wire guide

**Start with [Follow the message](https://thediamondsaint.github.io/SaintIRCd/wire-guide.html), the illustrated edition.** The halo daemon walks you through two clients connecting, getting nicknames, and exchanging their first message.

An in-depth companion to [the RFC extraction](irc-protocol.md) and the
[acceptance and interoperability checklist](irc-interop.md). Those two files are a
requirement checklist; this guide explains **how the bytes actually move** through the
daemon, where its parser diverges from the RFCs, and how the compatibility work
builds on it. Sections 1–9 are a **historical source-and-test snapshot at
`5a85c09`**, not a running capture or a description of current `main`.

It is deliberately narrow: loopback-only, single server, two-client chat. Nothing here
should be read as a claim of RFC or IRCv3 compliance.

## Update: registration at `1cb7943`

The registration milestone described as planned in the snapshot below has since
landed. `CAP LS` or `CAP REQ` before registration pauses the welcome until `CAP END`;
`NICK` and `USER` can arrive while it is paused. A legacy client can still register
by sending `NICK` and `USER` without CAP. The daemon sends one `001`–`005` sequence
and finishes with `422` (no MOTD). The new `005` advertises `CASEMAPPING=rfc1459`,
`CHANTYPES=#`, `NICKLEN=9`, `CHANNELLEN=50`, and `TOPICLEN=350`. `CAP LS` and `CAP LIST`
return empty lists; unsupported requests receive `NAK`. The only capability state has
to do with implicit `cap-notify` for CAP version 302 or newer; there is no dynamic
capability set, SASL, or message tagging. See `src/lib.rs` and the CAP and greeting
assertions in `tests/harbor.rs`. This paragraph describes that revision, not the latest feature set.

## Update: client queries and keepalive

See the [current interoperability profile](irc-interop.md) for `NOTICE`, `WHO`, `WHOIS`, `NAMES`, `MODE`, presence, and bounded lists. The server now sends `PING` after idle time and requires a matching PONG, as tested in `tests/harbor.rs`. The greeting also sends LUSERS counts before `422`. Harbor's desktop and an independent Python IRC client library both passed loopback smoke tests.

## Update: channel moderation

The first member of a new room gets operator status. IRCv3 clients that request `multi-prefix` see both roles (`@+Nick`) in `NAMES`, channel `WHO`, and the channel list in `WHOIS`; legacy clients see only `@Nick`. Operators can set bans (`+b`), a room key (`+k`), and a member limit (`+l`) alongside `+o`, `+v`, `+i`, `+m`, and `+t`. For example, `JOIN #Rust` can return `475` if the room has a key; retry with `JOIN #Rust <key>`. A successful join sends the usual JOIN and roster. See the [current interoperability profile](irc-interop.md#current-support-and-gaps); the historical examples below predate role prefixes.

## Update: the greeting shows the mascot

Registration now ends with a real message of the day instead of `422`: `375`
opens it, `372` carries each line, and `376` closes it. The default body is the
halo daemon in ASCII plus a short command card, so a client that connects sees
the mascot before typing anything. `--motd FILE` replaces it and `--no-motd`
restores the bare `422`. The daemon prints the same art on its own start screen,
along with the listening addresses and the limits in force.

## Update: TLS

A second listener speaks TLS on port 6697 when `--tls-cert` and `--tls-key` are
given. It negotiates TLS 1.3, and the session protocol above is identical once the
transport is established: framing, registration, welcome numerics, channels and
keepalive are unchanged, and the per-session limits apply the same way. No IRC
message is sent in the clear on that port, and a plaintext client is refused
because its first bytes are not a ClientHello. `--generate-self-signed` writes a
certificate for local testing; it is not trusted by clients, so a public listener
needs a real one. `rustls` with the `ring` provider supplies this, so no OpenSSL
build dependency is introduced.

## Update: admission limits

The listener accepts 32 sessions overall and 4 per source address by default,
configurable with `--max-clients` and `--max-per-address`. A connection over
either limit is closed before any session starts, so one host cannot occupy every
slot by opening connections in a loop, and the refusal is logged with its reason.

## Update: rate limits and mode replies

Each session gets a token bucket of 60 commands with a 20-per-second refill; past
that the server sends `ERROR :Excess flood` and closes the connection. Channel
mode replies now match RFC 2812: `-k` and `-l` removals carry no parameter,
`+l` outside 1-32 is `696`, a repeated `+k` is `467`, and `-n` is refused with
`472` naming the channel. Every accepted MODE request is echoed to members, so a
no-op such as `+i` on an already-invite-only room still produces the
acknowledgement clients wait for. The binary accepts `--bind`, `--port`,
`--max-clients` and `--allow-public`, and refuses a non-loopback bind without the
last of those.

## Update: lifecycle hardening

The accept loop now classifies transient failures (`Interrupted`, `WouldBlock`,
per-connection aborts, and descriptor or buffer exhaustion) and retries with
bounded backoff rather than returning from `main`; a failed session thread ends
only that client. The shared-state lock is taken through a helper that recovers a
poisoned mutex, counts the recovery, and logs a warning, so a panic inside one
session cannot become a process abort through a second panic during unwinding; the
writer thread's `join` result is reported as a session error instead of a panic.
An outbound queue overflow closes that client and increments a counter. Parser
policy is unchanged: a client-supplied prefix drops the whole line and a
client-sent numeric is not a command.

## 0. How to read this guide

Every behavioral statement is tagged with where it comes from, so a reader can tell a
verified fact from a design intention.

| Tag | Meaning |
| --- | --- |
| **[code]** | Verified against the snapshot source under `src/` (file and symbol named inline). |
| **[test]** | Asserted by a real test in `tests/` (test function named inline). |
| **[plan]** | A documented milestone not implemented at `5a85c09`; see the update above for changes. |
| **[illustrative]** | A hand-written wire example used to show shape only; not an executable capture. |

Where a rule comes from an external specification it carries a bracketed source id
(`[1]`–`[6]`); the mapping is in [Sources](#sources) at the end. The bundled RFC texts
under `docs/rfc/` are unmodified references and match the canonical RFC Editor copies
linked in [Sources](#sources).

The logical server name used in server prefixes is the constant
`SERVER = "saintircd.local"` and the synthesized host is the literal `localhost`
(`src/lib.rs`) [code]. Both are project test values, not the machine hostname.

---

## 1. Byte framing, grammar, and serialization

### 1.1 Framing: a byte stream, bounded at 512 octets

TCP delivers a byte stream, so a read may contain half a line or several lines. The
reader is `BufReader::with_capacity(512)` in `serve()` (`src/lib.rs`) [code]:

- Each iteration calls `.take(512).read_until(b'\n', &mut line)`, so a single logical line
  can grow to at most 512 bytes before the read returns [code].
- The line is accepted only if it ends in exactly `\r\n`; `strip_suffix(b"\r\n")` is used
  and its absence is a fatal `InvalidData` error [code]. A line terminated by a bare `\n`
  therefore fails and the connection is closed, not treated as a message.
- A message body containing a stray `\r` or a NUL byte is rejected as invalid framing and
  the connection is dropped [code].

This follows RFC 2812, which caps a message at 512 characters **counting the trailing
CRLF** and forbids NUL [1]. The relevant tests:

- `tests/ping.rs::responds_only_after_the_complete_crlf_line` writes `pInG :hello world\r`
  (no `\n`) and asserts no reply until the `\n` arrives, then `PONG :hello world\r\n`
  [test].
- `tests/ping.rs::handles_two_commands_in_one_write` sends two commands in one write and
  asserts two replies, in order [test].
- `tests/ping.rs::accepts_a_line_of_exactly_512_bytes` — a 512-byte line is answered
  [test].
- `tests/ping.rs::rejects_an_oversized_line_without_waiting_for_a_terminator` — 513 bytes
  with no terminator ends the session with `InvalidData` [test].

The 512-octet limit is a **total-frame** limit: it applies to what the client sends and,
separately, to what the server sends. Because the server prepends a sender prefix to
relayed messages, a client message that is legal on input can be illegal after the prefix
is added; the serializer checks the **outbound** size separately (§1.3).

### 1.2 Parsing: what the daemon actually accepts

`parse_client()` (`src/protocol.rs`) is small and stricter than the RFC grammar in three
specific ways [code]:

1. **No client prefix.** The line is split on the first space; the command must consist
   only of ASCII letters, or the whole line is discarded. A client-supplied leading
   `:prefix` therefore makes the first field start with `:` and the line is dropped [code].
   RFC 2812 allows an optional `:prefix` on any message and lets clients send one; this
   profile rejects it and always derives identity from the connection instead [1].
2. **No numeric commands.** Because the command must be all letters [code], a
   client-originated three-digit numeric (which RFC 2812 §2.4 defines only for server
   replies) cannot be parsed and is ignored [1].
3. **Parameter shape.** Parameters are split on runs of spaces (`skip_spaces` collapses
   repeated separators), a leading `:` on a parameter starts the trailing field and ends
   parsing, and after 14 middle parameters the remainder is taken as one trailing field
   [code]. This matches the ABNF alternatives `params = *14( SPACE middle ) [ SPACE ":"
   trailing ]` and `=/ 14( SPACE middle ) [ SPACE [ ":" ] trailing ]` [1].

Consequences worth stating plainly:

- **Empty lines are ignored, not errors.** A bare `\r\n` strips to an empty message, which
  `parse_client` returns as `None`, and the loop `continue`s [code].
- **Repeated spaces are tolerated.** RFC 2812 specifies exactly one ASCII space, while
  RFC 1459 permitted repeated spaces; this profile tolerates them on input as a
  compatibility choice [1][2]. It always emits a single space.
- **The trailing field preserves spaces.** In `PRIVMSG #rust :hello world`, the parser
  yields params `[#rust, "hello world"]` and the inner space is kept; spaces are only
  collapsed *between* parameters, never inside one [code].
- **A trailing field may be empty.** `TOPIC #rust :` parses to params `[#rust, ""]`, which
  is how a topic is cleared [code][test].
- **A colon inside a middle field is literal.** Because only an initial `:` triggers the
  trailing rule, `a:b` as a middle parameter stays intact [code].
- The parser never touches sockets, nicknames, or state; it returns `command` and
  `params` slices only [code]. This keeps protocol logic testable without I/O.

### 1.3 Serialization: one canonical shape

Two serializers produce outbound frames:

- **Numerics** go through `Registration::numeric()` (`src/lib.rs`), which writes
  `:{SERVER} {code:03} {target} {args}\r\n` where `target` is the current nickname or `*`
  before one is set [code]. The 3-digit code is zero-padded; the trailing args string
  already carries any leading `:` [code].
- **Relayed and broadcast frames** are built by small helpers in `src/hub.rs`
  (`trailing`, `relay`, and inline `format!` calls) that append `\r\n` and, for
  space-containing final parameters, a leading `:` [code].

Server numerics carry a sender prefix, a three-digit code, and a reply target exactly as
RFC 2812 §2.4 describes [1]. The sender prefix for user-originated events is
`nick!user@localhost` (`Registration::prefix`) [code]; there is no real hostname lookup, so
every registered user's host is the literal `localhost`.

Size discipline on output:

- `Output::offer()` carries a `debug_assert!(frame.len() <= 512)` [code]. In a debug build
  an oversize frame would panic; in release, the guards below keep it from being produced.
- `relay()` (`src/hub.rs`) refuses to build a message whose prefix-plus-body would exceed
  512 bytes and returns code `417` instead [code].
- `PART` with a reason checks `frame.len() + reason.len() + 4` against 512 and returns
  `417` on overflow [code].
- Topics are capped at `MAX_TOPIC_BYTES = 350` so a `332`/`TOPIC` line stays inside 512
  even after the longest channel name and sender prefix are added [code].

The 350-byte topic cap and the choice of `417` are **project policy**, not RFC values:
RFC 2812 does not define a topic-length echo this way, and `417` is not among the RFC 2812
numerics at all (see §5) [1][4].

---

## 2. Connection and registration state

### 2.1 One thread and one state object per connection

The accept loop in `src/main.rs` spawns a thread per connection and enforces
`MAX_CLIENTS = 32`; over the cap, the socket is shut down immediately [code]. Each
connection gets a `Registration` value (`src/lib.rs`) holding its server handle, a unique
`id`, its `Output`, and `Option` fields for `nick` and `user` [code]. A connection is
**unregistered** until both `nick` and `user` are set; `Registration::prefix()` returns
`None` until then, and `target()` returns `*` [code].

Shared, overlapping state lives in one `Mutex<Shared>` holding a `HashSet<String>` of
reserved nicknames and the `Hub` of peers and rooms [code]. This single lock is the "one
owner for state mutations" that the interop checklist names as project policy, and it is
what makes a second client unable to reserve an already-held nickname [code].

### 2.2 The registration transition

`NICK` and `USER` complete registration **in either order**, and exactly one `001
RPL_WELCOME` is emitted, on the transition to registered [code]. The guard is the check
`before.is_none() && reg.prefix().is_some()` at the bottom of the loop: it fires on the
first message after the second field arrives, and never again [code]. `tests/harbor.rs::
welcome_requires_both_fields_and_is_sent_only_once` runs both orders and asserts a single
welcome, plus `462` on a repeated `USER` [test].

Input handling for the two fields and their errors (`src/lib.rs`) [code]:

| Command | Accepted when | Else |
| --- | --- | --- |
| `NICK <nick>` | `valid_nick` and the case-folded name is free, or equals the current nick | `431` (no arg) / `432` (malformed) / `433` (in use) |
| `USER <user> <mode> <unused> <realname>` | exactly four params, `valid_user(user)`, `<mode>` non-empty and all ASCII digits | `461` (bad/missing) / `462` if already registered |

`PASS` is not required or implemented: the RFC marks it optional and this loopback slice
does not authenticate [1]. There is no SASL and no password field [plan][5].

Nickname syntax (`valid_nick`, `src/lib.rs`) is stricter than the RFC in one place and
matches it in another [code]:

- Length is **≤ 9** ASCII bytes and the first byte must be an ASCII letter or an "IRC
  special" from the ranges `0x5B–0x60` and `0x7B–0x7D`; the rest may add digits and `-`.
  RFC 2812 gives the same first-byte and length rule and defines the special set as
  `%x5B-60 / %x7B-7D` — `[ ] \ ` _ ^ { | }` [1].
- The RFC permits an **8**-character continuation (`*8( ... )`), i.e. 9 total, which this
  matches [1].

`valid_user` requires 1–32 ASCII graphic bytes excluding `!`, `@`, `:` [code]. The RFC
gives `<user>` as a nonempty string and notes a server may impose a length (`USERLEN`)
[1][4]; the 32-byte cap is a project choice.

### 2.3 Teardown is one path

A `QUIT [:reason]` sets the departure reason, sends `ERROR :Closing Link\r\n` to the
quitter, and returns from the loop [code]. Both an explicit `QUIT` and an EOF (a `0`-byte
read, or a socket error) fall out of the loop; the `Drop` impl for `Registration` then
removes the nickname from the set and calls `hub.leave(...)`, which broadcasts one `QUIT`
to every peer that shared any channel, removes the connection from every room, and deletes
rooms that become empty [code]. So `QUIT`, read failure, write failure, and queue overflow
all converge on the same cleanup [code][test]. RFC 2812 specifies the `ERROR`
acknowledgement for explicit `QUIT`, and Modern IRC recommends the `Quit: ` prefix on the
reason relayed to others — which this server adds (`format!("Quit: {}", ...)`) [1][4].

---

## 3. Nickname and channel casemapping

### 3.1 The fold function

`fold()` (`src/lib.rs`) is the single casemapping primitive, used for both nicknames and
channels [code]:

```
'[' -> '{'   ']' -> '}'   '\' -> '|'   '~' -> '^'   other -> ascii_lowercase
```

This is RFC 2812's requirement that `{ } | ^` be treated as the lower case of `[ ] \ ~`
respectively [1]. Note the exact set: this version **also folds `^` with `~`**, so it is
the classic `rfc1459` mapping, *not* `rfc1459-strict` (which leaves `^`/`~` alone) and not
`ascii` [4]. The interop checklist already flags this: if `CASEMAPPING` is advertised it
must be `rfc1459`, not `rfc1459-strict`, because folding `~`/`^` is a documented
difference from the strict profile [4].

Consequences the tests pin down [test]:

- `tests/harbor.rs::overlapping_clients_cannot_reserve_the_same_folded_nick` shows `Rust[`
  and `rust{` collide: the second client gets `433` while the first holds the name, and the
  name is reclaimable only after the first disconnects.
- `tests/harbor.rs::two_registered_clients_exchange_room_messages_and_see_a_quit` (and the
  desktop flow) confirm `#Rust`, `#rust`, and `#RUST` are one room.

### 3.2 Display spelling is preserved

The fold is used only for **lookup keys**. The `HashSet` stores the folded nickname, and
the `Hub` stores the room under its folded key but keeps the original `name` string for
`JOIN`, `NAMES`, `TOPIC`, and `PRIVMSG` frames [code]. The first client that creates a
room fixes its display spelling; later clients joining via any case spelling are shown
the creator's spelling [test]. The proposed fixtures in `docs/irc-interop.md` use `#Rust`
as that canonical spelling [plan].

### 3.3 Channel-name validation

`valid_channel` (`src/lib.rs`) accepts 2–50 bytes: a leading `#`, then ASCII graphic bytes
excluding `,` and `:` [code]. RFC 2811 allows channel names up to **50** characters and
forbids spaces; RFC 2812's `channel = ( "#" / "+" / ( "!" channelid ) / "&" ) chanstring`
also admits `+`, `!`, and `&` prefixes [3][1]. This profile supports **unmasked `#`
channels only**; `+`, `!`, and `&` are rejected as unsupported forms [code][plan].

---

## 4. Command and numeric matrix

`serve()` (`src/lib.rs`) dispatches by comparing the command bytes case-insensitively
(`eq_ignore_ascii_case`) [code]. Commands that match no branch **produce no reply at all**
— for a registered client they are silently ignored, and for an unregistered client they
do not advance registration [code]. This is why the compatibility pass will need to add
`MODE`, `WHO`, `NAMES`, `CAP`, and friends rather than assume clients accept a sparse
reply set [plan].

| Command | Pre-registration | Post-registration | Codes / numerics emitted |
| --- | --- | --- | --- |
| `PING [token]` | echo `PONG` (any time) | echo `PONG` | `PONG` only, or nothing if no token [code][test] |
| `NICK <nick>` | sets/changes nick; welcome when the pair is complete | rename (`NICK` broadcast to shared peers) | `431` `432` `433` [code][test] |
| `USER ...` | sets user field; welcome when the pair is complete | — | `461` `462` [code][test] |
| `QUIT [:reason]` | closes | closes after broadcasting `QUIT` | `ERROR :Closing Link`, then `QUIT` to peers [code][test] |
| `JOIN #chan` | `451` | joins; sends `JOIN`, `353`, `366`, `332` if topic set | `405` (over channel cap) [code][test] |
| `PART #chan [:reason]` | `451` | leaves; broadcasts `PART` | `403` `442` `417` [code][test] |
| `PRIVMSG <target> :<text>` | `451` | channel or nickname relay | `401` `403` `404` `411` `412` `417` [code][test] |
| `TOPIC #chan [:text]` | `451` | read or set/clear topic | `403` `442` `417`; broadcasts `TOPIC`; `331`/`332` on read [code][test] |
| `LIST` | `451` | snapshots all rooms | `321` `322` `323`; `461` if any parameter given [code][test] |
| anything else | ignored | ignored | none [code] |

Numeric reference (as used here):

| Numeric | RFC 2812 name | Where SaintIRCd uses it |
| --- | --- | --- |
| `001` | `RPL_WELCOME` | registration transition [1][test] |
| `321`/`322`/`323` | `RPL_LISTSTART`/`RPL_LIST`/`RPL_LISTEND` | `LIST` [1][test] |
| `331`/`332` | `RPL_NOTOPIC`/`RPL_TOPIC` | `TOPIC` read, join-on-topic [1][test] |
| `353`/`366` | `RPL_NAMREPLY`/`RPL_ENDOFNAMES` | join name list [1][test] |
| `401` | `ERR_NOSUCHNICK` | unknown nickname target [1] |
| `403` | `ERR_NOSUCHCHANNEL` | absent room; also reused for unsupported channel/command forms [1][code] |
| `404` | `ERR_CANNOTSENDTOCHAN` | non-member sending to a room [1] |
| `405` | `ERR_TOOMANYCHANNELS` | 16-channel per-client cap [1][code] |
| `411` | `ERR_NORECIPIENT` | `PRIVMSG` with no target [1] |
| `412` | `ERR_NOTEXTTOSEND` | `PRIVMSG` with no body [1] |
| `417` | *(not in RFC 2812; `ERR_INPUTTOOLONG` in Modern IRC)* | topic too long, relay too long, `PART` reason too long [4][code] |
| `431`/`432`/`433` | `ERR_NONICKNAMEGIVEN`/`ERR_ERRONEUSNICKNAME`/`ERR_NICKNAMEINUSE` | `NICK` [1][test] |
| `442` | `ERR_NOTONCHANNEL` | `TOPIC`/`PART` from a non-member [1][test] |
| `451` | `ERR_NOTREGISTERED` | chat commands before registration [1] |
| `461` | `ERR_NEEDMOREPARAMS` | missing params; also used for overloaded forms [1] |
| `462` | `ERR_ALREADYREGISTRED` | repeated `USER` after registration [1][test] |

Two intra-project conventions to keep in mind when reading logs:

- `403` is overloaded: besides a genuinely absent room it is also the reply for an
  unsupported channel name or a command form the dispatcher does not accept (e.g. extra
  `JOIN`/`PART`/`TOPIC` parameters). The interop checklist deliberately chooses `403` for
  the absent-channel case, but the reuse for malformed forms is a project shortcut, not an
  RFC distinction [1][code].
- `461` similarly doubles as a "the only form I support is the bare form" reply — for
  example `LIST` with any parameter returns `461`, whereas RFC 2812 defines `LIST` as
  taking optional channel and server filters [1][code]. Filtered `LIST` is therefore a
  documented gap, not a rejection of a malformed command.

---

## 5. Channels: lifecycle, membership, topics

### 5.1 Lifecycle

A room is created implicitly on the first `JOIN` and deleted when its last member leaves
(`hub.part` removes the room when `members` becomes empty; `hub.leave` reaps empty rooms
too) [code]. This is exactly the standard model RFC 2811 describes — created on first
join, destroyed on last part [3] — and Modern IRC states the same rule [4]. The desktop
smoke test verifies the visible consequence: after the last `PART`, the empty room is gone
from the channel browser [test].

`JOIN` is a project-defined **no-op** if the client is already a member: the code checks
membership first and returns `Ok(())` without re-broadcasting a `JOIN` or a second name
list [code]. The checklist names repeated `JOIN` as a project-defined no-op [plan].

A per-client cap of **16 channels** returns `405` on the 17th join [code]; the RFC leaves
the limit to the server and names `405 ERR_TOOMANYCHANNELS` for it [1][4].

### 5.2 The join sequence and name list

On a successful join, in order [code]:

1. A `JOIN` frame is sent to every member including the joiner:
   `:<nick>!<user>@localhost JOIN <room-display-name>\r\n` [code][test].
2. If the room has a topic, the joiner alone receives `332` (or `331` when empty) [code].
3. The joiner receives one or more `353 RPL_NAMREPLY` lines and one `366
   RPL_ENDOFNAMES` [code][test]. The `353` uses channel-status `=` (public) and lists every
   member nick, including the joiner [code]. Long lists are split across multiple `353`
   lines before the single `366`, budgeting each line against 512 bytes [code].

`353`'s grammar in RFC 2812 is `( "=" / "*" / "@" ) <channel> :<nick>...`, with `=` for
public channels [1]. SaintIRCd emits `=`, `#`-only names, and **no per-nick status
prefixes**, because channel modes are deferred; the interop fixture explicitly notes the
absent `@`/`+` markers [plan].

### 5.3 Topics: limits and access

`TOPIC` (`hub.topic`) has three observable behaviors [code]:

- **Read** (`TOPIC #chan`, no text): a member gets `332 RPL_TOPIC` if set or `331
  RPL_NOTOPIC` if not; a non-member still passes the membership gate only for reads — the
  `442` guard applies to *setting*, while reads use the "not on channel" check too. A
  non-existent channel returns `403` [code].
- **Set/clear** (`TOPIC #chan :text`, including empty text to clear): the setter must be a
  member (`442` otherwise), the channel must exist (`403`), and the text must be ≤ 350
  bytes (`417` otherwise). On success the new topic is broadcast to **every** member as
  `:<prefix> TOPIC <room> :<text>\r\n`, and empty text clears it [code][test].
- **Limit:** `MAX_TOPIC_BYTES = 350` is chosen so that a `332`/`TOPIC` reply fits 512 bytes
  after the longest channel name, sender prefix, and numeric fields [code].

Access is **membership-based by project policy**, not a mode. The checklist notes that
RFC 2811 §4.2.4 describes this as the effect of mode `+n` (no external messages), but
SaintIRCd does not implement modes; the rule is applied unconditionally [3][plan]. There
is no operator concept, so any member may set the topic; RFC 2811's `+t` restriction is
out of scope [3][plan].

### 5.4 Delivery and membership events

- `PRIVMSG #chan :text` from a member is relayed to all **other** members; the sender is
  **not** echoed to itself [code]. Non-members get `404`, absent rooms `403` [code]. The
  checklist states this no-echo, members-only policy explicitly [plan].
- `PRIVMSG <nick> :text` delivers to the single matching peer (fold lookup) or `401`
  [code][test].
- `PART` broadcasts one `PART` (with optional reason) to all members including the leaver,
  then removes the membership and reaps the room if empty [code][test]. Errors: `403`
  absent, `442` not a member, `417` if the reason would overflow the frame [code][test].
- `QUIT`/disconnect broadcasts one `QUIT` per shared peer, deduplicated across shared
  channels via `shared_peers()` [code][test].
- `LIST` emits `321`, one `322` per room (sorted by display name, carrying member count and
  the current topic, empty topic rendering as the empty trailing param), then `323`, as one
  batched write [code][test].

---

## 6. Ordering, queues, and concurrency tradeoffs

### 6.1 Writer queue per connection

Each connection has a dedicated writer thread fed by a bounded `sync_channel` of
`QUEUE_DEPTH = 64` frames (`src/lib.rs`) [code]. Producers (the connection's own reader
thread, or any peer broadcasting to it) call `Output::offer`, which uses **`try_send`**;
if the queue is full the socket is shut down and the client is dropped rather than blocking
the producer [code]. This is the "bounded per-client outbound queue" the README and the
concurrency gates call for [plan].

Ordering guarantees [code]:

- All frames for one connection are written by that connection's single writer thread, so
  **per-connection order equals enqueue order**.
- A broadcast takes the shared lock, iterates recipients, and offers the same frame to each
  recipient's queue in turn. Each recipient sees frames in the order the producer enqueued
  them; there is no cross-connection total order, and none is required.
- Because `offer` is non-blocking, holding the shared `Mutex` while offering cannot
  deadlock against a slow reader.

### 6.2 Tradeoffs and their costs

| Decision | Benefit | Cost |
| --- | --- | --- |
| One global `Mutex<Shared>` for nick + hub state [code] | Simple, single-owner invariants; collisions and membership are trivially consistent | All state mutations serialize; broadcast-under-lock means one slow producer's enqueue loop delays others briefly (bounded by `try_send`) |
| Bounded queue with drop-and-disconnect [code] | A stalled or dead reader can never block peers or the accept loop | A legitimate burst (e.g. a fresh `LIST` on a large snapshot) can overflow and disconnect |
| Whole `LIST`/`NAMES` batch enqueued once [code] | Ordering is atomic; no interleaving with other frames | The batch either fits or the client is dropped |
| Thread per connection, fixed `MAX_CLIENTS = 32` [code] | Simple concurrency, no async runtime, easy to reason about | 32 clients is a hard ceiling; rejected sockets are closed instantly |
| 3-second socket **write** timeout via the shared serve path (`src/lib.rs`) [code] | A wedged peer is reaped for any caller, library or binary | A peer on a slow link within 3 s of backlog loses the connection |

`Output::offer`'s `debug_assert!` means oversize frames are caught in debug builds; in
release, the per-feature guards in §1.3 keep them from being generated [code]. The
`LIST`/`NAMES` batching paths rely on the connection and channel caps to bound the
snapshot, as the source comment states [code].

---

## 7. Annotated wire walkthrough

### 7.1 A verified session (from `tests/harbor.rs`)

The lines below are **asserted by the test** `two_registered_clients_exchange_room_messages_and_see_a_quit`
[test]; each is reproduced exactly as the test expects, with the framing annotation added.
`A>`/`B>` are client writes, `A<`/`B<` are the exact server lines that client receives.
Trailing `\r\n` is shown once and implied on every line.

```
A> NICK Alice\r\n
A> USER Alice 0 * :Harbor\r\n
A< :saintircd.local 001 Alice :Welcome to the Internet Relay Network Alice!Alice@localhost\r\n
   ^ server prefix        ^code ^target                                        ^ full nick!user@host
B> NICK Bob\r\n
B> USER Bob 0 * :Harbor\r\n
B< :saintircd.local 001 Bob :Welcome to the Internet Relay Network Bob!Bob@localhost\r\n

A> JOIN #Rust\r\n
A< :Alice!Alice@localhost JOIN #Rust\r\n          # sender-prefixed event, room's display spelling
A< :saintircd.local 353 Alice = #Rust :Alice\r\n  # one member so far (the joiner itself)
A< :saintircd.local 366 Alice #Rust :End of NAMES list\r\n

A> TOPIC #rust\r\n                                  # case differs, folds to the same room
A< :saintircd.local 331 Alice #Rust :No topic is set\r\n

A> TOPIC #rust :Harbor notices\r\n
A< :Alice!Alice@localhost TOPIC #Rust :Harbor notices\r\n   # topic broadcast to members

A> TOPIC #rust :<351 'x' bytes>\r\n
A< :saintircd.local 417 Alice #rust :Topic exceeds 350 bytes\r\n

B> TOPIC #rust :not allowed\r\n                     # B is not a member yet
B< :saintircd.local 442 Bob #rust :You're not on that channel\r\n

B> JOIN #rust\r\n
A< :Bob!Bob@localhost JOIN #Rust\r\n
B< :Bob!Bob@localhost JOIN #Rust\r\n
B< :saintircd.local 332 Bob #Rust :Harbor notices\r\n        # topic replayed to the joiner
B< :saintircd.local 353 Bob = #Rust :Alice Bob\r\n           # both members, order not asserted
B< :saintircd.local 366 Bob #Rust :End of NAMES list\r\n

A> PRIVMSG #rust :hello from Harbor\r\n
B< :Alice!Alice@localhost PRIVMSG #Rust :hello from Harbor\r\n   # sender not echoed to itself
B> PRIVMSG alice :private reply\r\n
A< :Bob!Bob@localhost PRIVMSG Alice :private reply\r\n

B> LIST\r\n
B< :saintircd.local 321 Bob Channel :Users Name\r\n
B< :saintircd.local 322 Bob #Rust 2 :Harbor notices\r\n
B< :saintircd.local 323 Bob :End of LIST\r\n

A> QUIT :done\r\n
A< ERROR :Closing Link\r\n
B< :Alice!Alice@localhost QUIT :Quit: done\r\n
```

Observations a reader should carry forward:

- The `332`/`353`/`366` triplet and the `321`/`322`/`323` trio are each produced in order by
  one code path, which is why a client can treat them as grouped [code].
- `331` for an unset topic and `417` for an over-long topic both use the room's **display**
  spelling in the target field, matching how `JOIN` reported it [code].
- The `442` line uses lowercase `#rust` because it was generated from the request token,
  not the room's canonical name — a reminder that error targets echo the request form while
  success events echo stored state [code].

### 7.2 A PING/PONG exchange (from `tests/ping.rs`)

```
client > PING :hello world\r\n
server < PONG :hello world\r\n          # one token, echoed with its trailing colon form

client > PING first\r\nPING :second\r\n
server < PONG :first\r\n                 # token had no colon, server adds none back
server < PONG :second\r\n
```

Both fragments are asserted by `handles_two_commands_in_one_write` and
`responds_only_after_the_complete_crlf_line` [test]. Note the current reply is the bare
echo `PONG <token>`; it does **not** carry a server name and is **not** a server-originated
keepalive (§8).

### 7.3 The planned greeting (illustrative — not implemented)

**[illustrative]** The following is a hand-written target for the compatibility pass, not
output of the current executable. It shows the order a Modern IRC client expects on
registration: the RFC greeting numerics, then `005 RPL_ISUPPORT`, then the MOTD group or
`422` [4][5].

```
S< :saintircd.local 001 sailor :Welcome to the Internet Relay Network sailor!u@localhost
S< :saintircd.local 002 sailor :Your host is saintircd.local, running version 0.1.0
S< :saintircd.local 003 sailor :This server was created <date>
S< :saintircd.local 004 sailor saintircd.local 0.1.0 o o
S< :saintircd.local 005 sailor CASEMAPPING=rfc1459 CHANTYPES=# NICKLEN=9 :are supported by this server
S< :saintircd.local 422 sailor :MOTD File is missing
```

Only `001` exists today; `002`–`005`, LUSERS, and the MOTD group are **[plan]** and are
tracked in `docs/irc-protocol.md` and `docs/irc-interop.md`.

---

## 8. Keepalive and the modern greeting: current vs planned

### 8.1 PING/PONG today

The current handler is a **symmetric echo**, and only that [code]:

- `PING <token>` or `PING :<token>` echoes the first parameter as `PONG :<token>` when the
  whole frame fits 512 bytes, otherwise as a bare `PONG <token>` (colon dropped) — the
  branch tests `8 + token.len() > 512` [code].
- `PING` with no parameter produces **no reply** [code].
- The server never initiates a `PING`, and never tracks outstanding keepalive tokens or
  idle time [code].

This is a loopback test subset. RFC 2812 defines `PING <server1> [<server2>]` and
`PONG <server> [<server2>]` and treats prompt replies and idle keepalive as part of their
purpose [1]; the present one-token echo implements neither the server-name parameter nor
server-originated keepalives. Modern IRC sharpens this: a client `PING` carries a nonempty
token; a server `PONG` should carry its server name **and** the same token; and for a
server-originated `PING` the server accepts the client's `PONG <token>` and closes a
session whose matching token does not arrive by the deadline [4].

**[plan]** The compatibility pass will (a) add the server name to outgoing `PONG`, and
(b) add server-originated `PING` with a token map and an idle deadline that reuses the same
teardown path as `QUIT`/EOF [plan][4]. Until then the bare echo is the deliberately
frozen expectation that `tests/ping.rs` locks down [test].

### 8.2 The greeting

Today the only registration numeric is `001` with the project's own human-readable tail
[code][test]. Modern IRC specifies the order `001`, `002`, `003`, `004`, `005`, then a
LUSERS-style response, then the MOTD group or `422 ERR_NOMOTD`, and admonishes clients not
to parse the human-readable tail text [4]. The welcome's first parameter should be the
nickname the network assigns, which a client uses to learn its true nick [4]. The planned
greeting in §7.3 follows this order; `002`–`005` and the MOTD group are **[plan]** [4].

### 8.3 Feature advertisement (`RPL_ISUPPORT`/`005`)

Modern IRC requires at least one `005 RPL_ISUPPORT` after registration, with consecutive
`005` lines kept adjacent, and servers must advertise their casemapping there [4]. The
values that would match the **current** implementation are `CASEMAPPING=rfc1459`,
`CHANTYPES=#`, and `NICKLEN=9` — the interop checklist names exactly these and warns that
advertising operator/voice machinery we do not ship would be a lie [plan][4]. Note that
RFC 2812 labels `005` `RPL_BOUNCE`, so documenting it as `ISUPPORT` is a deliberate modern
reading, not both meanings at once [1][4].

### 8.4 Capability negotiation (`CAP`)

**Not implemented** [plan]. The planned pass does a `CAP` handshake only, with an empty
capability set: a client sending `CAP LS 302` should get an empty list, `NICK`/`USER` should
be collected while registration is paused, and the welcome should be sent only after
`CAP END` [plan]. The IRCv3 specification requires that on `CAP LS`/`CAP REQ` during
registration the server **must not complete registration until `CAP END`**, that `CAP LS`
302 presumes support for 302 features, that 302 implies the `cap-notify` capability with
its `NEW`/`DEL` semantics, and that an unsupported `REQ` is answered with `NAK` [5].
Advertising an empty list while implementing none of the optional capabilities is the
honest posture for this milestone.

### 8.5 Message tags (length accounting, future)

**Not implemented** [plan]. If IRCv3 message tags are ever added, the frame budget changes:
the `@tags` section is prepended and is **not** counted against the 512-byte main limit —
clients must allow 8191 additional bytes and servers 4096, and Modern IRC reserves `417
ERR_INPUTTOOLONG` for a line over the limits [4][6]. This is why the guide treats the
current 512-byte reader as a property of the untagged protocol specifically, not a
permanent ceiling.

---

## 9. Deferred scope (listed, not analyzed)

The following are **out of scope** for this milestone and are listed only so the boundary
is explicit. No cryptographic or federation design is analyzed here.

- **TLS.** Harbor connects with TLS **off**; the daemon binds plaintext loopback only
  (`127.0.0.1:6667`) [code][plan]. There is no certificate handling, and the server must
  stay loopback-only until public listening is explicitly in scope (repository policy).
- **Federation / server-to-server.** This is a single-server daemon; there is no
  `SERVER`/`SQUIT`/`PASS`-between-servers link, no `PING`/`PONG` forwarding to a second
  server, and no nick collision handling across servers. `433` here means "locally in use",
  not RFC 2812's network collision path [1][plan].
- **Authentication and services.** No `PASS` gate, no SASL, no NickServ; the RFC makes
  `PASS` optional here and the localhost slice omits it [1][plan].
- **Channel modes, operators, keys, bans.** No `MODE`, no `+n`/`+t` modes as such (the
  membership/`+n` effect is hard-coded by policy), no `KICK`, `INVITE`, or `TOPIC`-locking
  [3][plan].
- **IRCv3 capabilities and message tags.** No `CAP`, no tags, no SASL, no `cap-notify`
  [5][6][plan].
- **Persistence.** Rooms and nicknames live only in memory and vanish on disconnect [code].

---

## Sources

[1] https://www.rfc-editor.org/rfc/rfc2812.txt — RFC 2812, *Internet Relay Chat: Client Protocol* (Informational; updates RFC 1459). Local copy: `docs/rfc/rfc2812.txt`.
[2] https://www.rfc-editor.org/rfc/rfc1459.txt — RFC 1459, *Internet Relay Chat Protocol* (Experimental). Local copy: `docs/rfc/rfc1459.txt`.
[3] https://www.rfc-editor.org/rfc/rfc2811.txt — RFC 2811, *Internet Relay Chat: Channel Management*. Local copy: `docs/rfc/rfc2811.txt`.
[4] https://modern.ircdocs.horse — *Modern IRC Client Protocol* (greeting order, `RPL_ISUPPORT` tokens and casemapping values, keepalive, `417`, message-size limits).
[5] https://ircv3.net/specs/extensions/capability-negotiation.html — IRCv3 *Capability Negotiation* (`CAP LS`/`REQ`/`END`, `cap-notify`, 302).
[6] https://ircv3.net/specs/extensions/message-tags.html — IRCv3 *Message Tags* (tag section and its separate length allowance).