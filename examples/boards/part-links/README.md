# Part-links board: parts wired to one another

ESP32-S3 firmware on a board whose parts are wired to each other as well as
to the chip, run by `esp-emu` with no hardware and no browser. The emulator
carries what one part drives to the parts on the same net; the firmware uses
the stock drivers and does not know any of it is virtual.

| On the board | How it is wired | What shows it |
|---|---|---|
| a knob, [`examples/parts/potentiometer`](../../parts/potentiometer), into an ADS1115 ADC, [`examples/parts/ads1115`](../../parts/ads1115), and into the chip's own ADC | the knob's wiper `W`, the ADS1115's input `A0` and the chip's ADC pad are one net, GPIO 1 | the firmware reads the knob both ways, and the two agree as it turns |
| two push buttons, [`examples/parts/pushbutton`](../../parts/pushbutton), `b1` and `b2` | both on GPIO 4, which the firmware reads with its pull-up | `BUTTONS: pressed` while either is down, `released` when both are up |
| two temperature sensors, [`examples/parts/sht31`](../../parts/sht31), `t0` and `t1`, both at 0x44, behind a TCA9548A switch, [`examples/parts/tca9548a`](../../parts/tca9548a), `mux`, at 0x70 | the switch on the chip's I2C bus; its channel 0 and `t0` on nets 64 (SDA) and 65 (SCL), its channel 1 and `t1` on 66 and 67 | the firmware opens each channel in turn and reads the sensor behind it: `SWITCH: ch0=22.5 ch1=22.5` |
| two shift registers, [`examples/parts/hc595`](../../parts/hc595), `sr1` and `sr2`, on one chip select | both on SPI2's clock, GPIO 12, and chip select, GPIO 10; `sr1`'s data in on the chip's MOSI, GPIO 11, and its serial out `QH_OUT` and `sr2`'s data in on net 68 | the firmware writes two bytes in one transfer, `CHAIN: wrote A5 3C`: the second stays in `sr1` and the first goes on to `sr2` |
| the chip's UART1, transmitting on GPIO 17 and receiving on GPIO 16 | a `pads` wire joins GPIO 17 to GPIO 16, with no part on either | the firmware sends a line and reads it back: `LOOP: read back part-links` |

The ADS1115 (0x48) and the switch (0x70) share the chip's I2C bus, GPIO 5
(SDA) and 6 (SCL).

## How a net is written

A pin's number in `pins` says which net it is on: a GPIO for a net the chip
is on, a number from 64 up for one only parts are on. A `net` wire names a
net and the parts on it:

```json
{ "type": "net", "net": 1, "parts": ["knob", "adc"] }
```

Two parts on one pin need no wire: the pad joins them, as the two buttons
on GPIO 4 are joined. Their levels AND, as outputs that pull a shared line
low do: the pin is low while either holds it low.

A bus between parts is nets too. The switch's channel 0 and `t0`'s SDA and
SCL are nets 64 and 65, and a `net` wire names both parts on each. On a bus
the parts' claims route the traffic: the switch claims its channels, each
sensor claims 0x44 on its nets, and the emulator sends a transaction to 0x44
to the sensor behind whichever channel is open.

SPI chains the same way. `sr1`'s serial out and `sr2`'s data in are net 68.
Both claim chip select GPIO 10, and `sr2`'s claim names net 68 as its MOSI,
so it comes after the part that drives that net: the emulator sends each
transfer to `sr1`, asks it what it shifts out, and hands that to `sr2`.

Two of the chip's own pads on one net take a `pads` wire, as GPIO 17 and 16
do here:

```json
{ "type": "pads", "pads": [17, 16] }
```

What the chip drives on one pad reaches the other's input, and what its UART
sends on 17 reaches the receiver reading 16. No part is on that net, so it
needs nothing else.

What a part on the net drives reaches every other part on it, and the part
that gets it decides what it means. The knob holds a voltage on GPIO 1; the
chip's ADC reads it there, as it would with no wire, and the wire hands it to
the ADS1115 as well, whose model reads it on `A0`. A level reaches it too, as
0 V or the rail. A part on a net hears the others through `part_on_message`;
a part that does not export it is named when the board loads, and the board
runs.

## Run it from a release

