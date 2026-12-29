# SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
#
# SPDX-License-Identifier: Apache-2.0

import struct
import sys

from .. import wire
from ..device import Device


def string(text):
    raw = text.encode("utf-16-le")
    return bytes([2 + len(raw), 3]) + raw


def device_descriptor(vid, pid, dev_class=0, mps0=64):
    return struct.pack("<BBHBBBBHHHBBBB", 18, 1, 0x0200, dev_class, 0, 0, mps0, vid, pid, 0x0100, 1, 2, 3, 1)


def configuration(*parts, interfaces):
    body = b"".join(parts)
    return struct.pack("<BBHBBBBB", 9, 2, 9 + len(body), interfaces, 1, 0, 0x80, 50) + body


def interface(number, endpoints, cls, sub=0, proto=0):
    return bytes([9, 4, number, 0, endpoints, cls, sub, proto, 0])


def endpoint(address, kind, mps, interval=0):
    return struct.pack("<BBBBHB", 7, 5, address, kind, mps, interval)


BULK, INTERRUPT = 2, 3


class Gadget:
    """What a device is above its standard requests: its descriptors, its
    class requests and its endpoints. A new kind of device is a subclass
    with a `kind`."""

    kind = None
    kinds = {}
    vid, pid = 0x303A, 0x4000
    strings = ("ESP-EMU", "Co-simulated USB device", "000001")

    def __init_subclass__(cls, **kw):
        super().__init_subclass__(**kw)
        if cls.__dict__.get("kind"):
            Gadget.kinds[cls.kind] = cls

    def __init__(self, dev):
        self.dev = dev              # the UsbDevice: `dev.args`, `dev.now`

    def device(self):
        return device_descriptor(self.vid, self.pid)

    def config(self, high_speed):
        """The configuration descriptor, whole."""
        raise NotImplementedError

    def descriptor(self, kind, index, target):
        """A class descriptor asked with GET_DESCRIPTOR, else None."""

    def control(self, request_type, request, value, index, data):
        """A class or vendor request: the bytes a device-to-host one
        answers (b"" for one with no data), or None to STALL it. `data` is
        what a host-to-device one carried."""

    def configured(self):
        """SET_CONFIGURATION was taken."""

    def out(self, ep, data):
        """Bytes the host sent to OUT endpoint `ep`."""

    def poll_in(self, ep, length):
        """What IN endpoint address `ep` sends now, at most `length`, or
        None while it has nothing."""

    def done(self):
        """Whether a bounded job has finished."""
        return False


class CdcAcm(Gadget):
    """A serial port: prints what the firmware writes, sends --send TEXT
    once the port is opened, echoes with --echo."""

    kind = "cdc-acm"
    pid = 0x4001

    def __init__(self, dev):
        super().__init__(dev)
        self.line_coding = struct.pack("<IBBB", 115200, 0, 0, 8)
        self.tx = bytearray()
        self.received = 0
        self.opened = False
        self.owes_zlp = False
        self.mps = 64

    def device(self):
        return device_descriptor(self.vid, self.pid, dev_class=2)

    def config(self, high_speed):
        mps = self.mps = 512 if high_speed else 64
        return configuration(
            interface(0, 1, 2, 2, 1),
            bytes([5, 0x24, 0, 0x10, 0x01]),            # header, CDC 1.10
            bytes([5, 0x24, 1, 0, 1]),                  # call management: data interface 1
            bytes([4, 0x24, 2, 0x02]),                  # ACM: line coding and control lines
            bytes([5, 0x24, 6, 0, 1]),                  # union: 0 controls 1
            endpoint(0x81, INTERRUPT, 8, 16),
            interface(1, 2, 0x0A),
            endpoint(0x02, BULK, mps),
            endpoint(0x82, BULK, mps),
            interfaces=2)

    def control(self, request_type, request, value, index, data):
        if request_type == 0x21 and request == 0x20:    # SET_LINE_CODING
            self.line_coding = bytes(data[:7]).ljust(7, b"\0")
            baud, _, _, bits = struct.unpack("<IBBB", self.line_coding)
            print(f"usb: line coding {baud} baud, {bits} data bits", flush=True)
            return b""
        if request_type == 0xA1 and request == 0x21:    # GET_LINE_CODING
            return self.line_coding
        if request_type == 0x21 and request == 0x22:    # SET_CONTROL_LINE_STATE
            print(f"usb: DTR {value & 1}, RTS {(value >> 1) & 1}", flush=True)
            if value & 1 and not self.opened:
                self.opened = True
                self.tx += self.dev.args.send.encode().decode("unicode_escape").encode("latin-1")
            return b""
        if request_type == 0x21 and request == 0x23:    # SEND_BREAK
            return b""
        return None

    def out(self, ep, data):
        self.received += len(data)
        sys.stdout.write(data.decode("utf-8", "replace"))
        sys.stdout.flush()
        if self.dev.args.echo:
            self.tx += data

    def poll_in(self, ep, length):
        if ep != 0x82:
            return None
        if not self.tx:
            # A run of whole packets ends with an empty one.
            zlp, self.owes_zlp = self.owes_zlp, False
            return b"" if zlp else None
        data = bytes(self.tx[:length])
        del self.tx[:length]
        self.owes_zlp = len(data) % self.mps == 0 and len(data) < length
        return data

    def done(self):
        return self.dev.args.bytes and self.received >= self.dev.args.bytes


