# SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
#
# SPDX-License-Identifier: Apache-2.0

"""The co-simulation socket (--cosim-tcp) for Python, with no protobuf
library: the framing, and the messages of proto/esp_cosim.proto a device
needs, encoded and decoded by hand (docs/guides/HOST-INTERFACES.md,
"Co-simulation over TCP"). `device.py` beside it runs devices over these.

A message is a dict of field number to value as `decode` gives it; the
field numbers are the .proto's. A field at its default (0, false, empty) is
not on the wire, so read one with `.get(number, default)`.
"""
import socket
import struct
import sys
import time


# ---------------------------------------------------------------- protobuf

def varint(n):
    out = b""
    while n > 0x7F:
        out += bytes([(n & 0x7F) | 0x80])
        n >>= 7
    return out + bytes([n])


def field(num, payload):          # a varint field
    return varint(num << 3) + payload


def ld(num, inner):               # a length-delimited field
    return varint((num << 3) | 2) + varint(len(inner)) + inner


def read_varint(buf, i):
    v, shift = 0, 0
    while True:
        b = buf[i]
        i += 1
        v |= (b & 0x7F) << shift
        shift += 7
        if not b & 0x80:
            return v, i


def decode(buf):
    """A message's fields as {number: value}, the last of a repeated one."""
    out, i = {}, 0
    while i < len(buf):
        tag, i = read_varint(buf, i)
        num, wire = tag >> 3, tag & 7
        if wire == 0:
            v, i = read_varint(buf, i)
        elif wire == 1:
            v, i = buf[i:i + 8], i + 8
        elif wire == 2:
            n, i = read_varint(buf, i)
            v, i = buf[i:i + n], i + n
        elif wire == 5:
            v, i = buf[i:i + 4], i + 4
        else:
            raise ValueError(f"wire type {wire}")
        out[num] = v
    return out


def message(frame):
    """A frame's top-level fields: `frame` is its payload, or those fields
    already decoded, so a loop that decoded once can pass that on."""
    return frame if isinstance(frame, dict) else decode(frame)


SIM_TIME = 1        # EmulatorMessage.sim_time_ns


# ---------------------------------------------------------------- messages

def gpio_claim(drive_pins, watch_pins=0, edge_pins=0):
    g = field(1, varint(drive_pins)) + field(2, varint(watch_pins))
    if edge_pins:
        g += field(4, varint(edge_pins))                             # GpioClaim.edge_pins
    return ld(1, g)                                                  # Claim.gpio


def spi_claim(cs_pin):
    return ld(3, field(1, varint(cs_pin)))                           # Claim.spi.cs_pin


def spi_master_claim(cs_pin, clk_pin=None, mosi_pin=None, miso_pin=None):
    """The SPI master on the chip select the firmware's spi_slave driver
    listens on: the chip is the slave, and spi_master_transfer clocks it."""
    c = field(1, varint(cs_pin))
    for num, pin in ((2, clk_pin), (3, mosi_pin), (4, miso_pin)):
        if pin is not None:
            c += field(num, varint(pin))
    return ld(22, c)                                                 # Claim.spi_master


def i2c_claim(addr, scl_pin, sda_pin):
    """The device at 7-bit `addr` on the pads the firmware gives its bus."""
    c = field(1, varint(addr)) + field(2, varint(scl_pin)) + field(3, varint(sda_pin))
    return ld(2, c)                                                  # Claim.i2c


def i2s_claim(dout_pin=None, din_pin=None):
    """The audio device on the pad the chip transmits on (`dout_pin`: a
    speaker hears I2sOut), the pad it receives on (`din_pin`: a microphone
    sends I2sIn), or both."""
    c = b""
    if dout_pin is not None:
        c += field(3, varint(dout_pin))
    if din_pin is not None:
        c += field(4, varint(din_pin))
    return ld(17, c)                                                 # Claim.i2s


def dvp_claim(pclk_pin, vsync_pin, data_pins, de_pin=None, hsync_pin=None, xclk_pin=None):
    """The camera sensor on a DVP bus: its pixel clock, VSYNC and the eight
    data pads, D0 first, as the firmware's pin config names them."""
    c = field(1, varint(pclk_pin)) + field(2, varint(vsync_pin))
    for num, pin in ((3, de_pin), (4, hsync_pin), (5, xclk_pin)):
        if pin is not None:
            c += field(num, varint(pin))
    c += b"".join(field(6, varint(pin)) for pin in data_pins)
    return ld(18, c)                                                 # Claim.dvp


