"""Capture a real session transcript from the running daemon, for the site.

Every line printed here comes off the wire; nothing is hand-written. Reads use an
explicit buffer and `select`, because a timeout on a buffered socket reader
leaves it unusable for the rest of the session.
"""
import select
import socket
import subprocess
import sys
import time

BIN = sys.argv[1]
PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 6687
proc = subprocess.Popen([BIN, "--port", str(PORT)], stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL)
time.sleep(0.8)


class Client:
    def __init__(self, nick):
        self.sock = socket.create_connection(("127.0.0.1", PORT), timeout=3)
        self.buffer = b""
        self.sock.sendall(
            f"NICK {nick}\r\nUSER {nick} 0 * :{nick} of the halo\r\n".encode()
        )

    def send(self, text):
        self.sock.sendall(text.encode())

    def lines(self, until=None, limit=64, timeout=2.0):
        """Read whole lines until `until` appears or the wait runs out."""
        out = []
        deadline = time.time() + timeout
        while len(out) < limit:
            while b"\r\n" in self.buffer:
                line, self.buffer = self.buffer.split(b"\r\n", 1)
                text = line.decode(errors="replace")
                out.append(text)
                if until and until in text:
                    return out
            remaining = deadline - time.time()
            if remaining <= 0:
                return out
            ready, _, _ = select.select([self.sock], [], [], remaining)
            if not ready:
                return out
            chunk = self.sock.recv(8192)
            if not chunk:
                return out
            self.buffer += chunk
        return out

    def close(self):
        self.sock.close()


def show(label, lines):
    print(f"### {label}")
    for line in lines:
        print("   " + line)
    print()


a = Client("Warden")
b = Client("Visitor")
try:
    show("registration", a.lines(until=" 376 Warden ", limit=10))
    a.send("JOIN #halo\r\n")
    show("first member joins", a.lines(until=" 366 Warden #halo "))
    a.send("TOPIC #halo :Mind the halo\r\n")
    show("topic set (as Visitor sees it)", b.lines(until=" 375 Visitor ", limit=2) + [])

    a.send("MODE #halo +i\r\nMODE #halo +l 5\r\n")
    show("moderation", a.lines(until=" MODE #halo +l 5"))
    a.send("MODE #halo\r\nNAMES #halo\r\n")
    show("reading the room", a.lines(until=" 366 Warden #halo "))
    a.send("WHOIS Warden\r\n")
    show("whois", a.lines(until=" 318 Warden Warden "))
    a.send("PART #halo :back to the choir\r\n")
    show("parting", a.lines(until=" PART #halo "))
finally:
    a.close()
    b.close()
    proc.terminate()
