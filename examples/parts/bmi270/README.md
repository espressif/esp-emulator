# BMI270: an example part somebody tilts

A virtual Bosch BMI270 motion sensor (accelerometer and gyroscope) on I2C,
written in Rust. The firmware drives it as Bosch's BMI2 API does, and a page
or a script says how the board is held. It is the motion sensor of the
[ESP-Mosaico board](../../boards/mosaico/README.md).

## What it models

- **Start-up.** The chip ID (`24h`), the soft reset, and the configuration
  file upload: the file's bytes are not kept, and the sensor reports that it
  took the file once the firmware says the upload is complete.
- **Data.** Acceleration and rotation as three 16-bit axes each, scaled to
  the ranges the firmware picked (2 to 16 g, 125 to 2000 degrees a second),
  with the data-ready bits always set.
- The other registers read back what was written.

## Use it

| Input | What happens |
|---|---|
| `tilt:<x>,<y>` | the board tilted by these angles in degrees: gravity moves between the axes. X is -180 to 180, and `tilt:180,0` is the board face down; Y is -90 to 90 |
| `flat` | lying flat, face up: 1 g on Z |
| `shake` | half a second of shaking: 2.5 g at 10 Hz, mostly on X |
| `set:ax=<g>`, `set:ay=`, `set:az=` | one axis of acceleration, in g |
| `set:gx=<dps>`, `set:gy=`, `set:gz=` | one axis of rotation, in degrees a second |

From the command line, with `--control-tcp`: `part imu input tilt:60,0`.
`state` shows the six values, `shaking` and `configured`.

## What it does not model

- The features the configuration file adds: step counter, wrist gestures,
  any-motion and no-motion. Firmware that finds gestures from the raw data
  itself works.
- The interrupt pins, the FIFO, and the auxiliary interface.
- Noise and offsets: a board lying flat reads exactly 1 g.

## Wire it

```json
"imu": { "module": "bmi270.wasm", "addr": 105, "pins": { "SCL": 3, "SDA": 56 } }
```

Without `addr` it answers at 0x68.

## Build it

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/bmi270.wasm`. `cargo test`
runs its tests without the emulator.
