"""Prove the running daemon answers on both listeners, and show the banner."""
import socket
import ssl
import sys

HOST = "127.0.0.1"


def register(sock, nick):
    sock.sendall(f"NICK {nick}\r\nUSER {nick} 0 * :{nick} of the halo\r\n".encode())


def read_for(sock, seconds=1.5, limit=200):
    sock.settimeout(seconds)
    data = b""
    try:
        while len(data) < 65536:
            chunk = sock.recv(4096)
            if not chunk:
                break
            data += chunk
            if len([line for line in data.split(b"\r\n") if line]) >= limit:
                break
    except (socket.timeout, ssl.SSLError):
        pass
    return data.decode(errors="replace")


print("=== plaintext 127.0.0.1:6667 ===")
with socket.create_connection((HOST, 6667), timeout=3) as a:
    register(a, "Harbor")
    text = read_for(a)
    for line in text.splitlines():
        print("  " + line)
    joined = " 376 Harbor " in text
    print(f"  welcome complete: {joined}")

    with socket.create_connection((HOST, 6667), timeout=3) as b:
        register(b, "Guest")
        read_for(b)
        a.sendall(b"JOIN #lobby\r\n")
        print("  --- after JOIN #lobby ---")
        for line in read_for(a).splitlines():
            print("  " + line)
        b.sendall(b"JOIN #lobby\r\n")
        read_for(b)
        a.sendall(b"PRIVMSG #lobby :the daemon is up\r\n")
        relayed = read_for(b)
        print("  --- what Guest received ---")
        for line in relayed.splitlines():
            print("  " + line)
        print(f"  relayed to the second client: {'the daemon is up' in relayed}")

print()
print("=== TLS 127.0.0.1:6697 ===")
context = ssl.create_default_context(cafile="run/cert.pem")
context.check_hostname = False
with socket.create_connection((HOST, 6697), timeout=5) as raw:
    with context.wrap_socket(raw, server_hostname=HOST) as tls:
        print(f"  negotiated: {tls.version()} / {tls.cipher()[0]}")
        register(tls, "TlsGuest")
        text = read_for(tls)
        print(f"  registered over TLS: {' 376 TlsGuest ' in text}")
        print(f"  certificate check: {context.verify_mode.name}")

print()
print("=== a plaintext client on the TLS port is refused ===")
try:
    with socket.create_connection((HOST, 6697), timeout=3) as plain:
        plain.sendall(b"NICK Sneaky\r\n")
        plain.settimeout(2)
        reply = plain.recv(200)
        print("  server replied:", reply[:60] if reply else b"(closed)")
except Exception as error:  # noqa: BLE001
    print("  refused:", type(error).__name__, error)
