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

Board entry (once the Waveshare touch I2C pins are known — PLAN.md Q1,
currently unverified, so the entry is **not** in `examples/boards/dsi/`
yet):

```json
"touch": { "module": "gt911.wasm",
           "pins": { "SCL": …, "SDA": …, "INT": … } }
```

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
pin. The firmware's touch is currently disabled (pins unverified), so
end-to-end touch cannot be verified until the Waveshare schematic confirms
the I2C pins, address, and INT/reset wiring.

## Build and test

```sh
cargo test --manifest-path examples/parts/gt911/Cargo.toml
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/gt911/Cargo.toml
```
