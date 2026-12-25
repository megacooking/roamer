"""Carries UDP packets between the two containers as dev/e2e/relay.py does, through a network that is made up.

    net.py host|client WAY

WAY is one of WAYS below. Each side slows down what it sends to the other. A summary goes to
/share/net-SIDE when /share/net-stop appears.
"""
import collections, json, os, random, select, socket, sys, time

HOST, PORT = "/share/udp-host", 47600
MOST = 4 << 20  # What the system gives at most. Without it, a burst gets lost here.


class Way:
    def __init__(self, rate, delay, holds=(0, 0, 0), loss=0, burst=1, queue=1 << 20):
        self.rate = rate * 1e6 / 8  # Mbit/s
        self.delay = delay / 1000  # One way, in ms
        # Somebody else uses the air: how often, and at least and at most for how long, in ms.
        self.every, self.least, self.most = (it / 1000 for it in holds)
        self.loss, self.burst = loss, burst  # The share of all packets, and how many in a row
        self.queue = queue  # In bytes. What does not fit is lost.


WAYS = {
    "clean": Way(940, 0.2, queue=2 << 20),
    # A computer or two away from the access point, with neighbors.
    "wifi": Way(60, 1.5, (60, 5, 15), 0.0075, 4, 500_000),
    "bad": Way(25, 5, (100, 10, 40), 0.02, 8, 250_000),
}


class Pipe:
    """One direction."""

    def __init__(self, way, seed):
        self.way, self.random = way, random.Random(seed)
        self.free = 0  # When the last packet has left
        self.hold = (time.monotonic(), 0)  # When the next hold begins, and how long it is
        self.waiting = collections.deque()  # When it arrives, and what to call then
        self.leaving = collections.deque()  # When it leaves, and its size
        self.held = self.lose = self.later = 0
        self.count = collections.Counter()

    def put(self, now, size, deliver):
        way = self.way
        size += 28  # IP and UDP
        while self.leaving and self.leaving[0][0] <= now:
            self.held -= self.leaving.popleft()[1]
        self.count["packets"] += 1
        self.count["bytes"] += size
        self.count["most_queued"] = max(self.count["most_queued"], self.held + size)
        if self.held + size > way.queue:
            self.count["too_many"] += 1
            return
        start = max(now, self.free)
        while way.every and self.hold[0] <= start:
            begin, length = self.hold
            start = max(start, begin + length)
            self.hold = (begin + length + self.random.expovariate(1 / way.every), self.random.uniform(way.least, way.most))
        self.free = start + size / way.rate
        self.held += size
        self.leaving.append((self.free, size))
        if self.lose == 0 and self.random.random() < way.loss / way.burst:
            self.lose = 1 + int(self.random.expovariate(1 / (way.burst - 0.5)))
        if self.lose > 0:
            self.lose -= 1
            self.count["lost"] += 1
            return
        self.waiting.append((self.free + way.delay, deliver))

    def due(self, now):
        while self.waiting and self.waiting[0][0] <= now:
            try:
                self.waiting[0][1]()
            except BlockingIOError:
                # The other side has to take some first. Nothing may get lost by accident.
                self.count["blocked"] += 1
                self.later = now + 0.0002
                return
            except OSError:
                self.count["refused"] += 1
            self.waiting.popleft()

    def next(self):
        return max(self.waiting[0][0], self.later) if self.waiting else None


def large(s):
    s.setblocking(False)
    for buffer in (socket.SO_RCVBUF, socket.SO_SNDBUF):
        s.setsockopt(socket.SOL_SOCKET, buffer, MOST)
    return s


def unix(path):
    if os.path.exists(path):
        os.unlink(path)
    s = large(socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM))
    s.bind(path)
    os.chmod(path, 0o666)
    return s


def udp():
    return large(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))


def main(side, way):
    pipe = Pipe(WAYS[way], side + os.environ.get("SEED", ""))
    if side == "host":
        front = unix(HOST)
        make = lambda peer: udp()
        to_app = lambda back, data, peer: back.sendto(data, ("127.0.0.1", PORT))
    else:
        front = udp()
        front.bind(("127.0.0.1", PORT))
        make = lambda peer: unix(f"/share/udp-{peer[1]}")
        to_app = None
    # On the host, `front` hears the other side and `backs` the agent. On the client, `front`
    # hears roamer and `backs` the other side.
    backs, peers = {}, {}
    while not os.path.exists("/share/net-stop"):
        due = pipe.next()
        wait = 0.2 if due is None else max(0, due - time.monotonic())
        ready, _, _ = select.select([front, *peers], [], [], wait)
        pipe.due(time.monotonic())
        for s in ready:
            for _ in range(64):
                try:
                    data, sender = s.recvfrom(65536)
                except BlockingIOError:
                    break
                except OSError:
                    continue
                now = time.monotonic()
                if s is front and sender not in backs:
                    backs[sender] = make(sender)
                    peers[backs[sender]] = sender
                if side == "host" and s is front:
                    to_app(backs[sender], data, sender)
                elif side == "client" and s is not front:
                    front.sendto(data, peers[s])
                elif side == "host":
                    pipe.put(now, len(data), lambda data=data, peer=peers[s]: front.sendto(data, peer))
                else:
                    pipe.put(now, len(data), lambda data=data, back=backs[sender]: back.sendto(data, HOST))
    with open(f"/share/net-{side}", "w") as file:
        json.dump(pipe.count, file)


if __name__ == "__main__":
    main(*sys.argv[1:])