def dsi_claim(virtual_channel=0):
    """The panel on a virtual channel of the MIPI-DSI link."""
    return ld(20, field(1, varint(virtual_channel)))                 # Claim.dsi


def analog_claim(pin):
    """The source of the voltage on an analog pad: may send analog_drive and
    analog_wave for it."""
    return ld(5, field(1, varint(pin)))                              # Claim.analog


def en_claim():
    """Wired to the chip's EN (CHIP_PU) pin: may pull it low with en_drive."""
    return ld(19, b"")                                               # Claim.en


def csi_claim():
    """The camera sensor on the MIPI CSI link: no pads, one host."""
    return ld(21, b"")                                               # Claim.csi


def usb_device_claim(port=0, speed="full"):
    """The USB device plugged into a USB-OTG port the firmware runs as a
    host: usb_port says how the port stands, each usb_token is answered with
    a usb_reply. `speed` is "full" or "high"."""
    speed = {"full": 1, "high": 2}[speed]
    return ld(29, field(1, varint(port)) + field(2, varint(speed)))  # Claim.usb_device


def time_claim():
    """Holds the clock: the chip runs only as far as time_grant lets it."""
    return ld(23, b"")                                               # Claim.time


def usb_host_claim(port=0):
    """The USB host on a USB-OTG port: the emulator's own host leaves it,
    usb_link says when a device is there and usb_transfer runs transfers."""
    return ld(24, field(1, varint(port)))                            # Claim.usb_host


def twai_claim(rx_pin, tx_pin=None, silent=False):
    """The rest of the CAN bus a TWAI controller is on: named from the
    chip's end, `rx_pin` the pad the controller receives on, `tx_pin` the
    pad it transmits on. `silent` acknowledges nothing, as a bus monitor."""
    c = field(2, varint(rx_pin))
    if tx_pin is not None:
        c = field(1, varint(tx_pin)) + c
    if silent:
        c += field(3, varint(1))
    return ld(25, c)                                                 # Claim.twai


def register(name, *claims):
    """One consumer with its claims; a board of devices is one consumer."""
    reg = field(1, varint(1)) + ld(2, name.encode()) + b"".join(ld(3, c) for c in claims)
    return ld(4, reg)                                                # EmulatorMessage.register


def gpio_drive(at_ns, pin, level):
    g = field(1, varint(pin)) + field(2, varint(int(level)))
    return field(1, varint(at_ns)) + ld(6, g)                        # sim_time_ns, gpio_drive


def pulse_drive(at_ns, pin, first_level, widths_ns):
    """A waveform from `at_ns`: `first_level`, the pin toggling after each
    width in nanoseconds (at most 512) and holding the last level."""
    packed = b"".join(varint(w) for w in widths_ns)
    p = field(1, varint(pin)) + field(2, varint(int(first_level))) + ld(3, packed)
    return field(1, varint(at_ns)) + ld(14, p)                       # sim_time_ns, pulse_drive


def analog_drive(at_ns, pin, millivolts):
    """`millivolts` on an analog pad from `at_ns` until the next voltage."""
    a = field(1, varint(pin)) + field(2, varint(millivolts))
    return field(1, varint(at_ns)) + ld(13, a)                       # sim_time_ns, analog_drive


def analog_wave(at_ns, pin, period_ns, millivolts):
    """`millivolts[k]` on an analog pad from `at_ns + k * period_ns`, at most
    4096, the last held; in place of what the pad was set to from `at_ns` on."""
    packed = b"".join(varint(mv) for mv in millivolts)
    w = field(1, varint(pin)) + field(2, varint(period_ns)) + ld(3, packed)
    return field(1, varint(at_ns)) + ld(42, w)                       # sim_time_ns, analog_wave


def gpio_level(payload):
    """`(pin, level)` of a frame's GpioLevel, else None."""
    msg = message(payload)
    if 3 not in msg:                                                 # EmulatorMessage.gpio_level
        return None
    g = decode(msg[3])
    return g.get(1, 0), bool(g.get(2, 0))


def en_drive(at_ns, level):
    """EN at `at_ns`: False holds the chip in reset while emulated time goes
    on, True lets go and the chip boots as from power-on. Needs en_claim."""
    e = field(1, varint(1)) if level else b""
    return field(1, varint(at_ns)) + ld(34, e)                       # sim_time_ns, en_drive


