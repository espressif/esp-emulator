---
name: profile-firmware
description: Profile ESP-IDF firmware on the esp-emu emulator. See how much CPU time each FreeRTOS task takes and which functions are hottest, with no Kconfig option, no rebuild and no cost inside the firmware. Use when firmware is slow, a task starves, the CPU load is unexplained, or to check that a change made something faster.
---

# Profile ESP-IDF firmware on esp-emu

The emulator reads the FreeRTOS scheduler state from outside, so the build
under test is the one you ship. Needs esp-emu 1.6 or newer, the merged image
and the ELF of the same build, and `tools/trace-view.py` from the esp-emu
repository (`--print` needs the copy that came with the release that has
`--script`).

The example is run on `test_apps/skill_demo` of the esp-emu repository, whose
`spin 2000` command works in one function for two seconds.

1. **Record a trace.** `--trace` needs `--elf`. A run script makes the work
   the same every time:

   ```yaml
   # spin.yaml
   steps:
     - wait-serial: 'demo: ready'
     - write-serial: 'spin 2000\n'
     - wait-serial: { text: 'spin: done', timeout: 10s }
   ```

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin \
           --elf build/skill_demo.elf --trace run.json --timeout 60s --script spin.yaml
   ```

2. **Read the tables as text:**

   ```sh
   python3 tools/trace-view.py run.json --print
   ```

   ```text
   esp32c3: 2460.65 ms, 186 slices

   TASK                        CPU%    TIME(ms)   SLICES
   spin                      81.06%     1994.63       36
   wifi                      17.28%      425.22       52
   IDLE                       1.31%       32.14        4
   main                       0.24%        6.01       16

   FUNCTION                                         SAMPLES%  SAMPLES
   checksum_block                                     84.14%    77769
   p256_u288_muladd                                    7.21%     6667
   p256_u288_rshift32                                  2.17%     2002
   ```

   The first table is CPU time per task: the `spin` task ran for the 2 s it was
   asked to. The second is where the program counter was when sampled, by
   function, over all tasks: `checksum_block` is the work, and the `p256_*`
   rows are the Wi-Fi handshake's elliptic-curve arithmetic in the `wifi` task.

3. **Look at the timeline** when order matters (who ran before whom): drag
   `run.json` into https://ui.perfetto.dev. One lane per task; a slice edge is
   a context switch. `python3 tools/trace-view.py run.json` serves the same
   tables as a page on `http://localhost:8081`.

4. **Compare before and after.** Run both builds with the same input (a run
   script makes it the same, see the `run-firmware` skill) and compare a task's
   `TIME(ms)`, not its percentage: a percentage moves when any other task
   changes.

5. **Profile one phase.** End the run where the phase ends:

   ```sh
   esp-emu ... --trace run.json --timeout 60s --exit-on 'spin: done'
   ```

## Pitfalls

- **No `--elf`, no trace:** task switches are found through a FreeRTOS symbol.
- **Times are emulated time.** They say how long the chip would take, not how
  long the emulator ran. That is what makes two runs comparable.
- **Short tasks can be missed.** Sampling is every 256 CPU cycles (about 1.6 µs
  at 160 MHz). The trace answers "where did the time go", not "when exactly did
  this switch happen".
- **Few samples in the function table?** `--trace-pc-period 4` samples the
  program counter more often (default 16; 0 turns the table off).
- **A killed or timed-out run still gives a usable trace.**

More: `docs/guides/HOST-INTERFACES.md` (Execution Tracing and Profiling) in the
esp-emu repository.
