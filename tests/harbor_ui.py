"""Windows desktop smoke test: python tests/harbor_ui.py HARBOR_DIR SERVER_EXE."""
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import tkinter as tk


def main():
    harbor_dir, executable = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    sys.path.insert(0, str(harbor_dir))
    import harbor

    with tempfile.TemporaryDirectory(prefix="saintircd-harbor-") as settings:
        harbor.CONFIG = Path(settings) / "settings.json"
        with subprocess.Popen([str(executable)], stderr=subprocess.PIPE) as server:
            root = None
            clients = []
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

                root = tk.Tk()
                a, b = (harbor.Harbor(window) for window in (root, tk.Toplevel(root)))
                clients = [a, b]

                def wait(predicate, label):
                    deadline = time.monotonic() + 5
                    while time.monotonic() < deadline:
                        root.update()
                        if predicate():
                            print(label)
                            return
                        time.sleep(.01)
                    raise AssertionError(label)

                for app, nick in ((a, "SailorA"), (b, "SailorB")):
                    app.open_connection()
                    for key, value in (("host", "127.0.0.1"), ("port", "6667"), ("nick", nick)):
                        app.fields[key].set(value)
                    app.secure.set(False)
                    app.toggle_connection()
                    wait(lambda: app.state.get() == f"Online as {nick}", f"Desktop online: {nick}")

                a.command("/join #harbor")
                wait(lambda: a.active.name == "#harbor", "First client joined #harbor")
                a.command("/quote TOPIC #harbor :Welcome aboard")
                wait(lambda: a.topic.cget("text") == "Welcome aboard", "Topic displayed for setter")
                b.browse_channels()
                browser = b.channel_browser
                table = browser.listing
                wait(lambda: not browser.requesting and bool(table.get_children()), "Channel browser populated")
                row, = table.get_children()
                name, users, topic = table.item(row, "values")
                assert (name, str(users), topic) == ("#harbor", "1", "Welcome aboard")
                table.selection_set(row)
                browser.join_selected()
                wait(lambda: b.active.name == "#harbor" and set(b.active.members) == {"sailora", "sailorb"},
                     "Joined from browser; both members visible")
                wait(lambda: b.topic.cget("text") == "Welcome aboard", "Topic displayed on join")
                b.command("/quote TOPIC #harbor :")
                wait(lambda: not a.active.topic and not b.active.topic
                     and not a.topic.winfo_manager() and not b.topic.winfo_manager(), "Topic clears in both windows")
                a.send("PRIVMSG #harbor :hello from the desktop")
                wait(lambda: "hello from the desktop" in b.transcript.get("1.0", "end"), "Desktop chat displayed")
                link = "https://example.invalid/share/harbor-demo?name=notes%20draft.txt"
                a.command(f"/msg SailorB Download: {link}")
                wait(lambda: b.find("SailorA") is not None, "Share link opened a private conversation")
                b.show(b.find("SailorA"))
                wait(lambda: link in b.transcript.get("1.0", "end"), "Share link displayed unchanged in Harbor")
                b.show(b.find("#harbor"))
                assert b.active.members["sailora"] == "@SailorA"
                a.command("/quote KICK #harbor SailorB :moderation test")
                wait(lambda: set(a.find("#harbor").members) == {"sailora"} and not b.find("#harbor").members,
                     "KICK updated both Harbor member lists")
                b.command("/join #harbor")
                wait(lambda: set(a.find("#harbor").members) == {"sailora", "sailorb"}
                     and set(b.find("#harbor").members) == {"sailora", "sailorb"}, "Guest rejoined the open room")
                a.command("/part #harbor")
                wait(lambda: set(b.active.members) == {"sailorb"}, "PART removed the peer from the member list")
                b.command("/part #harbor")
                wait(lambda: not b.find("#harbor").members, "Last member parted")
                b.browse_channels()
                browser = b.channel_browser
                browser.refresh()
                wait(lambda: not browser.requesting and not browser.listing.get_children(), "Empty room removed from browser")
            finally:
                for client in clients:
                    if client.connection:
                        client.connection.disconnect()
                for client in clients:
                    if client.connection:
                        client.connection.thread.join(3)
                if root:
                    root.destroy()
                server.terminate()
                server.wait(timeout=3)


if __name__ == "__main__":
    main()