def gpio_edges(payload):
    """`(pin, first_level, widths_ns, at_ns)` of a frame's GpioEdges, a run of
    edges of a pin claimed in `edge_pins`, else None."""
    msg = message(payload)
    if 15 not in msg:                                                # EmulatorMessage.gpio_edges
        return None
    e = decode(msg[15])
    packed, widths, i = e.get(3, b""), [], 0
    while i < len(packed):
        w, i = read_varint(packed, i)
        widths.append(w)
    return e.get(1, 0), bool(e.get(2, 0)), widths, msg.get(1, 0)


def en_level(payload):
    """`(at_ns, level)` of an EnLevel broadcast (topic SIM/EN), else None."""
    msg = message(payload)
    if 35 not in msg:
        return None
    return msg.get(1, 0), bool(decode(msg[35]).get(1, 0))


def bus_reply(correlation_id, data, ack=True, op=2):
    """The answer to a BusRequest: `data` is what the master reads. `op` is
    2 for SPI (the default), 1 for I2C; `ack=False` is an I2C NACK."""
    r = field(1, varint(correlation_id)) + field(2, varint(int(ack))) + ld(3, data) + field(4, varint(op))
    return ld(8, r)                                                  # EmulatorMessage.bus_reply


def i2c_reply(correlation_id, data=b"", ack=True):
    return bus_reply(correlation_id, data, ack, op=1)


class I2cRequest:
    """One I2C transaction the firmware sent: `write` is every byte it
    clocked out, `read_len` how many it reads back (0: write-only; both 0:
    a probe, ACK it if the device is there). A long read arrives in pieces:
    each after the first has `continues` set and no write bytes, and the
    device answers from where its read left off."""

    def __init__(self, t):
        self.bus = t.get(1, 0)
        self.addr = t.get(2, 0)
        self.write = t.get(3, b"")
        self.read_len = t.get(4, 0)
        self.continues = bool(t.get(5, 0))


def bus_request(payload):
    """A frame's payload as (correlation_id, BusRequest fields), or None when
    the frame is not a BusRequest (a heartbeat, a pin level, a reset)."""
    req = message(payload).get(7)                                     # EmulatorMessage.bus_request
    if req is None:
        return None
    r = decode(req)
    return r.get(1, 0), r


def i2c_request(payload):
    """A frame's payload as (correlation_id, I2cRequest), or None when the
    frame is not an I2C BusRequest."""
    br = bus_request(payload)
    if br is None or 2 not in br[1]:                                 # BusRequest.i2c
        return None
    return br[0], I2cRequest(decode(br[1][2]))


def spi_request(payload):
    """A frame's payload as (correlation_id, SpiTransfer fields), or None
    when the frame is not an SPI BusRequest."""
    br = bus_request(payload)
    if br is None or 3 not in br[1]:                                 # BusRequest.spi
        return None
    return br[0], decode(br[1][3])


def spi_master_transfer(at_ns, ident, tx, sck_hz=0, hold_cs=False):
    """One transfer as the master: chip select falls at `at_ns`, `tx` goes
    out at `sck_hz` (0: it takes no time), and a SpiMasterResult quoting
    `ident` brings what the slave sent back. With `hold_cs` chip select
    stays low and the next transfer goes on with this one. Needs
    spi_master_claim."""
    t = field(1, varint(ident)) + ld(2, tx) + field(3, varint(sck_hz))
    if hold_cs:
        t += field(4, varint(1))
    return field(1, varint(at_ns)) + ld(38, t)                       # sim_time_ns, spi_master_transfer


def spi_master_result(payload):
    """`(ident, selected, rx, end_ns)` of a frame's SpiMasterResult, else
    None: `selected` False is no slave on the chip select, `end_ns` when
    chip select rises."""
    msg = message(payload)
    if 39 not in msg:                                                # EmulatorMessage.spi_master_result
        return None
    r = decode(msg[39])
    return r.get(1, 0), bool(r.get(2, 0)), r.get(3, b""), msg.get(SIM_TIME, 0)


def can_frame(ident, data=b"", extended=None, remote=False, fd=False, brs=False, dlc=0):
    """A CanFrame. `extended` defaults to whether `ident` needs 29 bits; a
    remote frame's length goes in `dlc`."""
    extended = ident > 0x7FF if extended is None else extended
    f = field(1, varint(ident)) if ident else b""
    for num, flag in ((2, extended), (3, remote), (4, fd), (5, fd and brs)):
        if flag:
            f += field(num, varint(1))
    if data:
        f += ld(7, bytes(data))
    if dlc:
        f += field(8, varint(dlc))
    return f


