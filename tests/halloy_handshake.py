"""Drive the live daemon through the handshake a modern client like Halloy sends."""
import socket

HOST, PORT = "127.0.0.1", 6667


def collect(sock, seconds=1.2):
    sock.settimeout(seconds)
    data = b""
    try:
        while True:
            chunk = sock.recv(4096)
            if not chunk:
                break
            data += chunk
    except socket.timeout:
        pass
    return data.decode(errors="replace")


def show(label, text, keep=6):
    lines = [l for l in text.splitlines() if l]
    print(f"--- {label} ({len(lines)} lines shown: {min(keep, len(lines))})")
    for line in lines[:keep]:
        print("   " + line)


with socket.create_connection((HOST, PORT), timeout=3) as sock:
    # Exactly what Halloy opens with: CAP LS 302 before registering.
    sock.sendall(b"CAP LS 302\r\n")
    advertised = collect(sock)
    show("CAP LS 302", advertised)

    sock.sendall(b"NICK Saint\r\nUSER Saint 0 * :Saint\r\n")
    paused = collect(sock)
    print(f"--- welcome held back while CAP is open: {not paused.strip()} (nothing sent yet: {not paused.strip()})")

    # Request only what the server actually advertised.
    caps = []
    for line in advertised.splitlines():
        if " CAP " in line and " LS " in line:
            caps = [c for c in line.split(":")[-1].split() if c and "=" not in c]
    print(f"--- advertised capabilities: {caps or 'none'}")
    if caps:
        sock.sendall(f"CAP REQ :{' '.join(caps)}\r\n".encode())
        show("CAP REQ", collect(sock), 3)
    sock.sendall(b"CAP END\r\n")
    welcome = collect(sock, 1.5)
    show("after CAP END", welcome, 8)
    print(f"--- registered: {' 001 Saint ' in welcome}")

    sock.sendall(b"JOIN #lobby\r\n")
    show("JOIN #lobby", collect(sock), 4)
    sock.sendall(b"PING :halloy-would-send-this\r\n")
    show("PING", collect(sock), 2)
