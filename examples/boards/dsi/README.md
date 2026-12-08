# dsi board — virtual MIPI-DSI display

Zero-config board for the `dsi_panel.wasm` part: no pins, no wiring, the
panel takes its size (1280×800, RGB565, VC 0) from the firmware's
`DpiFormat` once the firmware starts streaming.

## Run it (Muse firmware, embedded rev-3 ROM, no `--rom` / `--efuse`)

```sh
esp-emu --chip esp32p4 --firmware ~/workspace/open-solar-esp32-muse.bin \
    --cosim-board examples/boards/dsi/board.json --control-tcp 127.0.0.1:5556
```

Second terminal:

```sh
printf 'part display state\npart display render\n' | nc -N 127.0.0.1 5556
```

Expect `part display state` to show `width=1280 height=800
format=rgba-rows dpi_format=rgb565 on=true`, and `part display render` to
return the full 1280×800 RGBA screen in **one call** (`ok <hex>`), then `ok`
alone while still. `part display input redraw` followed by `part display
render` re-emits the static frame immediately.

## Explicit overrides

```json
"display": { "module": "dsi_panel.wasm",
             "pins": { "W": 1280, "H": 800, "VC": 0, "FORMAT": 1 } }
```

- `W` / `H`: pre-boot geometry hint (defaults 1280 / 800).
- `VC`: DSI virtual channel, 0–3 (default 0).
- `FORMAT`: pre-boot pixel format, `1` = RGB565_LE, `2` = BGR888 (default 1).

The firmware's `DpiFormat` overrides the hint on arrival, so a board that
says 640×480 adapts cleanly to 1280×800 when the firmware starts, and any
size up to 4096×4096 works.

## Build the part first

```sh
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/dsi_panel/Cargo.toml
cp examples/parts/dsi_panel/target/wasm32-unknown-unknown/release/dsi_panel.wasm examples/boards/dsi/
```

## Notes

- One consumer per virtual channel: do not run `dsi-view` on VC 0 at the
  same time as this board — they will fight over the channel.
## Touch (Phase 2)

The board wires a [`gt911`](../../parts/gt911/README.md) part on the
Waveshare ESP32-P4 shared internal I2C bus (SDA GPIO7, SCL GPIO8, address
`0x5D` default, no INT — the driver polls). Tap it from the control
channel:

```sh
printf 'part touch input tap:640,400\npart touch state\n' | nc -N 127.0.0.1 5556
```

Expect `touched=true x=640 y=400` while the finger is down. `dsi-live.py`
forwards pointer taps with `--touch-part touch`. The pins come from
Waveshare's BSPs and board docs, not yet confirmed against the exact board
SKU (PLAN.md Q1), and the shipped Muse firmware keeps touch disabled —
end-to-end taps need a test firmware build with touch enabled on those
pins (see `examples/parts/gt911/README.md`).