# A boot keyboard's report descriptor (HID 1.11, appendix B.1).
KEYBOARD_REPORT = bytes.fromhex(
    "05010906a101050719e029e71500250175019508810295017508810195057501"
    "050819012905910295017503910195067508150025650507190029658100c0")

KEYCODES = {**{chr(ord("a") + i): (4 + i, 0) for i in range(26)},
            **{chr(ord("A") + i): (4 + i, 2) for i in range(26)},
            **{c: (30 + i, 0) for i, c in enumerate("1234567890")},
            "\n": (40, 0), " ": (44, 0), "-": (45, 0), ".": (55, 0), ",": (54, 0)}


class HidKeyboard(Gadget):
    """A boot keyboard that types --type TEXT, a key every --key-ms."""

    kind = "hid-keyboard"
    pid = 0x4002

    def __init__(self, dev):
        super().__init__(dev)
        self.reports = []
        self.next_at = None

    def config(self, high_speed):
        hid = struct.pack("<BBHBBBH", 9, 0x21, 0x0111, 0, 1, 0x22, len(KEYBOARD_REPORT))
        return configuration(interface(0, 1, 3, 1, 1), hid, endpoint(0x81, INTERRUPT, 8, 10), interfaces=1)

    def descriptor(self, kind, index, target):
        if kind == 0x22:
            return KEYBOARD_REPORT
        if kind == 0x21:
            return self.config(False)[18:27]
        return None

    def control(self, request_type, request, value, index, data):
        if request_type == 0x21 and request in (0x09, 0x0A, 0x0B):   # SET_REPORT, SET_IDLE, SET_PROTOCOL
            return b""
        if request_type == 0xA1 and request == 0x01:                 # GET_REPORT
            return bytes(8)
        return None

    def configured(self):
        text = self.dev.args.type.encode().decode("unicode_escape")
        for c in text:
            if c not in KEYCODES:
                sys.exit(f"usb-device: no key for {c!r}")
            code, mods = KEYCODES[c]
            self.reports += [bytes([mods, 0, code, 0, 0, 0, 0, 0]), bytes(8)]
        # A host needs a moment to open the device and start polling.
        self.next_at = self.dev.now + 500_000_000

    def poll_in(self, ep, length):
        if ep != 0x81 or not self.reports or self.dev.now < self.next_at:
            return None
        self.next_at = self.dev.now + self.dev.args.key_ms * 500_000
        return self.reports.pop(0)

    def done(self):
        return self.next_at is not None and not self.reports


