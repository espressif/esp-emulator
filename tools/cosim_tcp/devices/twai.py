# SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
#
# SPDX-License-Identifier: Apache-2.0

import select
import socket
import struct

from .. import wire
from ..device import Device

# linux/can.h
CAN_EFF_FLAG = 0x8000_0000
CAN_RTR_FLAG = 0x4000_0000
CAN_ERR_FLAG = 0x2000_0000
CANFD_BRS = 0x01
CANFD_ESI = 0x02
CANFD_MTU = 72


def parse_frame(text):
    """A frame in candump's notation: `123#DEADBEEF`, `12345678#11` (eight
    hex digits: an extended identifier), `123#R` or `123#R4` (remote),
    `123##1AABB` (CAN FD, the digit after ## its flags: 1 is BRS)."""
    ident, sep, rest = text.partition("#")
    if not sep or not ident:
        raise ValueError(f"{text!r}: a frame is ID#DATA, as candump prints it")
    extended = len(ident) > 3
    number = int(ident, 16)
    if rest.startswith("#"):
        flags, data = int(rest[1:2] or "0", 16), bytes.fromhex(rest[2:].replace(".", ""))
        return wire.can_frame(number, data, extended, fd=True, brs=bool(flags & CANFD_BRS))
    if rest[:1] in ("R", "r"):
        return wire.can_frame(number, extended=extended, remote=True, dlc=int(rest[1:] or "0"))
    return wire.can_frame(number, bytes.fromhex(rest.replace(".", "")), extended)


def show(frame):
    """A frame as candump prints it."""
    ident = f"{frame['id']:08X}" if frame["extended"] else f"{frame['id']:03X}"
    data = frame["data"].hex().upper()
    if frame["fd"]:
        return f"{ident}##{CANFD_BRS * frame['brs'] | CANFD_ESI * frame['esi']:X}{data}"
    if frame["remote"]:
        return f"{ident}#R{frame['dlc'] or ''}"
    return f"{ident}#{data}"