def can_frame_fields(buf):
    """A CanFrame as a dict: id, extended, remote, fd, brs, esi, data, dlc."""
    f = decode(buf)
    return {"id": f.get(1, 0), "extended": bool(f.get(2, 0)), "remote": bool(f.get(3, 0)),
            "fd": bool(f.get(4, 0)), "brs": bool(f.get(5, 0)), "esi": bool(f.get(6, 0)),
            "data": f.get(7, b""), "dlc": f.get(8, 0)}


def twai_rx(at_ns, frame, rx_pin=None, error=False):
    """A frame another node of the bus sends, its start of frame at `at_ns`:
    `frame` is a can_frame(). `rx_pin` names the bus, for a consumer that
    claims several; `error` destroys the frame on the bus. Needs twai_claim."""
    r = ld(1, frame)
    if error:
        r += field(2, varint(1))
    if rx_pin is not None:
        r += field(3, varint(rx_pin))
    return field(1, varint(at_ns)) + ld(48, r)                       # sim_time_ns, twai_rx


def twai_bus(payload):
    """A frame's TwaiBus as a dict (rx_pin, controller, online, listen_only,
    bitrate, data_bitrate, fd), else None."""
    msg = message(payload)
    if 46 not in msg:                                                # EmulatorMessage.twai_bus
        return None
    b = decode(msg[46])
    return {"rx_pin": b.get(1, 0), "controller": b.get(2, 0), "online": bool(b.get(3, 0)),
            "listen_only": bool(b.get(4, 0)), "bitrate": b.get(5, 0), "data_bitrate": b.get(6, 0),
            "fd": bool(b.get(7, 0))}


def twai_tx(payload):
    """`(frame, acked, rx_pin, end_ns)` of a frame's TwaiTx, else None:
    `frame` as can_frame_fields gives it, `end_ns` the end of its EOF."""
    msg = message(payload)
    if 47 not in msg:                                                # EmulatorMessage.twai_tx
        return None
    t = decode(msg[47])
    return can_frame_fields(t.get(1, b"")), bool(t.get(2, 0)), t.get(3, 0), msg.get(SIM_TIME, 0)


USB_SPEEDS = {0: None, 1: "full", 2: "high"}
USB_STATUS = {0: "unspecified", 1: "ok", 2: "stall", 3: "timeout", 4: "no-device", 5: "overflow", 6: "refused"}


def usb_transfer(at_ns, ident, endpoint, setup=b"", data=b"", length=0, timeout_us=0):
    """One transfer as the USB host, started at `at_ns`: a control transfer
    with its 8-byte `setup` on endpoint 0, else `data` out or up to `length`
    bytes in (endpoint bit 7). A UsbResult quoting `ident` says how it ended.
    Needs usb_host_claim."""
    t = field(1, varint(ident)) + field(2, varint(endpoint))
    if setup:
        t += ld(3, setup)
    if data:
        t += ld(4, data)
    if length:
        t += field(5, varint(length))
    if timeout_us:
        t += field(6, varint(timeout_us))
    return field(1, varint(at_ns)) + ld(44, t)                       # sim_time_ns, usb_transfer


def usb_link(payload):
    """`(attached, speed)` of a frame's UsbLink, else None: speed is "full"
    or "high", None while no device is there."""
    msg = message(payload)
    if 43 not in msg:                                                # EmulatorMessage.usb_link
        return None
    l = decode(msg[43])
    return bool(l.get(1, 0)), USB_SPEEDS.get(l.get(2, 0))


def usb_result(payload):
    """`(ident, status, data, sent)` of a frame's UsbResult, else None:
    `status` is a word of USB_STATUS, `data` what the device sent, `sent`
    how much of the transfer's data it took."""
    msg = message(payload)
    if 45 not in msg:                                                # EmulatorMessage.usb_result
        return None
    r = decode(msg[45])
    return r.get(1, 0), USB_STATUS.get(r.get(2, 0), "unspecified"), r.get(3, b""), r.get(4, 0)


USB_HANDSHAKES = {"ack": 1, "nak": 2, "stall": 3, "none": 4}


def usb_reply(at_ns, ident, handshake="ack", data=b"", taken=0):
    """The device's answer to the UsbToken `ident`: a word of USB_HANDSHAKES,
    with ACK an IN token's `data`, or how much of an OUT token's data was
    `taken` (0: all of it). Needs usb_device_claim."""
    r = field(1, varint(ident)) + field(2, varint(USB_HANDSHAKES[handshake]))
    if data:
        r += ld(3, data)
    if taken:
        r += field(4, varint(taken))
    return field(1, varint(at_ns)) + ld(56, r)                       # sim_time_ns, usb_reply


