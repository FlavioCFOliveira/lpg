"""A Bolt client that sends exactly what it is told, for what the drivers
hide. PackStream comes from tools/expected-values/bolt.py (Bolt 5.8), with
the UUID of Bolt 6.1 added."""

import re
import socket
import struct
import sys
from pathlib import Path
from uuid import UUID

ROOT = Path(__file__).resolve().parents[3]
sys.path.append(str(ROOT / "tools/expected-values"))
sys.path.append(str(ROOT / "tools/bolt-drivers/python"))

import bolt  # noqa: E402
from bolt import Struct, pack  # noqa: E402

MAGIC = bytes.fromhex("6060B017")
REQUESTS = {"HELLO": 0x01, "GOODBYE": 0x02, "RESET": 0x0F, "RUN": 0x10, "BEGIN": 0x11,
            "COMMIT": 0x12, "ROLLBACK": 0x13, "DISCARD": 0x2F, "PULL": 0x3F,
            "TELEMETRY": 0x54, "ROUTE": 0x66, "LOGON": 0x6A, "LOGOFF": 0x6B}
ANSWERS = {0x70: "SUCCESS", 0x71: "RECORD", 0x7E: "IGNORED", 0x7F: "FAILURE"}


class Reader(bolt._Reader):
    def value(self):
        if self.b[self.at] == 0xE0:
            return UUID(bytes=bytes(self.take(17)[1:]))
        at = self.at
        try:
            return super().value()
        except UnicodeDecodeError as e:
            # A server that sends a string that is not UTF-8. bolt.py has read
            # the bytes of the string, and only them, when it fails to decode.
            if self.b[at] >> 4 != 0x8 and self.b[at] not in (0xD0, 0xD1, 0xD2):
                raise
            return {"not UTF-8": e.object.hex()}


class Raw(bytes):
    """Bytes that go into a message as they are."""


def encode(v):
    if isinstance(v, Raw):
        return bytes(v)
    if isinstance(v, Struct):
        return bytes([0xB0 + len(v.fields), v.tag]) + b"".join(map(encode, v.fields))
    if isinstance(v, dict):
        return b"\xda" + struct.pack(">I", len(v)) + b"".join(pack(k) + encode(x) for k, x in v.items())
    if isinstance(v, (list, tuple)):
        return b"\xd6" + struct.pack(">I", len(v)) + b"".join(map(encode, v))
    if isinstance(v, UUID):
        return b"\xe0" + v.bytes
    return pack(v)


def chunked(b, size=65535):
    return b"".join(struct.pack(">H", len(b[i:i + size])) + b[i:i + size]
                    for i in range(0, len(b), size)) + b"\0\0"


def offer(*proposals):
    """The client's handshake: up to four of (major, minor, range)."""
    b = b"".join(bytes([0, back, minor, major]) for major, minor, back in proposals)
    return MAGIC + b.ljust(16, b"\0")


class Wire:
    def __init__(self, address, timeout=20):
        host, _, port = address.rpartition(":")
        self.s = socket.create_connection((host, int(port)), timeout=timeout)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.s.close()

    def exactly(self, n):
        out = b""
        while len(out) < n:
            part = self.s.recv(n - len(out))
            if not part:
                raise ConnectionError("closed")
            out += part
        return out

    def handshake(self, *proposals):
        """The four bytes the server chose, or `closed`."""
        self.s.sendall(offer(*proposals))
        return self.answer(4)

    def answer(self, n):
        try:
            return self.exactly(n).hex(" ")
        except TimeoutError:
            return "silence"
        except (ConnectionError, OSError):
            return "closed"

    def varint(self):
        out = b""
        while not out or out[-1] & 0x80:
            out += self.exactly(1)
        return sum((b & 0x7F) << (7 * i) for i, b in enumerate(out))

    def send(self, name, *fields):
        tag = REQUESTS.get(name, name)
        self.s.sendall(chunked(encode(Struct(tag, *fields))))

    def message(self):
        """The next answer: [name, fields…], `closed`, or `silence`."""
        out = b""
        try:
            while True:
                n = struct.unpack(">H", self.exactly(2))[0]
                if n:
                    out += self.exactly(n)
                elif out:
                    m = Reader(out).value()
                    return [ANSWERS.get(m.tag, hex(m.tag)), *m.fields]
        except TimeoutError:
            return ["silence"]
        except (ConnectionError, OSError):
            return ["closed"]

    def until_summary(self):
        """The answers up to one that is no RECORD."""
        out = [self.message()]
        while out[-1][0] == "RECORD":
            out.append(self.message())
        return out

    def call(self, name, *fields):
        self.send(name, *fields)
        return self.until_summary()


TIMES = {"t_first", "t_last"}
HIDDEN = {"bookmark": "<bookmark>", "connection_id": "<text>"}


class Norm:
    """The normal form of raw answers: no times, identifiers or bookmarks."""

    def __init__(self, scrub):
        self.scrub, self.ids = scrub, {}

    def __call__(self, v, key=None):
        if key in TIMES and isinstance(v, int):
            return "<int>"
        if key in HIDDEN and isinstance(v, str) and v:
            return HIDDEN[key]
        if isinstance(v, str):
            return self.scrub(v)
        if isinstance(v, float):
            return {"float": repr(v)}
        if isinstance(v, bytes):
            return {"bytes": v.hex()}
        if isinstance(v, UUID):
            return {"uuid": str(v)}
        if isinstance(v, dict):
            return {k: self(v[k], k) for k in sorted(v)}
        if isinstance(v, (list, tuple)):
            return [self(x) for x in v]
        if isinstance(v, Struct):
            return {f"structure {v.tag:02X}": [self.element(v, i, f) for i, f in enumerate(v.fields)]}
        return v

    # The fields that hold identifiers: Node 4E, Relationship 52, UnboundRelationship 72.
    IDS = {0x4E: {0}, 0x52: {0, 1, 2}, 0x72: {0}}
    ELEMENT_IDS = {0x4E: {3}, 0x52: {5, 6, 7}, 0x72: {3}}

    def element(self, v, i, f):
        if i in self.IDS.get(v.tag, ()) and isinstance(f, int):
            return "<negative int>" if f < 0 else "<int>"
        if i in self.ELEMENT_IDS.get(v.tag, ()) and isinstance(f, str):
            return re.sub(r"\d+$", "<int>", self.scrub(f)) if ":" not in f else "<element_id>"
        return self(f)
