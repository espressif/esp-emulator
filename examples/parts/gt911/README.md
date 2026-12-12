# gt911 — GT911 capacitive touch controller

An I2C touch controller part for the virtual DSI display: a finger on the
panel is a GT911 report the firmware reads, exactly as
`muse/src/touch.rs` reads it.

## Registers

| Address | Meaning |
|---|---|
| `0x814E` | Status: bit 7 = data ready, low nibble = touch count (0 or 1) |
| `0x814F` | Point 1: id, X lo/hi, Y lo/hi, size lo/hi (7 bytes) |

Writing `0` to `0x814E` clears the buffer — but only for a report the
driver has already read, so a clear that crossed the lift does not lose
the release. Clearing while a finger is down changes nothing: the point
bytes stay readable, because the firmware reads the point right after
clearing. Unmodelled registers read zeros.

## Board settings

| Pin | Default | Meaning |
|---|---|---|
| `SCL` / `SDA` | — | I2C bus pads (required) |
| `INT` | — | Interrupt output, active low (optional; omit on a polling board) |
| `W` / `H` | 1280 / 800 | Panel size in touch units; coordinates clamp to it |
| `addr` | `0x5D` | I2C address (`0x14` alternate, via the board entry's `addr`) |

Board entry (`examples/boards/dsi/board.json`):

```json
"touch": { "module": "gt911.wasm",
           "pins": { "SCL": 8, "SDA": 7 } }
```

SDA GPIO7 / SCL GPIO8 is the Waveshare ESP32-P4 shared internal I2C bus
(ES8311 codec, GT911, backlight controller, camera SCCB), address `0x5D`
default. No `INT`: the Waveshare boards do not route GT911 INT/RST, so the
driver polls — the part only pulses INT when a board wires it. The pins are
from Waveshare's BSPs and board docs, not yet confirmed against the exact
board SKU (PLAN.md Q1).

## Inputs

`tap:X,Y`, `down:X,Y`, `move:X,Y`, `up` — the same colon/comma syntax as
`cst9220` (no spaces: `--control-tcp` splits on whitespace). A tap holds
the finger down 120 ms; a finger lifted sooner stays down 50 ms, so the
driver reads the press before the release. INT pulses low for 2 ms per new
report, and again every 16 ms while a finger stays down.

## State keys

`touched`, and `x` / `y` while a finger is down.

## What it does not model

More than one simultaneous finger (the GT911 tracks up to five; this part
reports one), the config / version / product-ID registers, and the reset
pin. End-to-end touch is verified only against a test firmware build with
touch enabled on SDA GPIO7 / SCL GPIO8 — the shipped firmware keeps touch
disabled until the pins are confirmed against the exact board SKU
(PLAN.md Q1).

## Build and test

```sh
cargo test --manifest-path examples/parts/gt911/Cargo.toml
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/gt911/Cargo.toml
```
