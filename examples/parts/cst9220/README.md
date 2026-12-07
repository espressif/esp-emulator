# CST9220: an example part somebody touches

A virtual CST9220 capacitive touch controller on I2C, written in Rust. The
firmware reads it with the `esp_lcd_touch_cst9220` driver, and a page or a
script puts a finger on the panel. It is the touch panel of the
[ESP-Mosaico board](../../boards/mosaico/README.md).

## What it models

The controller answers at 0x5A, or at the address the board gives it. A write
of two bytes addresses a register, and a read returns its bytes:

| Register | What it holds |
|---|---|
| `D000h` | The touch report: one finger with 12-bit coordinates, or a release. The driver acknowledges it by writing `ABh` after the address. |
| `D1F8h` | The resolution, 480 x 480. |
| `D1FCh` | The check code. |
| `D204h` | The project and chip IDs the driver checks. |

With the `INT` pin wired, the part pulls it low for 2 ms for each new report,
and again every 16 ms while a finger stays down.

## Use it

| Input | What happens |
|---|---|
| `down:X,Y` | a finger goes down at (X, Y) |
| `move:X,Y` | the finger moves |
| `up` | the finger lifts. A press stays down for at least 50 ms of emulated time, as a finger does, so the firmware reads it before the release. A new `down` before then takes the press over |
| `tap:X,Y` | a finger down, and up again 120 ms later |

From the command line, with `--control-tcp`: `part touch input tap:240,240`.
`state` shows `touched`, and `x` and `y` while a finger is down.

## What it does not model

- More than one finger, gestures, and the pressure value.
- The reset pin, the sleep modes and the firmware update commands.
- Any register other than the four above reads as zeros.

## Wire it

```json
"touch": { "module": "cst9220.wasm", "pins": { "SCL": 3, "SDA": 56, "INT": 6 } }
```

`INT` may be left out for a firmware that polls.

## Build it

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/cst9220.wasm`. `cargo test`
runs its tests without the emulator.
