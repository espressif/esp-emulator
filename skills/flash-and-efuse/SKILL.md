---
name: flash-and-efuse
description: Run esptool, espefuse and idf.py flash against the esp-emu emulator over a socket, and try eFuse burns that can never be undone on a real chip. Use to test a flashing or provisioning script, a custom MAC or chip-revision eFuse, or any eFuse burn before doing it on hardware.
---

# Flash and burn eFuses on esp-emu

The chip's real mask ROM runs in the emulator, so its download mode answers
esptool as a board does. The eFuses are a file: copy it before a burn and the
burn can be undone. Needs esp-emu 1.6 or newer and an ESP-IDF environment
(`esptool.py`, `espefuse.py`). The commands below were run on ESP32-C3 with
esptool 5.6.

1. **Make an eFuse file.** `--efuse` needs a file that exists. A blank one is
   336 zero bytes (124 on ESP32); the emulator fills in the chip's defaults:

   ```sh
   head -c 336 /dev/zero > efuse.bin
   ```

2. **Start the chip in download mode** with its UART on a TCP port:

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin \
           --efuse efuse.bin --strap-mode 0x02 --uart-tcp 127.0.0.1:5555 &
   ```

   `--strap-mode 0x02` is UART download mode on every chip. `--firmware` may be
   left out for a blank flash.

3. **Point the tools at the socket.** `--before no-reset --after no-reset` are
   required, because a socket carries no reset lines:

   ```sh
   P="-p socket://localhost:5555 --chip esp32c3 --before no-reset --after no-reset"
   esptool.py $P flash_id
   # Chip type: ESP32-C3 (QFN32) (revision v0.3) ... Detected flash size: 2MB
   esptool.py $P write_flash 0x10000 build/skill_demo.bin
   # Wrote 909408 bytes (540761 compressed) at 0x00010000 ... Hash of data verified.
   espefuse.py --port socket://localhost:5555 --chip esp32c3 --before no-reset summary
   ```

4. **Burn an eFuse, safely.** Keep a copy of the file first:

   ```sh
   cp efuse.bin efuse.before.bin
   espefuse.py --port socket://localhost:5555 --chip esp32c3 --before no-reset \
     --do-not-confirm burn_custom_mac aa:bb:cc:dd:ee:ff
   # BURN BLOCK3  - OK (write block == read block)
   kill -INT %1; wait %1     # the emulator writes the eFuse file when it stops
   ```

   Start the emulator again with the same file and the burn is there:
   `espefuse.py ... get_custom_mac` prints
   `Custom MAC Address: aa:bb:cc:dd:ee:ff (OK)`. To undo it,
   `cp efuse.before.bin efuse.bin`.

5. **Run the firmware on the burned chip** to see what it would do:

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin --efuse efuse.bin
   ```

6. **State a chip revision** without burning anything. `tools/make-efuse.py`,
   in the esp-emu repository, writes an eFuse file for a revision:

   ```sh
   python3 tools/make-efuse.py --chip esp32c3 --chip-rev 1.1 -o rev1p1.efuse
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin --efuse rev1p1.efuse
   # I (7) boot: chip revision: v1.1        (v0.3 without the file)
   ```

## Pitfalls

- **`--efuse` with a file that does not exist** stops the emulator at once:
  `Error reading eFuse file`. Make the file first (step 1).
- **The eFuse file is written only when the emulator stops normally:**
  `--timeout`, Ctrl-C, SIGINT or SIGTERM, `--exit-on`. `kill -9` loses the burn.
- **Flash writes are in memory only** unless `--save-state` is given, which
  writes the flash back to the `--firmware` file on exit.
- **One client at a time** on the socket. Wait for one tool to finish before
  the next starts.
- **To restart the chip without restarting the emulator,** add
  `--control-tcp 127.0.0.1:5556` and send `reset`:
  `printf 'reset\n' | nc -N 127.0.0.1 5556` (leave out `-N` on macOS).
- **`espefuse burn_custom_mac` fails on ESP32-C5** (espefuse rejects the
  crystal frequency it computes). The other commands work there.
- **A chip revision cannot be burned with espefuse here:** use
  `tools/make-efuse.py`.

More: `docs/guides/FLASHING.md` (what works on which chip, USB-Serial/JTAG
download mode, `idf.py flash`) and `docs/guides/CLI.md` (Chip Revision, and
flash encryption with `tools/make-encrypted-flash.py`) in the esp-emu
repository.
