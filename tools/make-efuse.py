#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
#
# SPDX-License-Identifier: Apache-2.0

#
# Generate an eFuse blob for esp-emu's --efuse with a chosen silicon revision.
#
# Usage:
#   ./tools/make-efuse.py --chip esp32c3 --chip-rev 1.1 -o c3_rev1p1.efuse
#   ./tools/make-efuse.py --chip esp32 --chip-rev 3.0 -o esp32.efuse
#   esp-emu --chip esp32c3 --firmware merged_flash.bin --efuse c3_rev1p1.efuse
#
# --chip-rev takes either MAJOR.MINOR (1.1) or ESP-IDF's integer form (101, as
# in CONFIG_ESP32C3_REV_MIN_101).
#
# ESP-IDF derives the revision as efuse_hal_chip_revision() =
# major * 100 + minor, reading the two halves through the per-chip
# efuse_ll_get_chip_wafer_version_{major,minor}() accessors. CHIPS below
# mirrors those bit positions from components/efuse/<chip>/esp_efuse_table.csv;
# The inject_bits entries mirror the default wafer bits the emulator injects
# per chip, so the script rejects any revision the emulator would override
# rather than emitting a blob that boots as something else.

import argparse
import struct
import sys

# Field chunks are (block, bit-offset-within-block, width), least-significant
# chunk first: C3 splits WAFER_VERSION_MINOR into LO+HI, P4 splits MAJOR.
#   minor / major: the fields ESP-IDF's efuse_ll accessors read.
#   calib:         (block, bit, width, value) — the chip's BLK_VERSION default,
#                  matching EFUSE_CONFIG.calib_version_default. A blob replaces
#                  esp-emu's defaults wholesale, so without this the bootloader
#                  reports "efuse block revision: v0.0" and ADC calibration
#                  stops matching a real devkit.
#   inject_bits:   BLK1 (word, bits) pairs esp-emu ORs in when MAJOR and MINOR
#                  both read zero (Efuse::chip_revision() == 0).
#   max_rev:       <chip>_REV_MAX_FULL from IDF's Kconfig.hw_support. Above it
#                  the 2nd-stage bootloader rejects every image, so a request
#                  that high is almost certainly a typo.
CHIPS = {
    "esp32c3": {
        "max_rev": 199,
        "minor": [(1, 114, 3), (1, 183, 1)],
        "major": [(1, 184, 2)],
        "calib": (2, 128, 2, 1),  # BLK_VERSION_MAJOR = 1
        "inject_bits": [(3, 3 << 18)],
    },
    "esp32c5": {
        "max_rev": 199,
        "minor": [(1, 64, 4)],
        "major": [(1, 68, 2)],
        "calib": (1, 72, 3, 1),  # BLK_VERSION_MINOR = 1
        "inject_bits": [(2, 1 << 4)],
    },
    "esp32c6": {
        "max_rev": 99,
        "minor": [(1, 114, 4)],
        "major": [(1, 118, 2)],
        "calib": (1, 123, 3, 1),
        "inject_bits": [(3, 3 << 18)],
    },
    "esp32h2": {
        "max_rev": 199,
        "minor": [(1, 114, 3)],
        "major": [(1, 117, 2)],
        "calib": (2, 130, 3, 2),  # BLK_VERSION_MINOR = 2: H2's ADC calibration needs v0.2
        "inject_bits": [(3, 2 << 18)],
    },
    "esp32p4": {
        "max_rev": 399,
        "minor": [(1, 64, 4)],
        "major": [(1, 68, 2), (1, 87, 1)],
        "calib": None,
        "inject_bits": [(2, (1 << 0) | (3 << 4))],
    },
    "esp32s3": {
        "max_rev": 99,
        "minor": [(1, 114, 3), (1, 183, 1)],
        "major": [(1, 184, 2)],
        "calib": (2, 128, 2, 1),  # BLK_VERSION_MAJOR = 1
        "inject_bits": [],
    },
    "esp32s31": {
        "max_rev": 99,
        "minor": [(1, 114, 4)],
        "major": [(1, 118, 2)],
        "calib": None,
        "inject_bits": [],
    },
}

# File word index of each block, per the QEMU-compatible layout esp-emu reads
# (Efuse::load_from_binary): BLK0 6 words, BLK1 6, BLK2 8, BLK3 8, keys, BLK10.
BLK_WORD_BASE = {0: 0, 1: 6, 2: 12, 3: 20}
NWORDS = 84  # 336 bytes


