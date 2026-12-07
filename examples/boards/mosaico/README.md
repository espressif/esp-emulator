# ESP-Mosaico board: a screen you can touch

The parts of an ESP-Mosaico V1.2 (ESP32-S31) that its firmware needs to show
its screen and take a touch, wired as on the board:

| Part | What it is | Pins |
|---|---|---|
| [`co5300`](../../parts/co5300) | the 480 x 480 AMOLED screen, on QSPI | CS 50, SCK 42, D0-D3 36/51/35/9, TE 43 |
| [`cst9220`](../../parts/cst9220) | the touch panel, on I2C | SCL 3, SDA 56, INT 6 |
| [`bq27220`](../../parts/bq27220) | the battery fuel gauge, on the same I2C bus | SCL 3, SDA 56 |
| [`es8311`](../../parts/es8311) | the audio codec: speaker and microphone on I2S, set up on the same I2C bus at 0x19 | SCL 3, SDA 56, to the codec 52, from it 40, amplifier 45 |
| [`bmi270`](../../parts/bmi270) | the motion sensor, on the same I2C bus at 0x69 | SCL 3, SDA 56 |
| [`mosaico_interact`](../../parts/mosaico_interact) | an interaction module in the left slot | SCL 1, SDA 0, keys 13 and 12, PIR 4, LDR 53 |

The board's serial NAND flash is not a part: it is the emulator's own
`--nand FILE,cs=23`.

The examples kit has this board's file and its parts, built, and the
camera module's sensor beside them, but no firmware: that is not in this
repository. Build the firmware from the ESP-Mosaico BSP or the Vibe Mode
project, with the ESP-IDF commit that project names.

## Run it

In a checkout, build the six parts (each part's README says how) and put
the `.wasm` files beside `board.json`; the kit has them there. The firmware checks the board revision in eFuse
`USER_DATA`, so give it an eFuse file with the bytes `02 01` there (0x0102, a
V1.2 board); a blank eFuse stops with "Unsupported hardware version".

```sh
python3 -c "b = bytearray(348); b[0x50:0x52] = b'\x02\x01'; open('efuse.bin', 'wb').write(b)"
```

```sh
esp-emu --chip esp32s31 --firmware merged_flash.bin --efuse efuse.bin \
    --nand nand.img,cs=23 --console uart0 \
    --cosim-board board.json --control-tcp 127.0.0.1:5556
```

`--console uart0` shows each log line once: the firmware logs to UART0 and to
USB as well. In a second terminal, touch the screen and press a module key:

```sh
printf 'part touch input tap:240,240\n' | nc -N 127.0.0.1 5556
printf 'part interact input press:l\n' | nc -N 127.0.0.1 5556
```

`part display render` returns the rows of the screen that changed, as the
[display's README](../../parts/co5300/README.md) describes.

## What to expect

- The Vibe Mode firmware shows its first-run screens, then its home screen,
  and answers touches. It does not use the interaction module.
- The BSP's `interaction_board_demo` finds the module in the left slot and
  shows its two keys (read through the chip's touch sensor), its motion
  sensor and its light sensor.

- The BSP's `audio_loopback` plays back what the microphone hears: feed it
  a 48 kHz mono WAV file with `--part-wav-in codec=said.wav` and record the
  speaker with `--part-wav codec=played.wav`.
- The BSP's `imu_gesture` names a tilt, a flip and a shake:
  `part imu input tilt:60,0`, `part imu input tilt:180,0` (face down),
  `part imu input shake`.

Not on this board yet: the magnetometers, the vibration motor, and the
modules other than the interaction module. The camera module's sensor is
the [`sc101iot`](../../parts/sc101iot) part; its README shows the board
entries and the two commands that put a camera module in the slot.