class Twai(Device):
    """The rest of a CAN bus: prints the chip's frames, sends frames, or bridges to SocketCAN.

    Claims the pads of a TWAI controller's transceiver and stands for every
    other node of its bus: the controller's frames are acknowledged and
    printed as candump prints them, and frames can be sent to it.

        esp-emu --chip esp32c6 --firmware app.bin --cosim-tcp 127.0.0.1:5590 &
        python3 tools/cosim-tcp.py 5590 twai --rx 5 --tx 4 --send 123#DEADBEEF --every-ms 500

    --echo sends each frame back with its identifier one higher. --silent
    only listens: nothing is acknowledged. --socketcan IFACE (Linux) joins
    the controller to a SocketCAN interface, a `vcan0` or a real adapter:
    the chip's frames go out on it and the interface's frames reach the
    chip. With --rx given more than once the buses are joined: a frame of
    one controller is sent to the others, which is how two controllers of
    one chip talk to each other.
    """

    name = "twai"

    @staticmethod
    def arguments(ap):
        ap.add_argument("--rx", type=int, action="append", required=True,
                        help="the GPIO the controller receives on; repeat to join buses")
        ap.add_argument("--tx", type=int, action="append", default=[],
                        help="the GPIO it transmits on, one for each --rx, in order")
        ap.add_argument("--silent", action="store_true", help="acknowledge nothing, as a bus monitor")
        ap.add_argument("--send", action="append", default=[], metavar="ID#DATA",
                        help="a frame to send, in candump's notation; repeatable")
        ap.add_argument("--every-ms", type=float, default=0,
                        help="send the --send frames every so often, not once")
        ap.add_argument("--count", type=int, default=0, help="leave after this many frames from the chip")
        ap.add_argument("--echo", action="store_true", help="send each frame back, its identifier one higher")
        ap.add_argument("--socketcan", metavar="IFACE", help="bridge to a SocketCAN interface (Linux)")

    def claims(self):
        tx = self.args.tx + [None] * len(self.args.rx)
        return [wire.twai_claim(rx, tx[i], self.args.silent) for i, rx in enumerate(self.args.rx)]

    def attached(self, ack):
        self.frames = [parse_frame(text) for text in self.args.send]
        self.next_at = None
        self.online = {}
        self.seen = 0
        self.can = None
        if self.args.socketcan:
            if not hasattr(socket, "AF_CAN"):
                self.fail("SocketCAN needs Linux")
                return
            self.can = socket.socket(socket.AF_CAN, socket.SOCK_RAW, socket.CAN_RAW)
            self.can.setsockopt(socket.SOL_CAN_RAW, socket.CAN_RAW_FD_FRAMES, 1)
            self.can.bind((self.args.socketcan,))
            self.can.setblocking(False)

    def twai_bus(self, bus):
        self.online[bus["rx_pin"]] = bus["online"]
        rate = f"{bus['bitrate']} bit/s"
        if bus["fd"] and bus["data_bitrate"] != bus["bitrate"]:
            rate += f", data {bus['data_bitrate']} bit/s"
        what = "listening only" if bus["listen_only"] else "on the bus" if bus["online"] else "off the bus"
        print(f"TWAI{bus['controller']} (GPIO {bus['rx_pin']}): {what}, {rate}", flush=True)
        if bus["online"] and self.frames and self.next_at is None:
            self.next_at = self.bus.now

    def tick(self, now):
        if self.next_at is None or now < self.next_at or not any(self.online.values()):
            return
        for rx in self.args.rx:
            if self.online.get(rx):
                for frame in self.frames:
                    self.bus.twai_send(frame, rx)
        self.next_at = now + int(self.args.every_ms * 1e6) if self.args.every_ms else None
        if not self.args.every_ms:
            self.frames = []

    def twai_frame(self, frame, acked, rx_pin, end_ns):
        print(f"({end_ns / 1e9:.6f}) GPIO {rx_pin}  {show(frame)}{'' if acked else '  (no ACK)'}", flush=True)
        again = wire.can_frame(frame["id"], frame["data"], frame["extended"], frame["remote"], frame["fd"],
                               frame["brs"], frame["dlc"])
        # A joined bus: the other controllers hear it.
        for other in self.args.rx:
            if other != rx_pin and self.online.get(other):
                self.bus.twai_send(again, other, at=end_ns)
        if self.args.echo:
            limit = 0x1FFF_FFFF if frame["extended"] else 0x7FF
            back = wire.can_frame((frame["id"] + 1) & limit, frame["data"], frame["extended"], frame["remote"],
                                  frame["fd"], frame["brs"], frame["dlc"])
            self.bus.twai_send(back, rx_pin, at=end_ns)
        if self.can:
            self.to_socketcan(frame)
        self.seen += 1
        if self.args.count and self.seen >= self.args.count:
            self.finish()

    def to_socketcan(self, frame):
        ident = frame["id"] | CAN_EFF_FLAG * frame["extended"] | CAN_RTR_FLAG * frame["remote"]
        data = frame["data"]
        if frame["fd"]:
            flags = CANFD_BRS * frame["brs"] | CANFD_ESI * frame["esi"]
            raw = struct.pack("=IBB2x64s", ident, len(data), flags, data)
        else:
            length = frame["dlc"] if frame["remote"] else len(data)
            raw = struct.pack("=IB3x8s", ident, min(length, 8), data)
        try:
            self.can.send(raw)
        except OSError as e:
            print(f"{self.args.socketcan}: {e}", flush=True)

    def idle(self):
        """Frames the interface received since the last one, to the chip."""
        while self.can and select.select([self.can], [], [], 0)[0]:
            raw = self.can.recv(CANFD_MTU)
            ident, length = struct.unpack_from("=IB", raw)
            if ident & CAN_ERR_FLAG:
                continue
            extended, remote = bool(ident & CAN_EFF_FLAG), bool(ident & CAN_RTR_FLAG)
            number = ident & (0x1FFF_FFFF if extended else 0x7FF)
            if len(raw) == CANFD_MTU:
                frame = wire.can_frame(number, raw[8:8 + length], extended, fd=True, brs=bool(raw[5] & CANFD_BRS))
            elif remote:
                frame = wire.can_frame(number, extended=extended, remote=True, dlc=length)
            else:
                frame = wire.can_frame(number, raw[8:8 + length], extended)
            for rx in self.args.rx:
                if self.online.get(rx):
                    self.bus.twai_send(frame, rx)

    def reset(self):
        self.online = {}

    def closed(self):
        if self.can:
            self.can.close()
