"""Carries UDP packets between the two containers through Unix sockets in /share.

The containers have separate private networks, so neither can reach this machine.
Delete /share/cable to cut the connection without a goodbye.
"""
import os, select, socket, sys

HOST, PORT = "/share/udp-host", 47600


def unix(path):
    if os.path.exists(path):
        os.unlink(path)
    s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    s.bind(path)
    os.chmod(path, 0o666)
    return s


def udp():
    return socket.socket(socket.AF_INET, socket.SOCK_DGRAM)


side = sys.argv[1]
if side == "host":
    front = unix(HOST)
    # One UDP socket for each client address, as if every client were its own machine.
    make = lambda peer: udp()
    send_on = lambda back, data, peer: back.sendto(data, ("127.0.0.1", PORT))
else:
    front = udp()
    front.bind(("127.0.0.1", PORT))
    make = lambda peer: unix(f"/share/udp-{peer[1]}")
    send_on = lambda back, data, peer: back.sendto(data, HOST)

backs, peers = {}, {}
while True:
    ready, _, _ = select.select([front, *peers], [], [])
    for s in ready:
        data, sender = s.recvfrom(65536)
        if not os.path.exists("/share/cable"):
            continue
        try:
            if s is front:
                if sender not in backs:
                    backs[sender] = make(sender)
                    peers[backs[sender]] = sender
                send_on(backs[sender], data, sender)
            else:
                front.sendto(data, peers[s])
        except OSError:
            pass  # As on a real network, a packet can get lost.
