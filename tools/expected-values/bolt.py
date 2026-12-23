"""A minimal Bolt 5.8 client (Python standard library only): it gives what
Neo4j's HTTP interface does not, the GQLSTATUS of an error and its cause.

Written from the public protocol documentation
(https://neo4j.com/docs/bolt/current/): handshake, chunking, PackStream,
HELLO, LOGON, BEGIN, RUN, PULL, COMMIT, ROLLBACK, RESET.
"""

import socket
import struct
import time
from datetime import date, timedelta


class Struct:
    """A PackStream structure: its tag and fields."""

    def __init__(self, tag, *fields):
        self.tag, self.fields = tag, fields

    def __repr__(self):
        return f"Struct({self.tag:#x}, {self.fields})"


class Failure(Exception):
    """A FAILURE message; `codes` is its GQLSTATUS, then those of its causes."""

    def __init__(self, meta):
        self.code = meta.get("neo4j_code", meta.get("code", ""))
        self.message = meta.get("message", "")
        self.codes, self.texts, m = [], [], meta
        while m:
            self.codes.append(m.get("gql_status", ""))
            self.texts.append(m.get("description", ""))
            m = m.get("cause")
        super().__init__(f"{'/'.join(self.codes)} {self.message}")


def pack(v):
    if v is None:
        return b"\xc0"
    if v is True:
        return b"\xc3"
    if v is False:
        return b"\xc2"
    if isinstance(v, int):
        return struct.pack(">b", v) if -16 <= v < 128 else b"\xcb" + struct.pack(">q", v)
    if isinstance(v, float):
        return b"\xc1" + struct.pack(">d", v)
    if isinstance(v, str):
        b = v.encode()
        return (bytes([0x80 + len(b)]) if len(b) < 16 else b"\xd2" + struct.pack(">I", len(b))) + b
    if isinstance(v, (bytes, bytearray)):
        return b"\xce" + struct.pack(">I", len(v)) + bytes(v)
    if isinstance(v, (list, tuple)):
        return b"\xd6" + struct.pack(">I", len(v)) + b"".join(map(pack, v))
    if isinstance(v, dict):
        return (b"\xda" + struct.pack(">I", len(v))
                + b"".join(pack(k) + pack(x) for k, x in v.items()))
    if isinstance(v, Struct):
        return bytes([0xB0 + len(v.fields), v.tag]) + b"".join(map(pack, v.fields))
    raise TypeError(type(v))


class _Reader:
    def __init__(self, b):
        self.b, self.at = b, 0

    def take(self, n):
        self.at += n
        return self.b[self.at - n:self.at]

    def num(self, fmt):
        return struct.unpack(">" + fmt, self.take(struct.calcsize(fmt)))[0]

    def value(self):
        m = self.num("B")
        if m < 0x80:
            return m
        if m >= 0xF0:
            return m - 256
        high, low = m & 0xF0, m & 0x0F
        if high == 0x80:
            return self.take(low).decode()
        if high == 0x90:
            return [self.value() for _ in range(low)]
        if high == 0xA0:
            return {self.value(): self.value() for _ in range(low)}
        if high == 0xB0:
            tag = self.num("B")
            return Struct(tag, *[self.value() for _ in range(low)])
        if m == 0xC0:
            return None
        if m == 0xC1:
            return self.num("d")
        if m in (0xC2, 0xC3):
            return m == 0xC3
        if 0xC8 <= m <= 0xCB:
            return self.num("bhiq"[m - 0xC8])
        size = self.num("BHI"[m & 3])
        kind = m & 0xFC
        if kind == 0xCC:
            return bytes(self.take(size))
        if kind == 0xD0:
            return self.take(size).decode()
        if kind == 0xD4:
            return [self.value() for _ in range(size)]
        return {self.value(): self.value() for _ in range(size)}


class Connection:
    """One Bolt connection to a server without authentication."""

    def __init__(self, host, port=7687, timeout=45):
        self.s = socket.create_connection((host, port), timeout=timeout)
        self.timeout = timeout
        self.open = False
        # Bolt 5.8, with the range of minor versions down to 5.7.
        self.s.sendall(bytes.fromhex("6060B017") + bytes([0, 1, 8, 5]) + bytes(12))
        v = self._recv(4)
        if v[3] != 5:
            raise ConnectionError(f"the server chose Bolt {v!r}")
        self._call(0x01, {"user_agent": "lpg-expected-values",
                          "bolt_agent": {"product": "lpg-expected-values/1"}})
        self._call(0x6A, {"scheme": "none"})

    def _recv(self, n):
        out = b""
        while len(out) < n:
            part = self.s.recv(n - len(out))
            if not part:
                raise ConnectionError("closed by the server")
            out += part
        return out

    def _send(self, tag, *fields):
        b = pack(Struct(tag, *fields))
        out = b"".join(struct.pack(">H", len(b[i:i + 65535])) + b[i:i + 65535]
                       for i in range(0, len(b), 65535))
        self.s.sendall(out + b"\0\0")

    def _message(self):
        out = b""
        while True:
            n = struct.unpack(">H", self._recv(2))[0]
            if n:
                out += self._recv(n)
            elif out:
                return _Reader(out).value()
            elif time.monotonic() > self.until:
                # The server sends empty chunks while it works.
                raise TimeoutError("no answer in time")

    def _call(self, tag, *fields):
        """Sends one request; its records and the metadata of its SUCCESS."""
        self.until = time.monotonic() + self.timeout
        self._send(tag, *fields)
        rows = []
        while True:
            m = self._message()
            if m.tag == 0x71:
                rows.append(m.fields[0])
            elif m.tag == 0x70:
                return rows, m.fields[0]
            else:
                f = Failure(m.fields[0] if m.fields else {"message": "ignored"})
                # RESET ends the transaction too.
                self.open = False
                self._send(0x0F)
                while self._message().tag != 0x70:
                    pass
                raise f

    def begin(self, seconds=20):
        """Opens a transaction that the server ends after `seconds`."""
        self._call(0x11, {"tx_timeout": seconds * 1000})
        self.open = True

    def commit(self):
        self._call(0x12)
        self.open = False

    def rollback(self):
        """Ends the transaction, if a failure has not ended it."""
        if self.open:
            self._call(0x13)
            self.open = False

    def run(self, text, params=None):
        """Columns, rows and the summary's metadata of one statement."""
        _, head = self._call(0x10, text, params or {}, {})
        rows, meta = self._call(0x3F, {"n": -1})
        return head.get("fields", []), rows, meta


def day(n):
    """The ISO text of the day `n` after 1970-01-01, any year."""
    try:
        return (date(1970, 1, 1) + timedelta(days=n)).isoformat()
    except OverflowError:
        # Civil from days, Howard Hinnant (public domain).
        z = n + 719468
        era = z // 146097
        doe = z - era * 146097
        yoe = (doe - doe // 1460 + doe // 36524 - doe // 146096) // 365
        doy = doe - (365 * yoe + yoe // 4 - yoe // 100)
        mp = (5 * doy + 2) // 153
        d, m = doy - (153 * mp + 2) // 5 + 1, mp + 3 if mp < 10 else mp - 9
        y = yoe + era * 400 + (m <= 2)
        return f"{'-' if y < 0 else ''}{abs(y):04}-{m:02}-{d:02}"
