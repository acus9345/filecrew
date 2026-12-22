"""Take the folder Excel saved a workbook in out of the file.

Excel writes it to xl/workbook.xml (`x15ac:absPath`, in an mc:AlternateContent
of its own), so a fixture would publish a path from the machine that made it.
Only that part changes: every other ZIP entry keeps its exact bytes, headers
included, so the file is still packed the way Excel packs one.

Usage: python strip-path.py book.xlsx [book.xlsm ...]
"""
import re
import struct
import sys
import zipfile
import zlib

PART = "xl/workbook.xml"
ABS_PATH = re.compile(rb"<mc:AlternateContent\b[^>]*>(?:(?!</mc:AlternateContent>).)*?<x15ac:absPath\b.*?</mc:AlternateContent>", re.S)


def strip(path):
    with zipfile.ZipFile(path) as z:
        info, end = z.getinfo(PART), z.start_dir
        xml = z.read(PART)
        assert info.compress_type == zipfile.ZIP_DEFLATED and not info.flag_bits & 8, "not packed as Excel does"
    new_xml, n = ABS_PATH.subn(b"", xml)
    if n == 0:
        return False
    assert b"absPath" not in new_xml
    b = bytearray(open(path, "rb").read())
    deflate = zlib.compressobj(9, zlib.DEFLATED, -15)
    data = deflate.compress(new_xml) + deflate.flush()
    sizes = struct.pack("<III", zlib.crc32(new_xml), len(data), len(new_xml))

    at = info.header_offset
    name_len, extra_len = struct.unpack_from("<HH", b, at + 26)
    start = at + 30 + name_len + extra_len
    shift = len(data) - info.compress_size

    # Central directory: this part's sizes, and the offset of all that follow it.
    p = end
    while b[p : p + 4] == b"PK\x01\x02":
        n_len, x_len, c_len = struct.unpack_from("<HHH", b, p + 28)
        offset = struct.unpack_from("<I", b, p + 42)[0]
        if offset == at:
            b[p + 16 : p + 28] = sizes
        elif offset > at:
            struct.pack_into("<I", b, p + 42, offset + shift)
        p += 46 + n_len + x_len + c_len
    assert b[p : p + 4] == b"PK\x05\x06"
    struct.pack_into("<I", b, p + 16, end + shift)

    b[at + 14 : at + 26] = sizes
    b[start : start + info.compress_size] = data
    open(path, "wb").write(b)
    return True


for f in sys.argv[1:]:
    print(f, "path removed" if strip(f) else "has no path")
