---
name: run-firmware
description: Run ESP-IDF firmware on the esp-emu emulator, with no board attached, and get a pass or fail verdict in the exit code. Use to check that a build boots, prints an expected line or answers console input, right after building it, in an agent loop or in CI. Covers ESP32, ESP32-C3, C5, C6, H2, P4, S2, S3 and S31.
---

# Run ESP-IDF firmware on esp-emu

esp-emu runs the same flash image a board would, starting at the chip's mask
ROM. Needs an esp-emu that has `--script` (`esp-emu --help | grep -e --script`;
`esp-emu update` installs the latest) and an ESP-IDF environment for the build.

1. **Install** (Linux x86_64 or arm64, macOS Apple Silicon):

   ```sh
   curl -fsSL https://raw.githubusercontent.com/espressif/esp-emulator/main/install.sh | sh
   ```

2. **Build one flash image.** The emulator takes the merged image, not the
   separate binaries:

   ```sh
   idf.py set-target esp32c3 && idf.py build && idf.py merge-bin
   # writes build/merged-binary.bin; the ELF is build/<project name>.elf
   ```

   The examples below are run on `test_apps/skill_demo` of the esp-emu
   repository (ELF `build/skill_demo.elf`), which prints `demo: ready` and
   answers `status`. Use your own project's lines in their place.

3. **Look at it once.** `--timeout` ends the run; the console is on stdout and
   the emulator's own log on stderr:

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin \
           --elf build/skill_demo.elf --timeout 10s
   ```

4. **Run it as a test.** Write the steps to a file and pass it with `--script`:

   ```yaml
   # boot.yaml
   fail-text: ['Rebooting...', 'abort() was called']
   steps:
     - wait-serial: 'demo: ready'
     - write-serial: 'status\n'
     - wait-serial: { text: 'status: ok', timeout: 2s }
   ```

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin \
           --elf build/skill_demo.elf --timeout 60s --script boot.yaml
   # demo: ready
   # status: ok presses=0 requests=0
   # Script: completed, 3 steps          (exit code 0)
   ```

   | Exit code | Meaning | stderr |
   |---|---|---|
   | 0 | every step done | `Script: completed, 3 steps` |
   | 1 | a step failed, a fail text was printed, or the firmware crashed | `Script: failed at step 3 (wait-serial): ...` |
   | 2 | the script or an argument is wrong | `Error: --script boot.yaml: step 2: ...` |
   | 3 | `--timeout` ran out or the run was interrupted first: no verdict | `Script: timed out at step 1 (wait-serial)` |

   Steps: `wait-serial`, `write-serial`, `delay: 50ms` (emulated time) and
   `control: COMMAND` (`reset`, `sd eject`, `part NAME input KIND`).

5. **Wait for the last line, not the first.** Put a `wait-serial` on the line
   a successful run prints at its end, so a pass means the whole program ran.

## Pitfalls

- **`--exit-on TEXT` with `--timeout` exits 0 either way.** It suits a quick
  look, not a test. Use a script when the exit code matters; the two cannot be
  combined.
- **`--timeout` is time on your computer; `delay` and a step's `timeout` are
  emulated time.** Give `--timeout` room for the whole run. Code 3 means the
  run was cut short, not that the firmware is wrong.
- **`Guru Meditation Error` misses `abort()`, `assert` and `ESP_ERROR_CHECK`.**
  `Rebooting...` is printed by every panic that restarts the chip. With `--elf`
  the emulator also stops at a panic by itself and exits 1 with a backtrace.
- **Firmware that panics on purpose** (a watchdog test) needs
  `--no-panic-intercept`, or the run ends at the first panic.
- **`wait-serial` reads on from the last match.** To see the same line twice,
  wait for it twice. Text printed during a `delay` is not lost; a restart of
  the chip starts the search over. A text that is a number goes in quotes.
- **Wrong `--chip`** stops before boot: `Firmware chip_id mismatch: image has
  0x0005 but emulator is set to 'esp32c6'`.
- **A board with PSRAM or a large flash:** `--psram-size 8M`; the flash size is
  taken from the image.

More: `docs/guides/GETTING-STARTED.md`, `docs/guides/CLI.md` (every flag, exit
codes) and `docs/guides/HOST-INTERFACES.md` (run scripts) in the esp-emu
repository.
