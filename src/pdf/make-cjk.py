"""Builds src/pdf/cjk.bin, the tables that turn the codes of a CJK font with
no /ToUnicode map into text.

    python src/pdf/make-cjk.py <cMap folder>

<cMap folder> holds Adobe's CMap resources, one folder per character
collection (Adobe-CNS1, Adobe-GB1, Adobe-Japan1, Adobe-Korea1, Adobe-KR), as
in https://github.com/adobe-type-tools/cmap-resources or the `cMap` folder of
poppler-data. They are Copyright 1990-2020 Adobe and under the BSD 3-clause
licence in LICENSE-ADOBE-CMAP, which ships with this crate.

Two kinds of table, both little-endian, the whole file zlib-compressed:

  "FCJK1"
  u8 collections, each:
      u8 len, name ("CNS1")
      u32 n, then n u16: the character for CID i (0 = none, 0xFFFF = see extras),
          each stored as the difference from the one before it (mod 65536)
      u16 extras, each: u16 cid, u32 code point       (characters outside the BMP)
  u16 encodings, each:
      u8 len, name ("ETen-B5-H")
      u8 collection index
      u8 codespace ranges, each: u8 bytes, u32 lo, u32 hi
      u32 ranges, each: u8 bytes, u32 lo, u32 hi, u32 first cid   (sorted by bytes, lo)

The CID-to-character tables come from each collection's `Adobe-*-UCS2` CMap.
The encodings are the predefined CMaps of the PDF specification that are
neither Identity nor Unicode; a `-V` CMap reads as its `-H` one (the
difference is vertical punctuation forms).
"""
import os
import re
import struct
import sys
import zlib

COLLECTIONS = ["CNS1", "GB1", "Japan1", "Korea1", "KR"]
# ISO 32000-1 table 118, without the Identity and Uni* CMaps.
ENCODINGS = {
    "GB1": ["GB-EUC-H", "GBpc-EUC-H", "GBK-EUC-H", "GBKp-EUC-H", "GBK2K-H"],
    "CNS1": ["B5pc-H", "HKscs-B5-H", "ETen-B5-H", "ETenms-B5-H", "CNS-EUC-H"],
    "Japan1": ["83pv-RKSJ-H", "90ms-RKSJ-H", "90msp-RKSJ-H", "90pv-RKSJ-H", "Add-RKSJ-H", "EUC-H", "Ext-RKSJ-H", "H"],
    "Korea1": ["KSC-EUC-H", "KSCms-UHC-H", "KSCms-UHC-HW-H", "KSCpc-EUC-H"],
}
TOKEN = re.compile(rb"<([0-9A-Fa-f\s]*)>|\[|\]|/?[^\s<>\[\]/%]+|%[^\n]*")