Download two files from the
[latest release](https://github.com/espressif/esp-emulator/releases/latest):
the emulator for your computer, `esp-emu-<version>-<platform>.tar.gz`, and the
examples kit, `esp-emu-<version>-examples.tar.gz`. Unpack both. The kit's
`part-links/` folder holds this board, ready to run:

| File | What it is |
|---|---|
| `board.json` | the board |
| `potentiometer.wasm`, `ads1115.wasm`, `pushbutton.wasm`, `sht31.wasm`, `tca9548a.wasm`, `hc595.wasm` | the parts |
| `part_links-esp32s3.bin` | the firmware: [`test_apps/part_links`](../../../test_apps/part_links) for esp32s3 |

In that folder:

```sh
/path/to/esp-emu --chip esp32s3 --firmware part_links-esp32s3.bin \
    --cosim-board board.json --control-tcp 127.0.0.1:5556
```

The firmware prints `PART_LINKS: ready`, then every half second the knob as
each reads it, `KNOB: chip=1650 ads=1650` with the knob half way, the
buttons, `BUTTONS: released`, the two sensors behind the switch,
`SWITCH: ch0=22.5 ch1=22.5`, the chain, `CHAIN: wrote A5 3C`, and the
UART's own line read back through the wire, `LOOP: read back part-links`. In
a second terminal, connect to the emulator's control channel:

```sh
nc 127.0.0.1 5556
```

and type this line, followed by Enter:

```text
part knob input set:position=20
```

It answers `ok`, and both readings move to a fifth of the rail:
`KNOB: chip=660 ads=660`.

Then press one button, press the other, and let the first go:

```text
part b1 input press
part b2 input press
part b1 input release
```

The firmware says `BUTTONS: pressed` from the first press on, and still
after `b1` is let go: `b2` holds GPIO 4 low. `part b2 input release` brings
back `BUTTONS: released`.

Then warm one sensor and cool the other:

```text
part t0 input set:temperature=18
part t1 input set:temperature=30
```

Each reading follows its own sensor, through its own channel:
`SWITCH: ch0=18.0 ch1=30.0`.

Then look at the two shift registers:

```text
part sr1 state
part sr2 state
```

`sr1` holds the second byte of each transfer, `ok outputs=0x3C`, and `sr2`
the first, `ok outputs=0xA5`, which went through `sr1` on its way.

## What you can send

One command a line, one answer a line:

| Command | Answer |
|---|---|
| `part list` | `ok knob adc b1 b2 mux t0 t1 sr1 sr2` |
| `part knob input more`, `less` | `ok`; the knob 10 % up or down |
| `part knob input set:position=20` | `ok`; that position, in percent |
| `part adc state` | `ok` and the voltage on each input, `a0` to `a3`, and the last `conversion` |
| `part b1 input press`, `release` | `ok`; the same for `b2` |
| `part b1 state` | `ok pressed=true` or `pressed=false` |
| `part t0 input set:temperature=18` | `ok`; also `warmer`, `cooler` and `set:humidity=<%RH>`; the same for `t1` |
| `part t0 state` | `ok` and its `temperature` and `humidity` |
| `part mux state` | `ok` and the `open` channels: `0`, `1`, or `none` |
| `part sr1 state` | `ok` and its `outputs`, QH first: `0x3C`; the same for `sr2`, `0xA5` |
| `part clock` | `ok MS`: emulated time |

`--cosim-log events.jsonl` records what each part sent and was sent: the
knob's `AnalogDrive` to the emulator, and the same frame to the ADS1115.

## Build the pieces yourself

- The parts: [`examples/parts/potentiometer`](../../parts/potentiometer),
  [`examples/parts/ads1115`](../../parts/ads1115),
  [`examples/parts/pushbutton`](../../parts/pushbutton),
  [`examples/parts/sht31`](../../parts/sht31),
  [`examples/parts/tca9548a`](../../parts/tca9548a) and
  [`examples/parts/hc595`](../../parts/hc595) say how.
- The firmware, with ESP-IDF: in `test_apps/part_links`,
  `idf.py set-target esp32s3 build merge-bin -o merged_flash.bin` gives
  `build/merged_flash.bin`.

Put them next to `board.json`, the firmware as `part_links-esp32s3.bin`, and
run as above. To write a part of your own, see
[docs/guides/PARTS.md](../../../docs/guides/PARTS.md).
