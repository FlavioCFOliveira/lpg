"""Writes the one input file that both driver suites read: the fixed values
of values.json and, from LPG_TEST_SEED, generated values and a generated
graph. The same seed and multiplier give the same file, byte for byte.

    generate.py --seed <hexadecimal ROOT or ROOT:TEST> --multiplier <n> --out <file>
"""

import argparse
import json
import math
import random
import struct
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

ZONES = ["Europe/Lisbon", "Europe/Berlin", "America/New_York", "Asia/Tokyo",
         "Australia/Sydney", "Africa/Johannesburg"]
# Characters of one to four UTF-8 bytes, with those that need care in JSON.
CHARS = "abcXYZ 09_'\"\\/\n\t\u0000\u007fàßñ€—漢字\ufeff\ufffd😀𐍈\u0301"


def fraction(r):
    n = r.choice([0, 1, 500_000_000, 999_999_999, r.randrange(10**9)])
    return f".{n:09}".rstrip("0") if n else ""


def clock(r):
    return f"{r.randrange(24):02}:{r.randrange(60):02}:{r.randrange(60):02}{fraction(r)}"


def offset(r):
    m = r.choice([0, 60, -300, 330, 345, r.randrange(-720, 781)])
    return f"{'-' if m < 0 else '+'}{abs(m) // 60:02}:{abs(m) % 60:02}"


def day(r):
    return (date(1, 1, 1) + timedelta(days=r.choice(
        [r.randrange(3_652_000), r.randrange(715_000, 740_000)]))).isoformat()


def integer(r):
    bits = r.randrange(65)
    n = r.getrandbits(bits) if bits else 0
    return {"int": str(max(-2**63, min(2**63 - 1, r.choice([n, -n]))))}


def floating(r):
    f = r.choice([
        struct.unpack(">d", r.randbytes(8))[0], r.uniform(-1e3, 1e3),
        float(r.randrange(-100, 100)), r.choice([0.0, -0.0, 5e-324, math.inf, -math.inf])])
    return {"float": "NaN" if f != f else repr(f).replace("inf", "Infinity")}


def text(r):
    n = r.choice([0, 1, 5, 15, 16, 40, 255, 256, 300])
    return "".join(r.choice(CHARS) for _ in range(n))


def zoned(r):
    # Noon has no gap and no overlap in these zones.
    zone = r.choice(ZONES)
    at = datetime(r.randrange(1990, 2037), r.randrange(1, 13), r.randrange(1, 29),
                  12, r.randrange(60), r.randrange(60), tzinfo=ZoneInfo(zone))
    off = at.isoformat()[-6:]
    return {"datetime": f"{at.isoformat()[:19]}{fraction(r)}{off}[{zone}]"}


def zoned_offset(r):
    # Years 2 to 9998: the instant in UTC stays in the years both drivers hold.
    d = day(r)
    return {"datetime": f"{'0002' + d[4:-2] + '01' if d < '0002' or d > '9998' else d}T{clock(r)}{offset(r)}"}


def point(r):
    srid = r.choice([7203, 9157, 4326, 4979])
    c = ([r.uniform(-180, 180), r.uniform(-90, 90)] if srid in (4326, 4979)
         else [r.uniform(-1e6, 1e6), r.uniform(-1e6, 1e6)])
    if srid in (9157, 4979):
        c.append(r.uniform(-1e4, 1e4))
    return {"point": [srid, *map(repr, c)]}


SCALARS = [
    lambda r: r.choice([True, False]), integer, integer, floating, text, text,
    lambda r: {"bytes": r.randbytes(r.choice([0, 1, 30, 300])).hex()},
    lambda r: {"date": day(r)}, lambda r: {"local_time": clock(r)},
    lambda r: {"time": clock(r) + offset(r)},
    lambda r: {"local_datetime": f"{day(r)}T{clock(r)}"}, zoned_offset, zoned,
    # Seconds not negative: the Python driver gives seconds and nanoseconds one sign.
    lambda r: {"duration": [r.randrange(-10**6, 10**6), r.randrange(-10**6, 10**6),
                            r.randrange(10**9), r.randrange(10**9)]},
    point,
]


def value(r, depth=0):
    kind = r.random()
    if depth < 3 and kind < 0.12:
        return [value(r, depth + 1) for _ in range(r.choice([0, 1, 3, 15, 16, 20]))]
    if depth < 3 and kind < 0.24:
        n = r.choice([0, 1, 3, 15, 16, 20])
        return {"map": {f"{text(r)[:8]}{i}": value(r, depth + 1) for i in range(n)}}
    if kind < 0.28:
        return None
    return r.choice(SCALARS)(r)


def graph(r, nodes, edges):
    prop = [f for f in SCALARS if f is not SCALARS[6]]
    # Memgraph and lpg store no list of points or bytes; property lists are of integers.
    prop.append(lambda r: [integer(r) for _ in range(r.randrange(5))])
    rows = [{"i": {"int": str(i)}, "a": r.choice(prop)(r), "b": r.choice([None, integer(r)])}
            for i in range(nodes)]
    ends = [{"s": {"int": str(r.randrange(nodes))}, "t": {"int": str(r.randrange(nodes))},
             "w": {"int": str(r.randrange(-1000, 1000))}} for _ in range(edges)]
    return {"nodes": rows, "edges": ends}


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--seed", required=True)
    a.add_argument("--multiplier", type=int, default=1)
    a.add_argument("--out", required=True)
    a = a.parse_args()
    # A string seed gives the same stream in every Python 3 (version 2 seeding).
    root = ":".join(f"{int(p, 16):X}" for p in a.seed.split(":"))
    r = random.Random(f"lpg-bolt-drivers {root}")
    fixed = json.loads((Path(__file__).parent / "values.json").read_text())["values"]
    out = {"seed": root, "multiplier": a.multiplier, "values": fixed,
           "generated_values": [value(r) for _ in range(200 * a.multiplier)],
           "generated_graph": graph(r, 40 * a.multiplier, 100 * a.multiplier)}
    Path(a.out).write_text(json.dumps(out, ensure_ascii=True, indent=1) + "\n")


main()
