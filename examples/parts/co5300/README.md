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
| `20h`, `21h` | Display inversion off, on. Only the displayed RGB values change. |
| `28h`, `29h` | Display off, on. The panel is dark while off or asleep. |
| `2Ah`, `2Bh` | The column and row window. |
| `2Ch`, `3Ch` | Memory write and its continuation: pixels into the window. |
| `36h` | Memory access direction and RGB/BGR order (see below). |
| `3Ah` | Pixel format: RGB565, or three bytes a pixel. |
| `34h`, `35h` | Tearing effect off, on. |
| `51h`, `53h` | Display brightness (DBV) and brightness control (BCTRL, D5). |

With tearing effect on and the `TE` pin wired, the part pulses `TE` high for
1 ms at the start of each refresh, 60 times a second.

## Addressing and evidence

The [CO5300 datasheet](https://download.kamami.pl/p1199750-Co5300_Datasheet.pdf)
§7.5.29 names MY (D7), MX (D6) and RGB (D3) but leaves D5 unnamed.
[Espressif's QSPI driver v2.2.0](https://github.com/espressif/esp-iot-solution/blob/2d289eb1f14431e345b345c3fd6fc299a555d770/components/display/lcd/esp_lcd_co5300/esp_lcd_co5300_spi.c)
uses D5 for `swap_xy`. The [Infineon driver](https://github.com/Infineon/display-amoled-co5300)
targets a different DSI panel. The following observations are specific to
the ESP-Mosaico QSPI screen.

With the cable at the bottom, we drew red/green above blue/yellow, changed
`36h` without redrawing, then wrote a magenta rectangle at columns 140–199,
rows 80–109. The original blocks stayed put. For `00/40/80/C0` the patch
was horizontal in the red/green/blue/yellow quadrants respectively. For
`20/60/A0/E0` it was vertical in those same respective quadrants. D3 alone
immediately exchanged red and blue on the existing picture.

The model therefore advances columns then rows in the logical window,
exchanges x and y for D5, then mirrors physical x for MX and y for MY.
This explains the observed positions and shapes. Exact pixel traversal
within a solid patch was inferred, not measured. RGB order applies at
display time. Hosts receive physical rows and need no rotation.

## Display controls

On ESP-Mosaico we saw brightness changes and inversion without rewriting
pixels. The picture returned after display off/on and after sleep in/out
without a redraw. The part retains RAM in both cases. It also accepts RAM
writes while dark, which the retention test did not check.

Inversion affects output before brightness scaling (datasheet §§7.5.15–16,
7.5.38 and 7.5.40). With BCTRL set, zero DBV gives black and other values
scale RGB by `(DBV + 1) / 256`. This approximates light output in RGBA.
With BCTRL clear the model bypasses scaling and remembers DBV. The probe
used BCTRL set, so the bypass level is a modelling choice.

For compatibility with firmware that skips brightness setup the part starts
at full brightness with BCTRL enabled, as after the Espressif driver's
`53h 20h`, `51h FFh` sequence. This is not a measured reset state. The
datasheet gives DBV reset as zero and lists conflicting defaults for
`53h` (28h in the command table and 00h in the reset table).

## What it shows and draws

`render` hands out the rows that changed since the last call: an 8-byte
header (first row, row count, width, height, each 16 bits little-endian),
then those rows as RGBA, top to bottom. With nothing changed it hands out
nothing. `state` shows `on`, `brightness` (stored DBV), `rendered_brightness`
(level after BCTRL, before blanking), `te`, `width=480`, `height=480` and
`format=rgba-rows`. When `rendered_brightness` is present the RGBA rows
already include brightness. Hosts should skip any further brightness filter.

## What it does not model

- Dimming transitions, optical calibration and high-brightness mode.
- Reads are answered with zeros, the panel's ID included.
- Partial mode, idle mode and scrolling.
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
