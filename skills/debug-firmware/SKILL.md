---
name: debug-firmware
description: Debug ESP-IDF firmware on the esp-emu emulator, with no board or JTAG probe. Read a symbolised crash backtrace, reproduce the bug with scripted console input, find a hang, attach GDB to the running firmware. Use for a panic, Guru Meditation Error, abort, assert, watchdog reset, boot loop, hang, or a value that is wrong with no crash.
---

# Debug ESP-IDF firmware on esp-emu

The emulator runs the real flash image and can stop it at any instruction, so
the same input gives the same crash. Needs an esp-emu that has `--script`
(`esp-emu --help | grep -e --script`), the merged image and the ELF of the same
build (`idf.py build && idf.py merge-bin`; a rebuild moves every address).

The examples are run on `test_apps/skill_demo` of the esp-emu repository,
whose `lookup` command crashes on a key it does not know.

1. **Make it reproduce.** Write the input that triggers the bug as a run
   script, so every run takes the same path:

   ```yaml
   # repro.yaml
   steps:
     - wait-serial: 'demo: ready'
     - write-serial: 'lookup wifi\n'
     - wait-serial: { text: 'lookup: wifi=on', timeout: 2s }
     - write-serial: 'lookup volume\n'
     - wait-serial: { text: 'lookup: volume=', timeout: 2s }
   ```

2. **Read the crash.** Pass the ELF. The emulator stops at the first panic,
   prints the cause and a backtrace on stderr, and exits with code 1. There is
   no `addr2line` step:

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin \
           --elf build/skill_demo.elf --timeout 60s --script repro.yaml
   ```

   ```text
   Firmware abort: Load access fault
   CPU fault at PC=0x42011CD6 after 80242515 cycles
   Backtrace:
     #0  0x42011cd6 in print_setting () at main/main.c:64
     ...
     #28 0x42011de8 in run_command () at main/main.c:167
     #30 0x42012088 in app_main () at main/main.c:211
   ```

   Frame `#0` is where it faulted. The frames below it are found by scanning
   the stack, so the list also holds the panic handler's own frames and stale
   return addresses: read it for the functions of your code, in order.

   Exit code 1 is the bug. After the fix the same command exits 0: keep the
   script as the regression test.

3. **A hang, not a crash?** Record where the time goes and read it as text
   (`tools/trace-view.py` is in the esp-emu repository):

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin \
           --elf build/skill_demo.elf --trace run.json --timeout 15s
   python3 tools/trace-view.py run.json --print
   ```

   One task near 100 % with one function at the top of the second table is a
   loop that never ends. Nearly everything in `IDLE` means the firmware waits
   for something that does not come. `Task watchdog got triggered` in the
   console names the starved tasks.

4. **Attach GDB** when a value is wrong before anything crashes. Start the
   emulator held at reset, let a script type the input, and run GDB in batch
   mode so the command returns:

   ```sh
   printf 'steps:\n  - wait-serial: "demo: ready"\n  - write-serial: "lookup wifi\\n"\n  - delay: 30s\n' > drive.yaml
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin --elf build/skill_demo.elf \
           --gdb 1234 --gdb-halt --timeout 120s --script drive.yaml &
   riscv32-esp-elf-gdb build/skill_demo.elf -batch -ex 'target remote :1234' \
     -ex 'break print_setting' -ex 'continue' -ex 'bt' -ex 'info args'
   kill -INT %1
   ```

   ```text
   Breakpoint 1, print_setting (key=key@entry=0x3fc9dbbf "wifi") at main/main.c:62
   #0  print_setting (key=key@entry=0x3fc9dbbf "wifi") at main/main.c:62
   #1  0x42011de8 in run_command (line=line@entry=0x3fc9dbb8 "lookup") at main/main.c:167
   #2  0x42012088 in app_main () at main/main.c:211
   key = 0x3fc9dbbf "wifi"
   ```

   `break esp_system_abort` stops at every `abort()`, `assert` and
   `ESP_ERROR_CHECK` failure. A panic or CPU fault with GDB attached stops the
   target with `SIGSEGV` instead of ending the run. On a dual-core chip each
   core is a GDB thread (`info threads`, `thread 2`).

## Pitfalls

- **Without `--elf` there is no backtrace** and the emulator does not stop at
  the panic: the firmware's own handler prints its register dump and restarts
  the chip.
- **Wrong GDB:** `Remote 'g' packet reply is too long` means the GDB does not
  match the chip. ESP32 uses `xtensa-esp32-elf-gdb`, ESP32-S2
  `xtensa-esp32s2-elf-gdb`, ESP32-S3 `xtensa-esp32s3-elf-gdb`, every other chip
  `riscv32-esp-elf-gdb`.
- **Start the emulator before GDB.** `--gdb-halt` holds the chip at its reset
  vector until GDB connects; without it the firmware is already running.
- **`--timeout` counts while GDB holds the target.** Give a debug session a
  long one; when it runs out GDB reports `Remote connection closed`.
- **Breakpoints work in flash-mapped code** as well as in RAM.
- **Firmware that panics on purpose** needs `--no-panic-intercept`, or the run
  ends at the first panic.
- **A boot loop** shows as the boot banner again and again. Add
  `fail-text: 'Rebooting...'` to the script to end the run at the first one.
- **More log:** `RUST_LOG=info` (or `debug`) makes the emulator say what it
  does, on stderr; the firmware's console stays on stdout.

More: `docs/guides/CLI.md` (Debugging) and `docs/guides/HOST-INTERFACES.md` in
the esp-emu repository.
