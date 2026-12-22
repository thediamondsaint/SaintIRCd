"""Harbor over TLS: SaintIRCd's rustls listener against the real client code.

Usage: python tests/harbor_tls.py HARBOR_DIR SERVER_EXE

Harbor's connection class uses ssl.create_default_context(), which verifies the
certificate, so the generated self-signed certificate is supplied through
SSL_CERT_FILE. That is the documented way to make a default context trust an
extra root, and it keeps the verification path switched on.
"""
import os
import queue
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def wait_for(events, command, timeout=8.0):
    """Collect events until one carries the wanted command; return that message."""
    deadline = time.monotonic() + timeout
    seen = []
    while time.monotonic() < deadline:
        try:
            kind, payload = events.get(timeout=0.2)
        except queue.Empty:
            continue
        if kind == 'message':
            text = f"{payload.command} {' '.join(payload.args)}"
            seen.append(text)
            if payload.command == command:
                return payload, seen
        elif kind == 'status':
            raise AssertionError(f'connection reported: {payload}')
        elif kind == 'closed':
            raise AssertionError(f'connection closed before {command}; saw {seen[-6:]}')
    raise AssertionError(f'no {command} within {timeout}s; saw {seen[-6:]}')


def main():
    harbor_dir, executable = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    sys.path.insert(0, str(harbor_dir))
    import irc

    with tempfile.TemporaryDirectory(prefix='saintircd-harbor-tls-') as work:
        work = Path(work)
        cert, key = work / 'cert.pem', work / 'key.pem'
        server = subprocess.Popen(
            [str(executable), '--port', '6682', '--tls-port', '6697',
             '--tls-cert', str(cert), '--tls-key', str(key), '--generate-self-signed'],
            stderr=subprocess.PIPE)
        try:
            deadline = time.monotonic() + 8
            while True:
                if server.poll() is not None:
                    raise RuntimeError(server.stderr.read().decode(errors='replace'))
                try:
                    with socket.create_connection(('127.0.0.1', 6697), timeout=.2):
                        break
                except OSError:
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(.05)

            # With the certificate trusted, Harbor's verifying TLS path works.
            os.environ['SSL_CERT_FILE'] = str(cert)
            a_events, b_events = queue.Queue(), queue.Queue()
            a = irc.Connection('127.0.0.1', 6697, 'HarborTLS', True, a_events)
            b = irc.Connection('127.0.0.1', 6697, 'HarborB', True, b_events)
            a.start()
            b.start()
            welcome, _ = wait_for(a_events, '001')
            print('TLS welcome:', ' '.join(welcome.args)[:60])
            assert 'HarborTLS' in ' '.join(welcome.args), welcome
            wait_for(b_events, '001')

            a.send('JOIN #TlsRoom')
            wait_for(a_events, '366')
            print('joined over TLS')
            b.send('JOIN #TlsRoom')
            wait_for(b_events, '366')

            a.send('PRIVMSG #TlsRoom :encrypted hello from Harbor')
            relayed, _ = wait_for(b_events, 'PRIVMSG')
            assert 'encrypted hello from Harbor' in ' '.join(relayed.args), relayed
            print('Harbor received relayed message over TLS:', ' '.join(relayed.args))

            a.disconnect()
            b.disconnect()
            time.sleep(0.3)

            # Verification must actually be in force: without the extra root the
            # same connection is rejected.
            del os.environ['SSL_CERT_FILE']
            ctx = __import__('ssl').create_default_context()
            raw = socket.create_connection(('127.0.0.1', 6697), timeout=5)
            try:
                ctx.wrap_socket(raw, server_hostname='127.0.0.1')
                raise AssertionError('verification should have rejected the self-signed certificate')
            except __import__('ssl').SSLCertVerificationError as error:
                print('untrusted certificate rejected as expected:', error.verify_message[:50])
        finally:
            server.terminate()
    print('harbor TLS smoke passed')


if __name__ == '__main__':
    main()