class Msc(Gadget):
    """A mass-storage disk over --image FILE: Bulk-Only Transport, SCSI."""

    kind = "msc"
    pid = 0x4002
    strings = ("ESP-EMU", "Co-simulated disk", "0123456789AB")
    BLOCK = 512

    def __init__(self, dev):
        super().__init__(dev)
        args = dev.args
        if not args.image:
            sys.exit("usb-device: --kind msc needs --image FILE")
        self.file = open(args.image, "rb" if args.ro else "r+b")
        self.file.seek(0, 2)
        self.blocks = self.file.tell() // self.BLOCK
        self.sense = (0, 0)
        self.send = bytearray()     # the data stage, then the status wrapper
        self.write = None           # (lba, bytes) of a WRITE(10) under way
        self.owed = 0               # data-out bytes the host still sends
        self.got = bytearray()
        self.csw = b""

    def config(self, high_speed):
        mps = 512 if high_speed else 64
        return configuration(interface(0, 2, 8, 6, 0x50), endpoint(0x01, BULK, mps), endpoint(0x81, BULK, mps),
                             interfaces=1)

    def control(self, request_type, request, value, index, data):
        if request_type == 0xA1 and request == 0xFE:    # GET MAX LUN
            return b"\0"
        if request_type == 0x21 and request == 0xFF:    # Bulk-Only Mass Storage Reset
            self.send.clear()
            self.owed = 0
            return b""
        return None

    def scsi(self, cb):
        """A command's data-in bytes, ("write", lba, count), or None when
        it has no data; a failure sets the sense and returns False."""
        op = cb[0]
        last = max(self.blocks - 1, 0)
        if op in (0x00, 0x1B, 0x1E, 0x2F, 0x35):        # TEST UNIT READY and the like
            return None
        if op == 0x03:                                  # REQUEST SENSE
            key, asc = self.sense
            self.sense = (0, 0)
            return bytes([0x70, 0, key, 0, 0, 0, 0, 10, 0, 0, 0, 0, asc, 0, 0, 0, 0, 0])
        if op == 0x12:                                  # INQUIRY
            return bytes([0, 0, 4, 2, 31, 0, 0, 0]) + b"ESP-EMU Co-sim disk     1.0 "
        if op == 0x1A:                                  # MODE SENSE(6)
            return bytes([3, 0, 0x80 if self.dev.args.ro else 0, 0])
        if op == 0x5A:                                  # MODE SENSE(10)
            return bytes([0, 6, 0, 0x80 if self.dev.args.ro else 0, 0, 0, 0, 0])
        if op == 0x25:                                  # READ CAPACITY(10)
            return struct.pack(">II", last, self.BLOCK)
        if op in (0x28, 0x2A):                          # READ(10), WRITE(10)
            lba, count = struct.unpack(">IxH", cb[2:9])
            if lba + count > self.blocks:
                self.sense = (0x05, 0x21)
                return False
            if op == 0x28:
                self.file.seek(lba * self.BLOCK)
                return self.file.read(count * self.BLOCK)
            if self.dev.args.ro:
                self.sense = (0x07, 0x27)
                return False
            return ("write", lba, count)
        self.sense = (0x05, 0x20)
        return False

    def status(self, tag, residue, failed):
        self.csw = struct.pack("<IIIB", 0x53425355, tag, residue, int(failed))

    def out(self, ep, data):
        if self.owed:                                   # the data-out stage
            self.got += data
            self.owed -= min(len(data), self.owed)
            if not self.owed:
                if self.write:
                    lba, length = self.write
                    self.file.seek(lba * self.BLOCK)
                    self.file.write(self.got[:length])
                    self.file.flush()
                self.send += self.csw
            return
        if len(data) != 31 or data[:4] != b"USBC":
            return
        tag, length, flags, _, cb_len = struct.unpack("<IIBBB", data[4:15])
        result = self.scsi(data[15:15 + 16])
        failed = result is False
        self.write, self.got = None, bytearray()
        if isinstance(result, tuple) and not flags & 0x80 and length:
            moved = min(result[2] * self.BLOCK, length)
            self.write = (result[1], moved)
            self.status(tag, length - moved, failed)
            self.owed = length
        elif isinstance(result, bytes) and flags & 0x80 and length:
            moved = min(len(result), length)
            self.status(tag, length - moved, failed)
            self.send += result[:moved].ljust(length, b"\0") + self.csw
        elif length and flags & 0x80:                   # nothing to send: zeros
            self.status(tag, length, failed)
            self.send += bytes(length) + self.csw
        elif length:                                    # nothing to take: heard out
            self.status(tag, length, failed)
            self.owed = length
        else:
            self.status(tag, 0, failed)
            self.send += self.csw

    def poll_in(self, ep, length):
        if ep != 0x81 or not self.send:
            return None
        # The data stage and the status wrapper are transfers of their own.
        n = min(length, len(self.send) - len(self.csw)) or min(length, len(self.send))
        data = bytes(self.send[:n])
        del self.send[:n]
        return data


