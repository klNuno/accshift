#!/usr/bin/env python3
"""Pack the onboarding WebM VP9 clips into compact raw-frame containers.

Usage:
    python scripts/pack-onboarding-clips.py <input.webm> <output.vp9>

Container layout (all integers little-endian):
    [0..4]   magic: b"VP9C"
    [4..6]   width: u16
    [6..8]   height: u16
    [8..10]  frame_count: u16
    Repeated frame_count times:
        duration_ms: u16
        frame_len: u32
        payload: [u8; frame_len]
"""

import struct
import sys


def read_vint(data: bytes, pos: int, is_id: bool = False):
    b = data[pos]
    mask = 0x80
    length = 1
    while length <= 8 and (b & mask) == 0:
        mask >>= 1
        length += 1
    if length > 8 or pos + length > len(data):
        raise ValueError(f"invalid EBML vint at {pos}")
    val = b if is_id else (b & (mask - 1))
    for i in range(1, length):
        val = (val << 8) | data[pos + i]
    unknown = (not is_id) and (val == (1 << (7 * length)) - 1)
    return val, pos + length, unknown


def read_uint(data: bytes, start: int, end: int) -> int:
    val = 0
    for b in data[start:end]:
        val = (val << 8) | b
    return val


def parse_webm(data: bytes):
    containers = {
        0x18538067,  # Segment
        0x1549A966,  # Info
        0x1654AE6B,  # Tracks
        0xAE,        # TrackEntry
        0xE0,        # Video
        0x1F43B675,  # Cluster
        0xA0,        # BlockGroup
    }
    timecode_scale = 1_000_000
    duration_raw = None
    width = 0
    height = 0
    cluster_tc = 0
    packets = []

    def walk(start: int, end: int):
        nonlocal timecode_scale, duration_raw, width, height, cluster_tc
        pos = start
        while pos < end:
            eid, pos, _ = read_vint(data, pos, True)
            size, pos, unk = read_vint(data, pos, False)
            elem_end = end if (unk or pos + size > end) else (pos + size)
            if eid in containers:
                if eid == 0xA0:
                    block = None
                    p2 = pos
                    while p2 < elem_end:
                        id2, p2, _ = read_vint(data, p2, True)
                        sz2, p2, _ = read_vint(data, p2, False)
                        if id2 == 0xA1:
                            block = data[p2 : p2 + sz2]
                        p2 += sz2
                    if block is not None:
                        _, bp, _ = read_vint(block, 0, False)
                        rel_tc = struct.unpack_from(">h", block, bp)[0]
                        packets.append((cluster_tc + rel_tc, block[bp + 3 :]))
                else:
                    walk(pos, elem_end)
            elif eid == 0x2AD7B1:
                timecode_scale = read_uint(data, pos, elem_end)
            elif eid == 0x4489:
                if elem_end - pos == 4:
                    duration_raw = struct.unpack_from(">f", data, pos)[0]
                elif elem_end - pos == 8:
                    duration_raw = struct.unpack_from(">d", data, pos)[0]
            elif eid == 0xB0:
                width = read_uint(data, pos, elem_end)
            elif eid == 0xBA:
                height = read_uint(data, pos, elem_end)
            elif eid == 0xE7:
                cluster_tc = read_uint(data, pos, elem_end)
            elif eid == 0xA3:
                blk = data[pos:elem_end]
                _, bp, _ = read_vint(blk, 0, False)
                rel_tc = struct.unpack_from(">h", blk, bp)[0]
                packets.append((cluster_tc + rel_tc, blk[bp + 3 :]))
            pos = elem_end

    walk(0, len(data))
    if not packets or width == 0 or height == 0:
        raise ValueError("WebM missing video dimensions or frames")

    tcs_ms = [round(tc * timecode_scale / 1_000_000) for tc, _ in packets]
    durations = [tcs_ms[i + 1] - tcs_ms[i] for i in range(len(tcs_ms) - 1)]
    if duration_raw is not None:
        total_ms = round(duration_raw * timecode_scale / 1_000_000)
        last_dur = total_ms - tcs_ms[-1]
    else:
        last_dur = durations[-1] if durations else 1
    durations.append(max(last_dur, 1))
    return width, height, [(d, p) for d, (_, p) in zip(durations, packets)]


def pack_clip(src: str, dst: str):
    with open(src, "rb") as f:
        data = f.read()
    width, height, frames = parse_webm(data)
    out = bytearray()
    out.extend(struct.pack("<4sHHH", b"VP9C", width, height, len(frames)))
    for dur, payload in frames:
        if not (1 <= dur <= 0xFFFF):
            raise ValueError(f"duration out of range: {dur}")
        out.extend(struct.pack("<HI", dur, len(payload)))
        out.extend(payload)
    with open(dst, "wb") as f:
        f.write(out)
    total_ms = sum(d for d, _ in frames)
    print(f"{dst}: {width}x{height}, {len(frames)} frames, {total_ms} ms, {len(out)} bytes")


def main():
    if len(sys.argv) != 3:
        print("usage: pack-onboarding-clips.py <input.webm> <output.vp9>", file=sys.stderr)
        sys.exit(2)
    pack_clip(sys.argv[1], sys.argv[2])


if __name__ == "__main__":
    main()
