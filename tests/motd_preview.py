"""Show exactly what a terminal client renders for the greeting banner."""
import re
import socket
import subprocess
import sys
import time

BIN = sys.argv[1]
proc = subprocess.Popen([BIN, "--port", "6686"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
time.sleep(0.8)
try:
    s = socket.create_connection(("127.0.0.1", 6686), timeout=3)
    s.sendall(b"NICK Pilgrim\r\nUSER pilgrim 0 * :Pilgrim\r\n")
    s.settimeout(2)
    data = b""
    try:
        while b" 376 Pilgrim " not in data:
            chunk = s.recv(4096)
            if not chunk:
                break
            data += chunk
    except socket.timeout:
        pass

    text = data.decode("utf-8", errors="replace")
    motd = [line for line in text.split("\r\n") if " 372 Pilgrim :-" in line]
    print(f"MOTD frames: {len(motd)}")
    widest = 0
    print("--- as the client renders it ---")
    for frame in motd:
        body = frame.split(" :-", 1)[1].lstrip(" ")
        widest = max(widest, len(body))
        print(f"|{body}")
    print("--- end ---")
    print(f"widest rendered line: {widest} columns")
    print("375 present:", " 375 Pilgrim :-" in text)
    print("376 present:", " 376 Pilgrim :End of MOTD command" in text)
    assert " 375 Pilgrim :-" in text and " 376 Pilgrim " in text, "MOTD framing missing"
    assert ".-~~~~~~~~~-." in text, "the halo did not survive the wire"
    assert "\\___/" in text, "the grin did not survive the wire"
    assert "_||_" in text, "the legs did not survive the wire"
    assert widest <= 76, f"an art line is too wide for a narrow client: {widest}"
    s.close()
finally:
    proc.terminate()
print("greeting banner verified")