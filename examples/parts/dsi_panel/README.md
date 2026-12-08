# dsi_panel — virtual MIPI-DSI display

A `.wasm` part that models a DPI video-stream panel (the Waveshare
10.1-inch 1280×800 display the OpenSolarPi ESP32 firmware drives): it holds
a native-format framebuffer, tracks disjoint dirty rows in a bitset, and
writes RGBA bands zero-copy into the shared buffer via
`Device::render_into`.

## Render layout

`part_render` returns one band per call:

```
u16 first_row | u16 row_count | u16 width | u16 height | row_count * width * 4 RGBA bytes
```

`format=rgba-rows` in `part_state`. A still screen returns nothing (`ok`
alone). A full 1280×800 redraw is **one call** (4,096,008 bytes ≤ the
4,194,312-byte buffer); larger panels band cleanly (1920×1080 in 2 calls).
Partial updates emit only their dirty rows — a 40-row top bar plus a 40-row
bottom footer is two ~205 KB bands, never the 4.1 MB bounding box.

## State keys

| Key | Meaning |
|---|---|
| `on` | Display on (`DISPON`, default true) |
| `asleep` | Sleep (`SLPIN`, default false) |
| `streaming` | DPI stream running (last `DpiFormat`) |
| `width` / `height` | Current geometry, from `DpiFormat` |
| `format` | Always `rgba-rows` (the render layout) |
| `dpi_format` | Incoming format: `rgb565` or `bgr888` |
| `vc` | Claimed DSI virtual channel |
| `frames` | Distinct `DpiRows.frame` values seen |
| `rows_events` | `DpiRows` events received |

## Inputs

| Input | Effect |
|---|---|
| `redraw` | Mark every row dirty: the next `render` re-emits the full current screen (late-attaching viewers, reconnects) |

## Board settings

All optional; omit `pins` entirely and it works out of the box.

| Pin | Default | Meaning |
|---|---|---|
| `W` / `H` | 1280 / 800 | Pre-boot geometry hint |
| `VC` | 0 | DSI virtual channel |
| `FORMAT` | 1 | Pre-boot pixel format: `1` = RGB565_LE, `2` = BGR888 |

The firmware's `DpiFormat` is authoritative and overrides the hint on
arrival; any size up to 4096×4096 with a framebuffer ≤ 32 MiB works.
Invalid dimensions or an unknown pixel format are ignored.

## Behaviour

- Defaults to `on = true, asleep = false`: a pure-DPI firmware sends zero
  `DsiCommand`s, and the panel must display as soon as `DpiFormat` /
  `DpiRows` arrive. DCS `SLPIN` / `SLPOUT` (`0x10` / `0x11`) and `DISPOFF` /
  `DISPON` (`0x28` / `0x29`) are still honoured when a firmware does send
  them — but only from DCS write data types (`0x05`, `0x15`, `0x39`);
  generic writes and reads are never misread as DCS opcodes, and unknown
  opcodes change nothing.
- `DpiRows` are diffed against the framebuffer: only rows whose bytes
  actually changed get a dirty bit, so re-sending an identical frame costs
  zero redraws. A chip reset does not drop state — the emulator re-sends
  the first post-reset frame whole.
- `streaming = false` keeps the last frame; the glass is not cleared.
- Off / asleep renders opaque black (`0xFF000000`) and waking restores the
  held pixels.

## What it does not model

Brightness, rotation, TE pin, backlight/reset GPIOs. Panel reads are
answered with zeros by the emulator, as for every part.

## Performance

- Full 1280×800 RGB565→RGBA `render_into`: **< 2 ms** in release
  (unit benchmark in `src/lib.rs`, run by `cargo test --release`).
- Zero heap allocations in `on_dsi_event` / `render_into` once `DpiFormat`
  is established; ~6.2 MB total WASM RAM at 1280×800 (2.0 MB native fb +
  4.0 MB shared buffer).

## Build and test

```sh
cargo test --manifest-path examples/parts/dsi_panel/Cargo.toml
cargo test --release --manifest-path examples/parts/dsi_panel/Cargo.toml
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/dsi_panel/Cargo.toml
cp examples/parts/dsi_panel/target/wasm32-unknown-unknown/release/dsi_panel.wasm examples/boards/dsi/
```
