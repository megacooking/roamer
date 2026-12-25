"""Says how smooth a run of run.sh was, from the files that it left.

    report.py DIRECTORY...

One directory is described in detail. Of several, it says the median and the range.
"""
import calendar, json, re, statistics, sys, time


def at(values, share):
    values = sorted(values)
    return values[min(len(values) - 1, int(len(values) * share))] if values else float("nan")


def lines(path, wanted):
    """The time in seconds and the numbers of every line of a log that has this text."""
    for line in open(path, errors="replace"):
        line = re.sub(r"\x1b\[[0-9;]*m", "", line)
        if wanted in line and (found := re.search(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)Z", line)):
            when = calendar.timegm(time.strptime(found[1], "%Y-%m-%dT%H:%M:%S")) + float(found[2])
            yield when, {name: int(value) for name, value in re.findall(r"(\w+)[=:] ?(\d+)\b", line)}


def measure(run):
    seen = [(when / 1e9, number) for when, number in json.load(open(f"{run}/seen"))]
    begin, end = seen[0][0], seen[-1][0]
    long = end - begin
    drawn, moved = {}, []
    for line in open(f"{run}/drawn"):
        if len(parts := line.split()) == 4:
            drawn[int(parts[0])] = (int(parts[1]) / 1e9, int(parts[2]) / 1e9)
            moved.append((int(parts[1]) / 1e9, int(parts[3])))
    new, last = [], None
    back = unread = 0
    for when, number in seen:
        if number is None:
            unread += 1
        elif number != last:
            if last is not None and number < last:
                back += 1
            new.append((when, number))
            last = number
    ticks = [b[0] - a[0] for a, b in zip(seen, seen[1:])]
    refresh = statistics.median(ticks)
    gaps = [1000 * (b[0] - a[0]) for a, b in zip(new, new[1:])]
    late = [1000 * (when - drawn[number][0]) for when, number in new if number in drawn]
    inside = lambda when: begin <= when <= end
    made = [1000 * (b[0] - a[0]) for a, b in zip(drawn.values(), list(drawn.values())[1:]) if inside(a[0])]
    hand = [far for when, far in moved if inside(when)]
    result = {
        "seconds": long,
        "drawn fps": sum(inside(when) for when, _ in drawn.values()) / long,
        "drawn gap p99": at(made, 0.99),
        "new fps": len(new) / long,
        # Without those that the desktop of the test itself has missed.
        "refreshes without new %": 100 - 100 * len(new) / len(seen),
        "gaps > 1.5 refreshes %": 100 * sum(gap > 1500 * refresh for gap in gaps) / max(len(gaps), 1),
        "gap p50": at(gaps, 0.5), "gap p95": at(gaps, 0.95), "gap p99": at(gaps, 0.99), "gap max": max(gaps, default=float("nan")),
        "gaps > 50 ms": sum(gap > 50 for gap in gaps),
        "late p50": at(late, 0.5), "late p95": at(late, 0.95), "late p99": at(late, 0.99),
        "back or unread": back + unread,
        # How even the game gets the mouse, which moves at the same speed all the time.
        "mouse p5": at(hand, 0.05), "mouse p50": at(hand, 0.5), "mouse p95": at(hand, 0.95),
        "ticks > 1.5 refreshes": sum(tick > 1.5 * refresh for tick in ticks),
    }
    sent = {it["frame"]: (when, it) for when, it in lines(f"{run}/compositor.log", "sent") if "encoding" in it}
    got = {it["frame"]: (when, it) for when, it in lines(f"{run}/client.log", "waited") if "took" in it}
    sent = {frame: it for frame, it in sent.items() if inside(it[0])}
    if sent:
        sizes = [it["bytes"] / 1000 for _, it in sent.values()]
        result |= {
            "sent fps": len(sent) / long,
            "Mbit/s video": sum(sizes) * 8 / 1000 / long,
            "KB p50": at(sizes, 0.5), "KB p99": at(sizes, 0.99), "KB max": max(sizes),
            "encode ms p50": at([it["encoding"] / 1000 for _, it in sent.values()], 0.5),
            "encode ms p99": at([it["encoding"] / 1000 for _, it in sent.values()], 0.99),
        }
    both = [(sent[frame], got[frame]) for frame in sent if frame in got]
    if both:
        # The viewer says it when it is done, so what it did itself is taken off.
        ways = [1000 * (there - here) - (it["waited"] + it["took"]) / 1000 for (here, _), (there, it) in both]
        result |= {
            "way ms p50": at(ways, 0.5), "way ms p95": at(ways, 0.95), "way ms p99": at(ways, 0.99),
            "waited ms p50": at([it["waited"] / 1000 for _, (_, it) in both], 0.5),
            "waited ms p95": at([it["waited"] / 1000 for _, (_, it) in both], 0.95),
            "took ms p50": at([it["took"] / 1000 for _, (_, it) in both], 0.5),
            "took ms p99": at([it["took"] / 1000 for _, (_, it) in both], 0.99),
        }
    for side in ("host", "client"):
        try:
            net = json.load(open(f"{run}/net-{side}"))
            result[f"net {side} Mbit/s"] = net["bytes"] * 8 / 1e6 / (long + 8)
            result[f"net {side} lost"] = net.get("lost", 0)
            result[f"net {side} full"] = net.get("too_many", 0)
            for name, used in json.load(open(f"{run}/usage-{side}")).items():
                if used / long > 0.01:
                    result[f"{side} {name} %"] = 100 * used / long
        except OSError:
            pass
    return result


runs = [measure(run) for run in sys.argv[1:]]
for name in dict.fromkeys(name for run in runs for name in run):
    values = [run.get(name, 0.0) for run in runs]
    spread = f"   {min(values):.1f} to {max(values):.1f}" if len(runs) > 1 else ""
    print(f"{name:28} {statistics.median(values):9.1f}{spread}")
