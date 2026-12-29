---
name: test-with-virtual-parts
description: Test ESP-IDF firmware that reads buttons, sensors, encoders or drives displays, LEDs and servos, on the esp-emu emulator with virtual parts wired to the chip's pins. Press a button, change a sensor's temperature, read back what an LED or screen shows, all from a test with a pass or fail exit code. Use for GPIO, I2C, SPI, UART, PWM and ADC firmware when no board is attached, including long press, debounce and sensor-threshold tests.
---

# Test firmware with virtual parts on esp-emu

A part is a small WebAssembly module that plays a component: the firmware's
own driver talks to it over the pins and does not know it is virtual. Needs an
esp-emu that has `--script` (`esp-emu --help | grep -e --script`).

1. **Get the parts.** The release's examples kit has ready boards, each with
   its parts and a firmware to try:

   ```sh
   # esp-emu-<version>-examples.tar.gz from
   # https://github.com/espressif/esp-emulator/releases/latest
   tar -xzf esp-emu-*-examples.tar.gz && ls esp-emu-*-examples/
   ```

   Parts in the repository's `examples/parts/`: push button, rotary encoder,
   potentiometer, NTC, SHT31, DHT22, TMP123, MH-Z19B, SSD1306 display, WS2812
   strip, servo, 74HC595, IR receiver, I2S microphone and amplifier, cameras.

2. **Write the board file.** It names each part and wires its pins to GPIOs:

   ```json
   { "parts": {
       "button": { "module": "pushbutton.wasm", "pins": { "A": 9 } },
       "sensor": { "module": "sht31.wasm", "pins": { "SCL": 6, "SDA": 5 } }
   } }
   ```

   `module` is a file next to the board file. The start-up log confirms the
   wiring: `part button (pushbutton) attached: wired A=GPIO9; drives GPIO 9`.

3. **Drive the parts from a run script.** This one is run on
   `test_apps/skill_demo` of the esp-emu repository, which counts presses of a
   button on GPIO 9:

   ```yaml
   # press.yaml
   fail-text: ['Rebooting...']
   steps:
     - wait-serial: 'demo: ready'
     - control: part button input press
     - wait-serial: { text: 'presses: 1', timeout: 1s }
     - control: { command: part button state, expect: pressed=true }
     - delay: 3s                              # a long press, on the chip's clock
     - control: part button input release
     - control: { command: part button state, expect: pressed=false }
     - write-serial: 'status\n'
     - wait-serial: { text: 'status: ok presses=1', timeout: 2s }
   ```

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin --elf build/skill_demo.elf \
           --cosim-board board.json --timeout 60s --script press.yaml
   # presses: 1
   # status: ok presses=1 requests=0
   # Script: completed, 9 steps      (exit 0; 1 a step failed, 3 --timeout came first)
   ```

   A wrong expectation names itself: `Script: failed at step 4 (control):
   'part button state' answered 'ok pressed=false', expected 'pressed=true'`.

   | Command | What it does |
   |---|---|
   | `part NAME input KIND` | an interaction the part defines: `press`, `release`, `warmer` |
   | `part NAME input set:QUANTITY=VALUE` | set a measured value: `set:temperature=30.5` |
   | `part NAME state` | what the part shows, as `ok key=value ...`; check it with `expect` |
   | `part list` | the parts on the board |

4. **Stress it.** A script has no loops; generate one:

   ```sh
   { echo "steps:"; echo "  - wait-serial: 'demo: ready'"
     for i in $(seq 500); do
       echo "  - control: part button input press"
       echo "  - delay: 20ms"
       echo "  - control: part button input release"
       echo "  - delay: 20ms"
     done
     echo "  - wait-serial: { text: 'presses: 500', timeout: 2s }"; } > soak.yaml
   ```

5. **Check what a screen shows.** `part NAME screenshot` answers with the
   screen's size and a checksum of its pixels, the same whenever the picture
   is the same, and with a file name also writes the picture as a PNG.

   A checksum belongs to one picture: get yours from a first run. Put any
   value in `expect`; the failure message quotes the real one
   (`answered 'ok 128x64 crc32=49c5be5e'`). Look at the PNG once to see that
   the screen is right, then put that value in the script.

   The example runs in the `oled/` folder of the examples kit (an SSD1306
   screen and a button, firmware `oled_button-esp32c3.bin`). Its two
   checksums are the screens that firmware draws, not values to copy:

   ```yaml
   # screen.yaml
   steps:
     - wait-serial: 'BUTTON: ready'
     - control: { command: part oled screenshot ready.png, expect: 'crc32=49c5be5e' }
     - control: part button input press
     - wait-serial: { text: 'BUTTON: pressed', timeout: 1s }
     - control: part button input release
     - wait-serial: { text: 'BUTTON: released', timeout: 1s }
     - control: { command: part oled screenshot pressed.png, expect: 'crc32=a026fa16' }
   ```

   ```sh
   esp-emu --chip esp32c3 --firmware oled_button-esp32c3.bin \
           --cosim-board board.json --timeout 60s --script screen.yaml
   # Script: completed, 7 steps
   ```

6. **By hand, while it runs:** add `--control-tcp 127.0.0.1:5556` and type the
   same `part ...` lines into `nc 127.0.0.1 5556`.

## Pitfalls

- **A wrong pin name is not an error.** Names are case-sensitive, and a pin the
  part does not have stays unwired. If nothing happens, read the attach line:
  `drives no pin` means the name was wrong.
- **A wrong input name is not an error either:** `part button input pres`
  answers `ok` and the part ignores it. Check the effect with `part NAME state`
  or a `wait-serial`.
- **An I2C scan also finds 0x50.** The emulator has a built-in EEPROM there on
  ports no part is wired to. A port a part is on answers with parts alone.
- **A device with no part?** `--i2c-dev 0:0x20` puts a plain register device at
  an I2C address, enough for a driver's init to pass.
- **`delay` is the chip's time,** so a 3 s hold is 3 s to the firmware however
  fast the emulator runs.
- **A screenshot is exact.** One pixel of difference is another checksum, so
  wait for the console line that says the drawing is done, and do not
  screenshot a screen that shows the time or an animation.
- **`screenshot` works for parts that state their size and layout:** the
  SSD1306 and CO5300 screens of the kit. Another part answers
  `err: ... not a screen`.

More: `docs/guides/PARTS.md` (every part, wiring each bus, writing your own
part) in the esp-emu repository.
