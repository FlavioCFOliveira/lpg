"""Digests of binary128 and binary256 arithmetic computed by GNU MPFR.

The independent side of `the_arithmetic_agrees_with_mpfr`
(src/types/numeric_tests/vectors.rs, rmp #564), which draws the same operands
and must reach the same digests. MPFR (LGPL-3.0-or-later) is called through
ctypes and rounds to nearest, ties to even, at 113 and 237 bits, with the
exponent range of the format and `mpfr_subnormalize`; no code of it is copied.

Run: python3 -I docs/evidence/sprint-14/mpfr_vectors.py
With an operation and a format, for example `div 128`, it prints each vector.
"""

import ctypes
import sys

N = 10_000
MASK = (1 << 64) - 1
m = ctypes.CDLL("libmpfr.so.6")
L = ctypes.c_long


class Mpfr(ctypes.Structure):
    _fields_ = [("prec", L), ("sign", ctypes.c_int), ("exp", L), ("d", ctypes.c_void_p)]


P = ctypes.POINTER(Mpfr)
S = ctypes.c_char_p
m.mpfr_get_version.restype = S
m.mpfr_init2.argtypes = [P, L]
m.mpfr_set_str.argtypes = [P, S, ctypes.c_int, ctypes.c_int]
m.mpfr_strtofr.argtypes = [P, S, ctypes.c_void_p, ctypes.c_int, ctypes.c_int]
m.mpfr_get_str.argtypes = [S, ctypes.POINTER(L), ctypes.c_int, ctypes.c_size_t, P, ctypes.c_int]
m.mpfr_get_str.restype = S
m.mpfr_sqrt.argtypes = [P, P, ctypes.c_int]
for name in ("add", "sub", "mul", "div"):
    getattr(m, "mpfr_" + name).argtypes = [P, P, P, ctypes.c_int]
for name in ("check_range", "subnormalize"):
    getattr(m, "mpfr_" + name).argtypes = [P, ctypes.c_int, ctypes.c_int]
for name in ("set_emin", "set_emax"):
    getattr(m, "mpfr_" + name).argtypes = [L]
for name in ("inf_p", "nan_p", "zero_p", "signbit"):
    getattr(m, "mpfr_" + name).argtypes = [P]


class Rng:
    """SplitMix64."""

    def __init__(self, seed):
        self.s = seed

    def next(self):
        self.s = (self.s + 0x9E3779B97F4A7C15) & MASK
        z = self.s
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK
        return z ^ (z >> 31)


class Format:
    def __init__(self, width, p, emax):
        self.width, self.p, self.emax = width, p, emax
        self.least = 2 - emax - p
        self.fields = 2 * emax + 1

    def draw(self, r, near):
        """The bits of a finite number other than zero."""
        kind = r.next()
        raw = 0
        for _ in range(4):
            raw = raw << 64 | r.next()
        fraction = raw & ((1 << (self.p - 1)) - 1)
        shape = kind >> 8 & 7
        if shape == 0:
            fraction = 0
        elif shape == 1:
            fraction = (1 << (self.p - 1)) - 1
        elif shape == 2:
            # A few leading bits: exact results and ties.
            fraction = fraction >> (self.p // 2) << (self.p // 2)
        pick = r.next()
        where = kind & 7
        if where == 0:
            field = pick % self.fields
        elif where == 1:
            field = 0
        elif where == 2:
            field = 1 + pick % 200
        elif where == 3:
            field = self.fields - 1 - pick % 4
        elif near is None:
            field = self.emax - 300 + pick % 600
        else:
            around = (near >> (self.p - 1)) % (1 << (self.width - self.p))
            field = min(max(around + pick % (2 * self.p) - self.p, 0), self.fields - 1)
        if field == 0 and fraction == 0:
            fraction = 1
        return (kind >> 63) << (self.width - 1) | field << (self.p - 1) | fraction

    def load(self, x, bits):
        negative = bits >> (self.width - 1)
        bits &= (1 << (self.width - 1)) - 1
        field, sig = bits >> (self.p - 1), bits & ((1 << (self.p - 1)) - 1)
        if field:
            sig |= 1 << (self.p - 1)
            exp = self.least + field - 1
        else:
            exp = self.least
        text = "%s0x%xp%d" % ("-" if negative else "", sig, exp)
        assert m.mpfr_set_str(x, text.encode(), 16, 0) == 0, text

    def bits(self, x):
        sign = (1 if m.mpfr_signbit(x) else 0) << (self.width - 1)
        assert not m.mpfr_nan_p(x)
        if m.mpfr_zero_p(x):
            return sign
        if m.mpfr_inf_p(x):
            return sign | self.fields << (self.p - 1)
        exp = L()
        digits = m.mpfr_get_str(None, ctypes.byref(exp), 16, 0, x, 0).decode().lstrip("-")
        sig, e = int(digits, 16), 4 * (exp.value - len(digits))
        top = e + sig.bit_length() - 1
        unit = max(top + 1 - self.p, self.least)
        shift = e - unit
        whole = sig << shift if shift >= 0 else sig >> -shift
        assert shift >= 0 or whole << -shift == sig
        field = unit - self.least + (1 if whole >> (self.p - 1) else 0)
        return sign | field << (self.p - 1) | whole & ((1 << (self.p - 1)) - 1)


def main():
    show = tuple(sys.argv[1:3])
    print("MPFR", m.mpfr_get_version().decode())
    for f in (Format(128, 113, 16383), Format(256, 237, 262143)):
        x, y, z = Mpfr(), Mpfr(), Mpfr()
        for v in (x, y, z):
            m.mpfr_init2(ctypes.byref(v), f.p)
        x, y, z = ctypes.byref(x), ctypes.byref(y), ctypes.byref(z)
        for i, op in enumerate(("add", "sub", "mul", "div", "sqrt", "parse")):
            r, digest = Rng(f.width * 100 + i), 0xCBF29CE484222325
            for _ in range(N):
                m.mpfr_set_emin(-(1 << 30))
                m.mpfr_set_emax(1 << 30)
                a = f.draw(r, None)
                if op == "parse":
                    # A text of up to 58 digits across the range.
                    digits = 0
                    for _ in range(3):
                        digits = digits << 64 | r.next()
                    digits >>= r.next() % 190
                    span = 5_100 if f.width == 128 else 79_200
                    b = "%dE%d" % (digits, r.next() % (2 * span) - span)
                    a = b
                else:
                    f.load(x, a)
                    b = None
                if op in ("add", "sub", "mul", "div"):
                    b = f.draw(r, a)
                    f.load(y, b)
                m.mpfr_set_emin(f.least + 1)
                m.mpfr_set_emax(f.emax + 1)
                if op == "parse":
                    t = m.mpfr_strtofr(z, b.encode(), None, 10, 0)
                elif op == "sqrt":
                    m.mpfr_set_emin(-(1 << 30))
                    f.load(x, a & ((1 << (f.width - 1)) - 1))
                    m.mpfr_set_emin(f.least + 1)
                    t = m.mpfr_sqrt(z, x, 0)
                else:
                    t = getattr(m, "mpfr_" + op)(z, x, y, 0)
                t = m.mpfr_check_range(z, t, 0)
                m.mpfr_subnormalize(z, t, 0)
                got = f.bits(z)
                if show == (op, str(f.width)):
                    print(a if op == "parse" else "%x" % a, "" if b in (None, a) else "%x" % b, "%x" % got)
                for byte in got.to_bytes(f.width // 8, "little"):
                    digest = (digest ^ byte) * 0x100000001B3 & MASK
            print(f.width, op, "%016x" % digest)


main()
