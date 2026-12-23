"""Smoke-test SaintIRCd with the independent PyPI `irc` client (irc==20.5.0).

Usage: python -B tests/independent_irc.py path/to/saintircd[.exe]
Requires a free loopback port 6667; installs nothing and uses no saved profile.
"""
from collections import deque
from pathlib import Path
import socket
import subprocess
import sys
import time

from irc.client import Reactor


def main():
    exe = Path(sys.argv[1]).resolve(strict=True)
    reactor = Reactor()
    events = deque()
    reactor.add_global_handler("all_events", lambda conn, event: events.append((conn, event)))

    def receive(connection, event_type, predicate=lambda _: True):
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            reactor.process_once(.03)
            for item in tuple(events):
                owner, event = item
                if owner is connection and event.type == event_type and predicate(event):
                    events.remove(item)
                    print(connection.get_nickname(), event.type, event.target, event.arguments)
                    return event
        raise AssertionError((event_type, [(e.type, e.target, e.arguments) for _, e in events]))

    def collect_motd(connection):
        """Drain the message of the day, so the banner is asserted, not assumed."""
        lines = []
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            reactor.process_once(.03)
            for item in tuple(events):
                owner, event = item
                if owner is not connection:
                    continue
                if event.type == "motd":
                    events.remove(item)
                    lines.append(event.arguments[0])
                elif event.type in ("endofmotd", "nomotd"):
                    events.remove(item)
                    print(connection.get_nickname(), event.type, len(lines), "motd lines")
                    return lines
        raise AssertionError("the server never finished its message of the day")

    with subprocess.Popen([str(exe)], stderr=subprocess.PIPE) as server:
        try:
            deadline = time.monotonic() + 5
            while True:
                if server.poll() is not None:
                    raise RuntimeError(server.stderr.read().decode(errors="replace"))
                try:
                    with socket.create_connection(("127.0.0.1", 6667), timeout=.2):
                        break
                except OSError:
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(.02)
            a, b = (reactor.server().connect("127.0.0.1", 6667, nick, ircname="Independent test")
                    for nick in ("InspectA", "InspectB"))
            for client in (a, b):
                receive(client, "welcome")
                receive(client, "featurelist", lambda e: "CHANTYPES=# " in e.arguments or "CHANTYPES=#" in e.arguments)
                motd = collect_motd(client)
                assert any(".-~~~~~~~~~-." in line for line in motd), (
                    "the mascot did not survive the wire: " + repr(motd[:4])
                )
                assert any("\u2588" in line for line in motd), "the wordmark did not survive the wire"
                client.join("#interop")
                receive(client, "join", lambda e: e.source.nick == client.get_nickname())
                receive(client, "endofnames")
            b.send_raw("MODE #interop")
            receive(b, "channelmodeis", lambda e: e.arguments == ["#interop", "+n"])
            b.send_raw("WHO #interop")
            receive(b, "whoreply", lambda e: "InspectA" in e.arguments)
            receive(b, "endofwho")
            b.send_raw("WHOIS InspectA")
            receive(b, "whoisuser", lambda e: e.arguments[0] == "InspectA")
            receive(b, "endofwhois")
            a.privmsg("#interop", "hello from independent client")
            receive(b, "pubmsg", lambda e: e.arguments == ["hello from independent client"])
            b.notice("InspectA", "private notice")
            receive(a, "privnotice", lambda e: e.arguments == ["private notice"])
            a.send_raw("KICK #interop InspectB :moderation check")
            receive(a, "kick", lambda e: e.arguments == ["InspectB", "moderation check"])
            receive(b, "kick", lambda e: e.arguments == ["InspectB", "moderation check"])
            b.join("#interop")
            receive(b, "endofnames")
            b.part("#interop")
            receive(a, "part", lambda e: e.source.nick == "InspectB")
            b.join("#interop")
            receive(b, "endofnames")
            b.quit("done")
            receive(a, "quit", lambda e: e.source.nick == "InspectB")
            a.disconnect()
        finally:
            server.terminate()
            server.wait(timeout=3)


if __name__ == "__main__":
    main()
