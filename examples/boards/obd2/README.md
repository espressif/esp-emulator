# OBD-II board: a CAN part in the emulator

ESP32-C3 firmware reading a car's engine speed over CAN, run by `esp-emu`
with no hardware and no browser. The engine controller is
[`examples/parts/obd2`](../../parts/obd2) compiled to WebAssembly;
`board.json` puts its transceiver's `TXD` on GPIO 4 and its `RXD` on GPIO 5,
the pads the firmware gives its TWAI node. The firmware uses the stock
`esp_driver_twai`; it does not know the bus is virtual.

## Run it from a release

Download two files from the
[latest release](https://github.com/espressif/esp-emulator/releases/latest):
the emulator for your computer, `esp-emu-<version>-<platform>.tar.gz`, and the
examples kit, `esp-emu-<version>-examples.tar.gz`. Unpack both. The kit's
`obd2/` folder holds this board, ready to run:

| File | What it is |
|---|---|
| `board.json` | the board: one engine controller on GPIO 4 (TXD) and 5 (RXD) |
| `obd2.wasm` | the part |
| `twai_obd2-esp32c3.bin` | the firmware: [`test_apps/twai_obd2`](../../../test_apps/twai_obd2) for esp32c3 |

In that folder:

```sh
/path/to/esp-emu --chip esp32c3 --firmware twai_obd2-esp32c3.bin \
    --cosim-board board.json --control-tcp 127.0.0.1:5556
```

The firmware joins the bus at 500 kbit/s and asks for the engine speed three
times, `OBD2: read=0 from=7e8 rpm=850`, prints its error counters,
`OBD2: tec=0 rec=0`, and `TWAI_OBD2: done`, then prints a reading every
second: `RPM: 850`. In a second terminal, connect to the emulator's control
channel:

```sh
nc 127.0.0.1 5556
```

and type this line, followed by Enter:

```text
part ecu input set:rpm=3000
```

It answers `ok`, and the next reading is `RPM: 3000`. Ctrl-C closes `nc`; the
emulator keeps running.

## What you can send

One command a line, one answer a line:

| Command | Answer |
|---|---|
| `part list` | `ok ecu` |
| `part ecu input set:rpm=3000`, `set:speed=88`, `set:coolant=75` | `ok`; that value, in one step |
| `part clock` | `ok MS`: emulated time |

Anything else answers `err: ...`. `--cosim-log events.jsonl` records what
passed between the chip and the part, one JSON line each: the controller
joining the bus, every request frame the firmware sent, and each answer.

## Build the pieces yourself

- The part: [`examples/parts/obd2`](../../parts/obd2) says how; the build
  gives `obd2.wasm`.
- The firmware, with ESP-IDF: in `test_apps/twai_obd2`,
  `idf.py set-target esp32c3 build merge-bin -o merged_flash.bin` gives
  `build/merged_flash.bin`.

Put both next to `board.json`, the firmware as `twai_obd2-esp32c3.bin`, and
run as above. To write a part of your own, see
[docs/guides/PARTS.md](../../../docs/guides/PARTS.md).
