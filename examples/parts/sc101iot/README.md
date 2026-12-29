# SC101IOT: the camera sensor of an ESP-Mosaico

A virtual SmartSens SC101IOT camera sensor on the chip's DVP bus, written in
Rust. It is the sensor of an ESP-Mosaico's camera module. The firmware
probes it and programs it over SCCB as `esp_cam_sensor`'s SC101IOT driver
does, and the chip's DVP receiver takes its frames. It is the
[OV2640 part](../ov2640/README.md) with another sensor's registers; to start
a part of your own, copy the simpler [push button](../pushbutton/README.md).

## What it models

SCCB is I2C at address `0x68` with 8-bit registers in pages: register `0xF0`
picks the page, so `0x31F7` below is register `0xF7` of page `0x31`.

| Register | What the part does with it |
|---|---|
| `0x31F7`, `0x31F8` | The chip ID: `0xDA`, `0x4A` |
| `0x3100` bit 0 | Set: the sensor is awake and sends frames. The driver sets it when the stream starts |
| `0x3103` bit 0 | Written as 1: a soft reset, every register back to 0 |
| `0x0170` to `0x0175` | The output window inside the 1280 x 720 array: the low bytes of the first and last column, both high nibbles, then the same for the rows. A window larger than the array is no output |
| `0x0179` | The YUV422 byte order: `0x02` UYVY, `0x00` YUYV |

Every other register keeps what the firmware wrote and reads it back. Once
the sensor is awake with a window and the chip's receiver captures, the part
sends a frame of that window in that byte order, 15 a second: the last
picture it was shown in that mode, else eight colour bars (white, yellow,
cyan, green, magenta, red, blue, black). It asks to be shown an RGB888
picture of the window's size (`part_video_format`) and makes it into the
mode's layout. It refuses, saying why, a picture of another size or one made
for a mode the firmware has since left. A picture comes in whole, so its
buffer is 3 MiB: RGB888 of the full 1280 x 720.

## What it does not model

- A scene: what it sends is the picture it was shown, or the bars.
- The rate the clock and timing registers set: the part runs at 15 frames a
  second, or what `set:fps=` asks. The driver's 25 frames a second modes
  arrive at 15.
- The power-down pin, the test pattern, mirroring, exposure and the
  image-quality registers.

## Interactions

| Name | What it does |
|---|---|
| `set:fps=<n>` | The frame rate, from 1 to 60 a second. |

It shows `format` (the fourcc, or `none` while it sleeps or has no window),
`width`, `height`, `fps`, `capturing`, `frames`, the frames sent whole, and
`shown`, the bytes of the last picture it was shown.

## Show it a picture

On the command-line emulator's control channel, `part camera video-format`
answers what it wants (`ok 1280 720 UYVY 15`), and `part camera video FILE`
shows it the picture in `FILE`, RGB888 of that size (`ok`, or `err:` and why
not). `--part-video camera=SRC` streams pictures to it from a JPEG file, a
folder of them, an MJPEG file or an MJPEG stream on stdin. In a page, the
worker's `video_format` and `video_in` messages do the same.

## Build it

You need Rust (<https://rustup.rs>) and its WebAssembly target:

```sh
rustup target add wasm32-unknown-unknown
```

Then, in this directory:

```sh
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/sc101iot.wasm`.
`cargo test` runs the part's own tests on your computer, without the
emulator.

## Put it on a board

A board file entry for `esp-emu --cosim-board`, with a camera module in the
left slot of an ESP-Mosaico V1.2 (ESP32-S31):

```json
"camera": { "module": "sc101iot.wasm", "pins": {
    "SIOC": 1, "SIOD": 0, "PCLK": 17, "VSYNC": 55, "HREF": 19,
    "D0": 16, "D1": 15, "D2": 33, "D3": 4, "D4": 14, "D5": 12, "D6": 18, "D7": 13 } }
```

The firmware looks for the sensor only after it has found a camera module
in the slot. A [`mosaico_interact`](../mosaico_interact/README.md) part on
the same two I2C pins stands in for the module's identity EEPROM, with
`"params": { "type": "7" }` so the EEPROM names a camera module before the
firmware probes the slot:

```json
"interact": { "module": "mosaico_interact.wasm", "pins": { "SCL": 1, "SDA": 0 },
              "params": { "type": "7" } }
```

Give it only those two pins, since the camera's data bus uses the pads of
the interaction module's keys and sensors. To switch the module type on a
running board instead, send `part interact input set:type=7` and `reset` on
the control channel.

Without `PCLK`,
`VSYNC` and all eight data pins the part is not on a camera bus; without
`SIOC` and `SIOD` the firmware cannot reach it.
