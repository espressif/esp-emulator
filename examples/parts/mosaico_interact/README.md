# ESP-Mosaico interaction module: an example part

The interaction module of an ESP-Mosaico, as a virtual part. A Mosaico finds
what is plugged into a slot by reading the module's identity EEPROM. This part
is that EEPROM, and the module's two keys, motion sensor and light sensor.

## What it models

- **Identity EEPROM** on I2C, a 24C02: 134 bytes that say "interaction
  module" (board type 0x16), with the three checksums the module manager of
  the Mosaico BSP checks. Address 0x50 is the left slot; give `"addr": 81`
  (0x51) in the board file for the right slot.
- **Two keys**, `KEY_L` and `KEY_R`. A held key pulls its pad low. The
  firmware reads that as a touch on a touch-sensor channel, or as a key to
  ground when it uses the pads as GPIOs.
- **Motion sensor**, `PIR`: high while there is motion.
- **Light sensor**, `LDR`: a voltage from 0 to 3.3 V on an ADC pad.

Not modelled: the six WS2812 LEDs and the infrared transmitter. Wire a
[`ws2812`](../ws2812) part to the LED pin to see the LEDs.

## Wire it

For the left slot of an ESP-Mosaico V1.2:

```json
"interact": { "module": "mosaico_interact.wasm",
              "pins": { "SCL": 1, "SDA": 0, "KEY_L": 13, "KEY_R": 12, "PIR": 4, "LDR": 53 } }
```

For the right slot the pins are `KEY_L` 11, `KEY_R` 10, `PIR` 5, `LDR` 46, and
the address is 81. A pin left out is not connected. To identify another module
before the firmware probes the slot, pass `"params": { "type": "7" }` (a JSON
string in decimal or `0x` hex, `1`–`255`) in the board file or `PartConfig`.

## Use it

| Input | What happens |
|---|---|
| `press:l`, `release:l` | hold and let go of the left key |
| `press:r`, `release:r` | the same for the right key |
| `motion:on`, `motion:off` | the motion sensor's output |
| `set:light=<percent>` | the light on the sensor, 0 to 100 |
| `set:type=<number>` | another module in the slot: the EEPROM then names that board type, such as 7 for the camera module. The firmware sees it at its next read, usually its next start. Only the identity changes: the keys and sensors stay on their pads. `set:type=22` is the interaction module again |

From the command line, with `--control-tcp`: `part interact input press:l`.

## Build it

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/mosaico_interact.wasm`.
`cargo test` runs its tests without the emulator.
