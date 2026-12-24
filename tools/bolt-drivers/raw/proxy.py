"""Forces a Bolt version on a driver, which has no setting for it: a TCP
proxy that replaces the four proposals of the client's handshake by one.

    proxy.py --to host:port --version 5.4

It listens on a port of 127.0.0.1 that the system chooses, prints the port,
and runs until it is stopped."""

import argparse
import socket
import threading

from wire import offer


def pump(a, b):
    try:
        while part := a.recv(65536):
            b.sendall(part)
    except OSError:
        pass
    for s in (a, b):
        # Both ways end together: a half-closed connection helps no scenario.
        try:
            s.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass


def serve(client, to, handshake):
    with client:
        try:
            client.settimeout(10)
            got = b""
            while len(got) < 20:
                part = client.recv(20 - len(got))
                if not part:
                    return
                got += part
            client.settimeout(None)
            server = socket.create_connection(to)
        except OSError:
            return
        with server:
            for s in (client, server):
                s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            server.sendall(handshake)
            back = threading.Thread(target=pump, args=(server, client), daemon=True)
            back.start()
            pump(client, server)
            back.join()


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--to", required=True)
    a.add_argument("--version", required=True)
    a = a.parse_args()
    host, _, port = a.to.rpartition(":")
    major, minor = map(int, a.version.split("."))
    listener = socket.create_server(("127.0.0.1", 0))
    print(listener.getsockname()[1], flush=True)
    while True:
        client, _ = listener.accept()
        threading.Thread(target=serve, args=(client, (host, int(port)), offer((major, minor, 0))),
                         daemon=True).start()


main()
