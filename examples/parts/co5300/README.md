# CO5300: an example part that draws a colour screen

A virtual 480 x 480 AMOLED panel driven by a CO5300 over QSPI, written in
Rust. The firmware writes to it with `esp_lcd`'s QSPI panel IO, as the
`esp_lcd_co5300` driver does, and a page or a script reads back what the
screen shows. It is the screen of the [ESP-Mosaico board](../../boards/mosaico/README.md).

## What it models

Each frame on the bus opens with a four-byte word on one data line: an opcode
(`02h` a command with parameters, `32h` a command whose data follows on four
lines, `03h` a read), a zero, the command, a zero. The bytes after it are the
command's parameters or pixels, in as many transfers as the driver cuts them
into while it holds chip select.

| Command | What it does |
|---|---|
| `01h` | Software reset: asleep, off, a black frame buffer. |
| `10h`, `11h` | Sleep in, sleep out. |
| `28h`, `29h` | Display off, on. The panel is dark while off or asleep. |
| `2Ah`, `2Bh` | The column and row window. |
| `2Ch`, `3Ch` | Memory write and its continuation: pixels into the window. |
| `3Ah` | Pixel format: RGB565, or three bytes a pixel. |
| `34h`, `35h` | Tearing effect off, on. |
| `51h` | Brightness, shown in `state`. |

With tearing effect on and the `TE` pin wired, the part pulses `TE` high for
1 ms at the start of each refresh, 60 times a second.

## What it shows and draws

`render` hands out the rows that changed since the last call: an 8-byte
header (first row, row count, width, height, each 16 bits little-endian),
then those rows as RGBA, top to bottom. With nothing changed it hands out
nothing. `state` shows `on`, `brightness`, `te`, and `width=480`,
`height=480`, `format=rgba-rows`.

## What it does not model

- Brightness and the panel's high-brightness mode do not change the picture.
- Reads are answered with zeros, the panel's ID included.
- Rotation and mirroring (`36h`), partial mode, idle mode and scrolling.
- The reset pin. Other commands are accepted and change nothing.

It has no interactions: the firmware is what changes it.

## Wire it

```json
"display": { "module": "co5300.wasm",
             "pins": { "CS": 50, "SCK": 42, "D0": 36, "D1": 51, "D2": 35, "D3": 9, "TE": 43 } }
```

`TE` may be left out.

## Build it

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/co5300.wasm`. `cargo test`
runs its tests without the emulator.