class UsbDevice(Device):
    """A USB device plugged into a port the firmware runs as a USB host: a serial port, a keyboard or a disk.

    For firmware built on ESP-IDF's USB Host Library. The device is in the
    port from the moment this connects until it leaves; the firmware powers
    the port, resets it and enumerates the device, and every transfer it
    runs is answered here.

      cdc-acm        prints what the firmware writes; --send TEXT is sent
                     when the firmware opens the port (DTR), --echo sends
                     back what it writes
      hid-keyboard   types --type TEXT as a boot keyboard
      msc            a mass-storage disk over --image FILE, which writes
                     change unless --ro

        esp-emu --chip esp32p4 --firmware cdc_acm_host.bin --cosim-tcp 127.0.0.1:5590 &
        python3 tools/cosim-tcp.py 5590 usb-device --kind cdc-acm --echo

    Another device is a `Gadget` subclass in this file: its descriptors, its
    class requests and what its endpoints send and take.

    It leaves once its bounded job is done (--bytes N bytes received; all of
    --type typed), or never if there is none.
    """

    name = "usb-device"

    @staticmethod
    def arguments(ap):
        ap.add_argument("--port", type=int, default=0, help="the chip's USB-OTG port (default %(default)s)")
        ap.add_argument("--kind", choices=sorted(Gadget.kinds), default="cdc-acm", help="default %(default)s")
        ap.add_argument("--speed", choices=["full", "high"], default="full", help="default %(default)s")
        ap.add_argument("--vid", type=lambda s: int(s, 0), help="idVendor, in place of the kind's own")
        ap.add_argument("--pid", type=lambda s: int(s, 0), help="idProduct, in place of the kind's own")
        ap.add_argument("--send", default="", metavar="TEXT", help="cdc-acm: send TEXT when the port is opened")
        ap.add_argument("--echo", action="store_true", help="cdc-acm: send back what the firmware writes")
        ap.add_argument("--bytes", type=int, default=0, help="cdc-acm: leave after this many bytes received")
        ap.add_argument("--type", default="", metavar="TEXT", help="hid-keyboard: the keys to type")
        ap.add_argument("--image", metavar="FILE", help="msc: the disk image, 512-byte blocks")
        ap.add_argument("--ro", action="store_true", help="msc: write-protect the disk")
        ap.add_argument("--key-ms", type=int, default=20, help="hid-keyboard: a key every this long (default %(default)s)")

    def claims(self):
        return [wire.usb_device_claim(self.args.port, self.args.speed)]

    def attached(self, ack):
        self.now = 0
        self.resets = 0
        self.high_speed = False
        self.plug()

    def plug(self):
        """The device as a bus reset leaves it."""
        self.gadget = Gadget.kinds[self.args.kind](self)
        if self.args.vid is not None:
            self.gadget.vid = self.args.vid
        if self.args.pid is not None:
            self.gadget.pid = self.args.pid
        self.address = 0
        self.new_address = None
        self.configuration = 0
        self.halted = set()
        self.ctrl = None            # the control transfer under way
        self.waiting = {}           # IN endpoint address: the token left open

    def usb_port(self, powered, resets, speed):
        if resets != self.resets:
            self.resets = resets
            self.high_speed = speed == "high"
            print(f"usb: bus reset, {speed} speed", flush=True)
            self.plug()
        elif not powered:
            print("usb: the port is not powered", flush=True)

    # -- endpoint 0 --------------------------------------------------------

    def standard(self, request_type, request, value, index, length):
        """A standard request's answer, as `Gadget.control` gives one."""
        g = self.gadget
        if request_type == 0x80 and request == 6:                    # GET_DESCRIPTOR
            kind, i = value >> 8, value & 0xFF
            if kind == 1:
                return g.device()
            if kind == 2:
                return g.config(self.high_speed)
            if kind == 3:
                if i == 0:
                    return bytes([4, 3, 0x09, 0x04])
                return string(g.strings[i - 1]) if i <= len(g.strings) else None
            return None                                              # no qualifier: full speed only
        if request_type == 0x81 and request == 6:
            return g.descriptor(value >> 8, value & 0xFF, index)
        if request_type == 0x00 and request == 5:                    # SET_ADDRESS
            self.new_address = value & 0x7F
            return b""
        if request_type == 0x00 and request == 9:                    # SET_CONFIGURATION
            if value > 1:
                return None
            self.configuration = value
            self.halted.clear()
            if value:
                print("usb: configured", flush=True)
                g.configured()
            return b""
        if request_type == 0x80 and request == 8:                    # GET_CONFIGURATION
            return bytes([self.configuration])
        if request_type & 0x9F == 0x80 and request == 0:             # GET_STATUS
            halted = request_type == 0x82 and index & 0xFF in self.halted
            return bytes([int(halted), 0])
        if request_type == 0x02 and request in (1, 3) and value == 0:   # CLEAR/SET_FEATURE(HALT)
            (self.halted.discard if request == 1 else self.halted.add)(index & 0xFF)
            return b""
        if request_type == 0x01 and request == 11:                   # SET_INTERFACE
            return b"" if value == 0 else None
        if request_type == 0x81 and request == 10:                   # GET_INTERFACE
            return bytes([0])
        return None

    def request(self, setup, data=b""):
        request_type, request, value, index, length = struct.unpack("<BBHHH", setup)
        if request_type & 0x60:
            return self.gadget.control(request_type, request, value, index, data)
        return self.standard(request_type, request, value, index, length)

    def ep0(self, ident, endpoint, setup, data, length):
        if setup:
            request_type, _, _, _, wlength = struct.unpack("<BBHHH", setup)
            if request_type & 0x80 or wlength == 0:
                answer = self.request(setup)
                # A request with no data stage goes straight to its status.
                data = bytearray(answer[:wlength]) if answer is not None and wlength else None
                self.ctrl = {"in": data, "stall": answer is None}
            else:
                self.ctrl = {"setup": setup, "out": bytearray(), "want": wlength, "stall": False}
            return self.bus.usb_reply(ident)
        c = self.ctrl
        if c is None or c["stall"]:
            return self.bus.usb_reply(ident, "stall")
        if endpoint & 0x80:
            if c.get("in") is not None:
                # The data stage, in pieces the host has room for.
                piece = bytes(c["in"][:length])
                del c["in"][:length]
                if not c["in"]:
                    c["in"] = None
                    c["read"] = True
                return self.bus.usb_reply(ident, data=piece)
            if c.get("read"):
                return self.bus.usb_reply(ident, data=b"")   # asked past the end
            # The status stage of a transfer whose data went out, or had none.
            self.bus.usb_reply(ident)
            if self.new_address is not None:
                self.address, self.new_address = self.new_address, None
            return None
        if "want" in c and len(c["out"]) < c["want"]:
            c["out"] += data
            if len(c["out"]) >= c["want"] or len(data) == 0:
                if self.request(c["setup"], bytes(c["out"])) is None:
                    c["stall"] = True
                    return self.bus.usb_reply(ident, "stall")
            return self.bus.usb_reply(ident)
        return self.bus.usb_reply(ident)        # the status stage of a read

    # -- the events --------------------------------------------------------

    def usb_token(self, ident, address, endpoint, setup, data, length, max_packet):
        if address != self.address:
            return self.bus.usb_reply(ident, "none")
        number = endpoint & 0x0F
        if number == 0:
            return self.ep0(ident, endpoint, setup, data, length)
        if not self.configuration:
            return self.bus.usb_reply(ident, "none")
        if endpoint in self.halted:
            return self.bus.usb_reply(ident, "stall")
        if endpoint & 0x80:
            self.waiting[endpoint] = (ident, length)
            return self.serve()
        self.gadget.out(endpoint, data)
        self.bus.usb_reply(ident)
        return self.serve()

    def serve(self):
        """Answer the IN tokens left open that now have data."""
        for endpoint, (ident, length) in list(self.waiting.items()):
            data = self.gadget.poll_in(endpoint, length)
            if data is not None:
                del self.waiting[endpoint]
                self.bus.usb_reply(ident, data=data)
        if self.gadget.done() and not self.finished:
            self.finish()

    def tick(self, now):
        self.now = now
        self.serve()
