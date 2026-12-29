"""仅用合成数据回归 Windows 差分块表；不运行任何安装包。"""
import base64
import gzip
import hashlib
import io
import json
import random
import struct
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "packaging"))
import artifacts as a

BLOCK = 65536
MEDIA = random.Random(15).randbytes(11 * BLOCK + 17)


def package(*records, flags=8, trailer=b""):
    # 只模拟外层长度链，载荷不是可执行程序，也不要求解压。
    stub = b"MZ" + bytes(4094)
    data = b"".join(struct.pack("<I", len(x) | 0x80000000) + x for x in records)
    header = struct.pack("<I16sII", flags, b"\xef\xbe\xad\xdeNullsoftInst", 120, 28 + len(data) + 4)
    return stub + header + data + bytes(4) + trailer


def checksum(data):
    return base64.b64encode(hashlib.sha256(data).digest()).decode("ascii")


def legacy(data):
    chunks = [data[i:i+BLOCK] for i in range(0, len(data), BLOCK)]
    file = dict(name="file", offset=0, sizes=list(map(len, chunks)), checksums=list(map(checksum, chunks)))
    return json.dumps(dict(version="native-sha256-64k-v1", files=[file]), separators=(",", ":")).encode()


class BlockmapTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.setup = self.root / "安装包.bin"
        self.table = self.root / "旧表.gz"

    def encode(self, data, **kwargs):
        self.setup.write_bytes(data)
        raw = a.blockmap(self.setup, **kwargs)
        table = json.loads(raw)
        self.assertEqual(table["version"], "native-sha256-64k-v1")
        self.assertEqual(len(table["files"]), 1)
        file = table["files"][0]
        self.assertEqual((file["offset"], file["name"]), (0, "file"))
        self.assertEqual(len(file["sizes"]), len(file["checksums"]))
        pos = 0
        for size, key in zip(file["sizes"], file["checksums"]):
            self.assertTrue(0 < size <= BLOCK)
            self.assertEqual(key, checksum(data[pos:pos+size]))
            pos += size
        self.assertEqual(pos, len(data))
        return raw

    def anchors(self, old):
        self.setup.write_bytes(old)
        self.table.write_bytes(gzip.compress(legacy(old)))
        return a.legacy_anchors(self.setup, self.table)

    @staticmethod
    def entries(raw):
        file = json.loads(raw)["files"][0]
        return zip(file["sizes"], file["checksums"])

    def matches(self, old, new):
        known = set(self.entries(old))
        return sum(size for size, key in self.entries(new) if (size, key) in known)

    def test_legacy_grid_migration(self):
        old = package(b"old" * 400, MEDIA, b"a")
        new = package(b"new" * 2345, MEDIA, b"b")
        anchors = self.anchors(old)
        self.assertEqual(self.matches(legacy(old), legacy(new)), 0)
        self.assertEqual(self.encode(old, anchors=anchors), legacy(old))
        current = self.encode(new, anchors=anchors)
        copied = self.matches(legacy(old), current)
        self.assertGreaterEqual(copied, 10 * BLOCK)
        self.assertLess((len(new) - copied) * 10, len(new) * 9)
        keys = set(self.entries(legacy(old)))
        remote = [pair not in keys for pair in self.entries(current)]
        self.assertEqual(sum(missing and not prev for prev, missing in zip([False]+remote, remote)), 2)
        self.assertEqual(current, self.encode(new, anchors=anchors))

    def test_new_payload_stays_aligned_across_unrelated_changes(self):
        second = random.Random(42).randbytes(7 * BLOCK)
        old = self.encode(package(b"a", MEDIA, b"1", second))
        new = self.encode(package(b"b" * 13671, MEDIA, b"2" * 318, second, trailer=b"tail"))
        self.assertGreaterEqual(self.matches(old, new), 18 * BLOCK)

    def test_grid_extremes_and_minimum_payload(self):
        for shift in (0, 1, BLOCK - 1):
            with self.subTest(shift=shift):
                lead = bytes(BLOCK - 4096 - 28 - 8 + shift)
                old = package(lead, MEDIA[:2*BLOCK])
                anchors = self.anchors(old)
                self.assertEqual(self.encode(old, anchors=anchors), legacy(old))

    def test_size_boundaries_and_short_last_block(self):
        for n in (1, BLOCK-1, BLOCK, BLOCK+1):
            self.assertEqual(self.encode(MEDIA[:n]), legacy(MEDIA[:n]))
        for n in (2*BLOCK-1, 2*BLOCK, 2*BLOCK+1):
            data = package(b"h", MEDIA[:n])
            self.assertEqual(self.encode(data) == legacy(data), n < 2*BLOCK)
        with self.assertRaises(ValueError):
            self.encode(b"")

    def test_header_across_scan_windows(self):
        stream = package(b"h", MEDIA)
        for prefix in (BLOCK-7, BLOCK, BLOCK+1, 3*BLOCK-2):
            data = b"MZ" + bytes(prefix - 2) + stream[4096:]
            self.assertEqual(a.nsis_payloads(io.BytesIO(data), len(data)), [data.index(MEDIA)])

    def test_wrong_block_digest_ignores_marker(self):
        old = package(b"a", MEDIA)
        anchors = self.anchors(old)
        for item in anchors.values():
            item["sha256"] = "0" * 64
        self.assertEqual(self.encode(old, anchors=anchors), self.encode(old, anchors={}))

    def test_incomplete_or_unknown_layout_reverts_whole_file(self):
        good = package(b"h", MEDIA, b"tail")
        for invalid in (MEDIA, good[:-1], package(MEDIA, flags=4), package(b"h", MEDIA, b""),
                        package(MEDIA, flags=12), package(b"short"), package(b"h", MEDIA, *([b"x"]*1024)),
                        good[:-12] + struct.pack("<I", 0xffffffff) + good[-8:]):
            with self.subTest(length=len(invalid)):
                self.assertEqual(self.encode(invalid), legacy(invalid))

    def test_legacy_extraction_refuses_unverified_or_segmented_map(self):
        data = package(b"h", MEDIA)
        split = self.encode(data, anchors={})
        for invalid in (gzip.compress(legacy(data[:-1])), gzip.compress(split), b"broken"):
            self.table.write_bytes(invalid)
            with self.assertRaises((ValueError, gzip.BadGzipFile)):
                a.legacy_anchors(self.setup, self.table)

    def test_reference_is_strict_and_round_trips(self):
        anchors = self.anchors(package(b"h", MEDIA))
        with patch.object(a, "ANCHORS", self.table):
            self.table.write_text(json.dumps(anchors), encoding="ascii")
            self.assertEqual(a.read_anchors(), anchors)
            for invalid in (b"{}", b"null", b"[]", b"[", b'{"x":[]}', b"x" * 65537):
                self.table.write_bytes(invalid)
                with self.assertRaises(ValueError):
                    a.read_anchors()


if __name__ == "__main__":
    unittest.main()