def usb_port(payload):
    """`(powered, resets, speed)` of a frame's UsbPort, else None: VBUS, the
    bus resets so far, and "full" or "high" once one has ended."""
    msg = message(payload)
    if 54 not in msg:                                                # EmulatorMessage.usb_port
        return None
    p = decode(msg[54])
    return bool(p.get(1, 0)), p.get(2, 0), USB_SPEEDS.get(p.get(3, 0))


def usb_token(payload):
    """`(ident, address, endpoint, setup, data, length, max_packet)` of a
    frame's UsbToken, else None: `setup` 8 bytes for a SETUP, `data` an OUT
    token's bytes, `length` the most an IN token (endpoint bit 7) takes."""
    msg = message(payload)
    if 55 not in msg:                                                # EmulatorMessage.usb_token
        return None
    t = decode(msg[55])
    return t.get(1, 0), t.get(2, 0), t.get(3, 0), t.get(4, b""), t.get(5, b""), t.get(6, 0), t.get(7, 0)


def time_grant(advance_ns):
    """Let the chip run `advance_ns` more of emulated time. Grants add up.
    Needs time_claim."""
    return ld(40, field(1, varint(advance_ns)))                      # EmulatorMessage.time_grant


def clock_sync(payload):
    """A heartbeat's counters, {events_fired_late, max_lateness_ns,
    broadcasts_dropped, scheduled_dropped}, when a frame is a ClockSync,
    else None."""
    msg = message(payload)
    if 2 not in msg:                                                 # EmulatorMessage.clock_sync
        return None
    c = decode(msg[2])
    names = ("events_fired_late", "max_lateness_ns", "broadcasts_dropped", "scheduled_dropped")
    return {name: c.get(i + 1, 0) for i, name in enumerate(names)}


def time_waiting(payload):
    """The emulated time at which the chip stopped at the end of its
    grants, when a frame is a TimeWaiting, else None."""
    msg = message(payload)
    return msg.get(SIM_TIME, 0) if 41 in msg else None               # EmulatorMessage.time_waiting


def i2s_in(pcm):
    """Samples for the chip's receiver, in the receive I2sFormat's layout."""
    return ld(31, ld(1, pcm))                                        # EmulatorMessage.i2s_in


def i2s_format(payload):
    """A frame's payload as (receive, sample_rate_hz, channels, bits), or
    None when the frame is not an I2sFormat."""
    f = message(payload).get(29)                                      # EmulatorMessage.i2s_format
    if f is None:
        return None
    f = decode(f)
    return bool(f.get(1, 0)), f.get(2, 0), f.get(3, 0), f.get(4, 0)


def i2s_out(payload):
    """The samples a frame carries from the chip's transmitter, or None when
    the frame is not an I2sOut."""
    o = message(payload).get(30)                                      # EmulatorMessage.i2s_out
    return None if o is None else decode(o).get(1, b"")


def fourcc(name):
    """V4L2's four characters as CamFrame carries them: 'JPEG', 'RGBP'..."""
    return struct.unpack("<I", name.encode())[0]


def dvp_format(payload):
    """A frame's payload as a dict of the DvpFormat it carries (capturing,
    data_width, xclk_hz, the three invert flags and the session), or None."""
    f = message(payload).get(32)                                      # EmulatorMessage.dvp_format
    if f is None:
        return None
    f = decode(f)
    return {"capturing": bool(f.get(1, 0)), "data_width": f.get(2, 0), "xclk_hz": f.get(3, 0),
            "pclk_invert": bool(f.get(4, 0)), "vsync_invert": bool(f.get(5, 0)), "de_invert": bool(f.get(6, 0)),
            "session": f.get(7, 0)}


def csi_format(payload):
    """A frame's payload as a dict of the CsiFormat it carries (capturing,
    lanes and the session), or None."""
    f = message(payload).get(37)                                      # EmulatorMessage.csi_format
    if f is None:
        return None
    f = decode(f)
    return {"capturing": bool(f.get(1, 0)), "lanes": f.get(2, 0), "session": f.get(3, 0)}