def put(words, chunks, value):
    """Scatter `value` across `chunks`, least-significant chunk first."""
    for blk, bit, width in chunks:
        if bit % 32 + width > 32:
            raise AssertionError(f"field at BLK{blk} bit {bit} straddles a word")
        words[BLK_WORD_BASE[blk] + bit // 32] |= (value & ((1 << width) - 1)) << (bit % 32)
        value >>= width
    if value:
        raise ValueError("value too wide for the field")


def get(words, chunks):
    """Reassemble a value scattered across `chunks`."""
    value, shift = 0, 0
    for blk, bit, width in chunks:
        field = (words[BLK_WORD_BASE[blk] + bit // 32] >> (bit % 32)) & ((1 << width) - 1)
        value |= field << shift
        shift += width
    return value


def parse_rev(text):
    if "." in text:
        major, minor = (int(x) for x in text.split(".", 1))
    else:
        major, minor = divmod(int(text), 100)
    return major, minor


def reachable(chip, major):
    """Minor values for `major` that survive esp-emu's default injection."""
    spec = CHIPS[chip]
    out = []
    for minor in range(1 << sum(w for _, _, w in spec["minor"])):
        probe = [0] * NWORDS
        put(probe, spec["minor"], minor)
        put(probe, spec["major"], major)
        if effective(chip, probe) == (major, minor):
            out.append(minor)
    return out


def effective(chip, words):
    """The (major, minor) esp-emu will report for this blob, after injection."""
    spec = CHIPS[chip]
    words = list(words)
    if get(words, spec["major"]) == 0 and get(words, spec["minor"]) == 0:
        for w, bits in spec["inject_bits"]:
            words[BLK_WORD_BASE[1] + w] |= bits
    return get(words, spec["major"]), get(words, spec["minor"])


def mac_crc8(mac):
    """esp_rom_efuse_mac_address_crc8: reflected polynomial 0x8C."""
    crc = 0
    for byte in mac:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ 0x8C if crc & 1 else crc >> 1
    return crc


def esp32_image(major, minor, mac):
    """ESP32's file: BLK0's seven words, then BLK1-3 (124 bytes, as QEMU's).

    efuse_ll combines CHIP_VER_REV1 (word 3 bit 15), CHIP_VER_REV2 (word 5
    bit 20) and bit 31 of APB_CTRL_DATE, which esp-emu's ESP32 always sets:
    both fuses make v3, neither makes v0. WAFER_VERSION_MINOR is word 5
    bits 24-25. CK8M_FREQ (word 4) is what the ROM tells the crystal by,
    and ADC_VREF above it (bits 8-12, sign-magnitude) is minus zero: the
    nominal 1100 mV, burned as far as adc_cali can tell.
    """
    if major not in (0, 3) or not 0 <= minor <= 3:
        raise ValueError
    blk0 = [0] * 7
    blk0[1] = int.from_bytes(mac[2:6], "big")
    blk0[2] = mac_crc8(mac) << 16 | int.from_bytes(mac[0:2], "big")
    blk0[4] = 53 | 0b10000 << 8
    blk0[5] = minor << 24
    if major == 3:
        blk0[3] |= 1 << 15
        blk0[5] |= 1 << 20
    return struct.pack("<7I", *blk0) + bytes(3 * 32)


def parse_mac(text):
    """argparse type: six colon-separated hex bytes."""
    try:
        mac = bytes(int(b, 16) for b in text.split(":"))
    except ValueError:
        mac = b""
    if len(mac) != 6:
        raise argparse.ArgumentTypeError("a MAC is 6 colon-separated hex bytes")
    return mac


def blank_words(chip, mac, calib=True):
    """A blank chip's file as words: the factory MAC and the calibration default.

    MAC_FACTORY is read back in reverse byte order, so BLK1 word 0 holds
    mac[2..5] and word 1 mac[0..1]. A blob supplies the whole eFuse image, so
    skipping this would boot the firmware with MAC 00:00:00:00:00:00.
    """
    words = [0] * NWORDS
    words[BLK_WORD_BASE[1] + 0] = int.from_bytes(mac[2:6], "big")
    words[BLK_WORD_BASE[1] + 1] = int.from_bytes(mac[0:2], "big")
    if CHIPS[chip]["calib"] and calib:
        blk, bit, width, val = CHIPS[chip]["calib"]
        put(words, [(blk, bit, width)], val)
    return words


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--chip", required=True, choices=sorted([*CHIPS, "esp32"]))
    p.add_argument("--chip-rev", required=True, metavar="MAJOR.MINOR",
                   help="silicon revision, e.g. 1.1 or IDF's integer form 101")
    p.add_argument("--mac", default="24:0A:C4:00:00:01", type=parse_mac,
                   help="factory MAC (default: esp-emu's own default)")
    p.add_argument("--no-calib", action="store_true",
                   help="leave BLK_VERSION at v0.0 instead of the chip default")
    p.add_argument("-o", "--output", required=True)
    a = p.parse_args()

    major, minor = parse_rev(a.chip_rev)
    if a.chip == "esp32":
        try:
            image = esp32_image(major, minor, a.mac)
        except ValueError:
            p.error("esp-emu's ESP32 is v3.0-v3.3, or v0.0-v0.3 with both version fuses blank")
        with open(a.output, "wb") as f:
            f.write(image)
        print(f"{a.output}: esp32 rev v{major}.{minor}, MAC {a.mac.hex(':').upper()}")
        return 0

    spec = CHIPS[a.chip]
    words = blank_words(a.chip, a.mac, calib=not a.no_calib)

    try:
        put(words, spec["minor"], minor)
        put(words, spec["major"], major)
    except ValueError:
        p.error(f"v{major}.{minor} does not fit {a.chip}'s wafer-version fields")

    # esp-emu re-injects its default wafer bits when every masked wafer field
    # reads zero, so a blob asking for v0.0 comes back as the chip default.
    # Refuse rather than emit a blob that boots as some other revision.
    got = effective(a.chip, words)
    if got != (major, minor):
        alts = reachable(a.chip, major)
        print(f"error: esp-emu would report v{got[0]}.{got[1]}, not v{major}.{minor}.\n"
              f"  Its default wafer bits are re-injected when every wafer field reads zero.\n"
              f"  Reachable minors for major {major}: "
              f"{', '.join(str(m) for m in alts) if alts else '(none)'}",
              file=sys.stderr)
        return 1

    if major * 100 + minor > spec["max_rev"]:
        ceiling = divmod(spec["max_rev"], 100)
        print(f"warning: ESP-IDF supports {a.chip} only up to v{ceiling[0]}.{ceiling[1]} "
              f"(<chip>_REV_MAX_FULL); the bootloader will reject every image "
              f"on a v{major}.{minor} part.", file=sys.stderr)

    with open(a.output, "wb") as f:
        f.write(b"".join(struct.pack("<I", w) for w in words))
    print(f"{a.output}: {a.chip} rev v{major}.{minor}, MAC {a.mac.hex(':').upper()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