def parse(path, folder):
    """(codespace, ranges, bf) of one CMap file, following `usecmap`."""
    data = open(path, "rb").read()
    toks = [m for m in TOKEN.finditer(data) if not m.group(0).startswith(b"%")]
    space, ranges, bf = [], [], {}
    stack, i = [], 0
    while i < len(toks):
        t = toks[i].group(0)
        i += 1
        if t == b"usecmap":
            base = stack[-1].lstrip(b"/").decode()
            s, r, b = parse(os.path.join(folder, base), folder)
            space += s
            ranges += r
            bf.update(b)
        elif t in (b"begincodespacerange", b"begincidrange", b"begincidchar", b"beginbfchar", b"beginbfrange", b"beginnotdefrange", b"beginnotdefchar"):
            n = int(stack[-1])
            kind = t[5:]
            for _ in range(n):
                a = toks[i].group(1)
                a = re.sub(rb"\s", b"", a)
                if kind == b"codespacerange":
                    b = re.sub(rb"\s", b"", toks[i + 1].group(1))
                    space.append((len(a) // 2, int(a, 16), int(b, 16)))
                    i += 2
                elif kind == b"cidrange":
                    b = re.sub(rb"\s", b"", toks[i + 1].group(1))
                    ranges.append((len(a) // 2, int(a, 16), int(b, 16), int(toks[i + 2].group(0))))
                    i += 3
                elif kind == b"cidchar":
                    ranges.append((len(a) // 2, int(a, 16), int(a, 16), int(toks[i + 1].group(0))))
                    i += 2
                elif kind == b"bfchar":
                    bf[int(a, 16)] = bytes.fromhex(re.sub(rb"\s", b"", toks[i + 1].group(1)).decode())
                    i += 2
                elif kind == b"bfrange":
                    b = re.sub(rb"\s", b"", toks[i + 1].group(1))
                    lo, hi = int(a, 16), int(b, 16)
                    if toks[i + 2].group(0) == b"[":
                        i += 3
                        for c in range(lo, hi + 1):
                            bf[c] = bytes.fromhex(re.sub(rb"\s", b"", toks[i].group(1)).decode())
                            i += 1
                        i += 1  # ]
                    else:
                        dst = bytes.fromhex(re.sub(rb"\s", b"", toks[i + 2].group(1)).decode())
                        for c in range(lo, hi + 1):
                            last = int.from_bytes(dst[-2:], "big") + (c - lo)
                            bf[c] = dst[:-2] + (last & 0xFFFF).to_bytes(2, "big")
                        i += 3
                else:  # notdef ranges: not text
                    i += 3 if kind == b"notdefrange" else 2
        else:
            stack.append(t)
    return space, ranges, bf


def name(s):
    return struct.pack("<B", len(s)) + s.encode()


def main():
    root = sys.argv[1]
    out = bytearray(b"FCJK1")
    out += struct.pack("<B", len(COLLECTIONS))
    for coll in COLLECTIONS:
        folder = os.path.join(root, "Adobe-" + coll)
        _, _, bf = parse(os.path.join(folder, "Adobe-%s-UCS2" % coll), folder)
        n = max(bf) + 1
        table, extras, skipped = [0] * n, [], 0
        for cid, raw in bf.items():
            text = raw.decode("utf-16-be", "replace")
            # A few CIDs stand for a sequence (a base and a variation selector
            # or a combining mark); the first character is the readable part.
            cp = ord(text[0])
            if cp in (0xFFFD, 0):
                skipped += 1
            elif cp >= 0xFFFF:
                table[cid] = 0xFFFF
                extras.append((cid, cp))
            else:
                table[cid] = cp
        # Stored as the difference from the previous CID's character: runs of
        # consecutive characters become runs of 1, which pack far smaller.
        deltas = [(table[i] - (table[i - 1] if i else 0)) & 0xFFFF for i in range(n)]
        out += name(coll) + struct.pack("<I", n) + struct.pack("<%dH" % n, *deltas)
        out += struct.pack("<H", len(extras)) + b"".join(struct.pack("<HI", c, u) for c, u in sorted(extras))
        print("%-7s %6d CIDs, %4d outside the BMP, %d without a character" % (coll, n, len(extras), skipped + table.count(0) - skipped))
    encs = [(e, c) for c, es in ENCODINGS.items() for e in es]
    out += struct.pack("<H", len(encs))
    for enc, coll in encs:
        folder = os.path.join(root, "Adobe-" + coll)
        space, ranges, _ = parse(os.path.join(folder, enc), folder)
        space = sorted(set(space))
        ranges = sorted(set(ranges))
        out += name(enc) + struct.pack("<B", COLLECTIONS.index(coll))
        out += struct.pack("<B", len(space)) + b"".join(struct.pack("<BII", *s) for s in space)
        out += struct.pack("<I", len(ranges)) + b"".join(struct.pack("<BIII", *r) for r in ranges)
        print("%-15s %5d ranges, %d codespace ranges" % (enc, len(ranges), len(space)))
    packed = zlib.compress(bytes(out), 9)
    dest = os.path.join(os.path.dirname(os.path.abspath(__file__)), "cjk.bin")
    open(dest, "wb").write(packed)
    print("%s: %d bytes (%d unpacked)" % (dest, len(packed), len(out)))


main()