def cam_frame_pieces(data, width, height, four, piece=128 * 1024):
    """One camera frame cut into pieces the transport takes and encoded,
    for `cam_frame` to send. A frame sent again and again is encoded once."""
    out = []
    for at in range(0, max(len(data), 1), piece):
        f = ld(1, data[at:at + piece])
        if at + piece < len(data):
            out.append(ld(33, f))                                    # EmulatorMessage.cam_frame
        else:                                                        # the last: what the frame is
            f += field(2, varint(1)) + field(3, varint(width)) + field(4, varint(height))
            out.append(f + bytes([(5 << 3) | 5]) + struct.pack("<I", four))   # fixed32 fourcc
    return out


def cam_frame(pieces, due_ns=0, session=0):
    """The messages of a frame from `cam_frame_pieces`, to start at `due_ns`
    of emulated time (0 lets the emulator pace it), for the capture session
    the last DvpFormat named."""
    stamp = field(1, varint(due_ns)) if due_ns else b""
    return pieces[:-1] + [stamp + ld(33, pieces[-1] + field(6, varint(session)))]


def dsi_event(payload):
    """What a frame's DsiEvent carries, or None when it is not one:
    ("command", dt, data), ("format", streaming, width, height, format) or
    ("rows", frame, y, rows, pixels)."""
    e = message(payload).get(36)                                      # EmulatorMessage.dsi_event
    if e is None:
        return None
    e = decode(e)
    if 1 in e:
        c = decode(e[1])
        return "command", c.get(1, 0), c.get(2, b"")
    if 2 in e:
        f = decode(e[2])
        return "format", bool(f.get(1, 0)), f.get(2, 0), f.get(3, 0), f.get(4, 0)
    if 3 in e:
        r = decode(e[3])
        return "rows", r.get(1, 0), r.get(2, 0), r.get(3, 0), r.get(4, b"")
    return None


def accepted(ack):
    """Whether a RegisterAck took the registration, and its reason if not."""
    a = decode(decode(ack or b"").get(5, b""))
    return bool(a.get(5, 0)), a.get(6, b"").decode(errors="replace")


def pin_levels(ack):
    """Every pin's level as a RegisterAck gives it, bit N for GPIO N."""
    return decode(decode(ack or b"").get(5, b"")).get(7, 0)


def en_low(ack):
    """Whether a RegisterAck says the chip's EN pin is low at attach."""
    return bool(decode(decode(ack or b"").get(5, b"")).get(8, 0))


# ---------------------------------------------------------------- the socket

def send(s, msg):
    s.sendall(struct.pack("<I", len(msg)) + msg)


def recv(s):
    """The next frame as (topic, payload); (None, None) once the emulator
    has left."""
    head = s.recv(4, socket.MSG_WAITALL)
    if len(head) < 4:
        return None, None
    (n,) = struct.unpack("<I", head)
    f = s.recv(n, socket.MSG_WAITALL)
    if len(f) < max(n, 2):
        return None, None
    (tl,) = struct.unpack("<H", f[:2])
    return f[2:2 + tl].decode(), f[2 + tl:]


def connect(port, host="127.0.0.1"):
    """Connect, waiting a few seconds for an emulator still starting."""
    for _ in range(50):
        try:
            s = socket.create_connection((host, port))
            # Frames go out as written: a clock holder's step is several small
            # frames, and Nagle would hold the grant for the emulator's delayed ACK.
            s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            return s
        except ConnectionRefusedError:
            time.sleep(0.1)
    sys.exit("nothing listening: is esp-emu running with --cosim-tcp?")


# What the emulator tells a consumer, for a loop that dispatches: the name
# of a `Device` event, the decoder that gives None for a frame without it,
# and whether its tuple is the event's arguments or one argument. A new
# emulator-to-consumer message is a decoder above and a row here.
EVENTS = [
    ("gpio", gpio_level, True),
    ("edges", gpio_edges, True),
    ("spi_result", spi_master_result, True),
    ("usb_link", usb_link, True),
    ("usb_result", usb_result, True),
    ("usb_port", usb_port, True),
    ("usb_token", usb_token, True),
    ("time_waiting", time_waiting, False),
    ("clock_sync", clock_sync, False),
    ("i2s_format", i2s_format, True),
    ("i2s_out", i2s_out, False),
    ("dvp_format", dvp_format, False),
    ("csi_format", csi_format, False),
    ("en", en_level, True),
    ("dsi", dsi_event, False),
    ("twai_bus", twai_bus, False),
    ("twai_frame", twai_tx, True),
]


__all__ = [n for n in dir() if not n.startswith("_") and n not in ("socket", "struct", "sys", "time")]
