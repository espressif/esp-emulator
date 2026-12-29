---
name: find-memory-leaks
description: Find memory leaks in ESP-IDF firmware on the esp-emu emulator, with no rebuild and no heap-tracing option in the firmware. Count the heap blocks one piece of work leaves behind, get the function and source line that allocated them, and turn the check into a test with an exit code. Use when free heap goes down over time, for an out-of-memory crash after hours of running, or to prove a fix stopped a leak.
---

# Find memory leaks on esp-emu

`--heap-trace` makes the emulator follow every block the firmware allocates
and frees (`malloc`, `heap_caps_malloc`, `pvPortMalloc`, `new`) and remember
where it was made. The firmware is not changed and does not slow down. Needs
an esp-emu that has `--heap-trace` (`esp-emu --help | grep -e --heap-trace`),
the merged image and the ELF of the same build.

The example is run on `test_apps/skill_demo` of the esp-emu repository, whose
`note TEXT` command keeps a copy of the text and never frees the one before.

1. **Find the work that leaks.** A leak is memory that one piece of work
   leaves behind every time it is done: a request, a reconnect, a command.
   Pick the one you suspect and a console line that says it is done.

2. **Write the check as a run script.** Do the work once before the mark,
   because what a first call sets up for good is not a leak. Then mark, repeat
   the work, and ask what is left:

   ```yaml
   # leak.yaml
   steps:
     - wait-serial: 'demo: ready'
     - wait-serial: 'net: got ip'     # let startup finish: it allocates too
     - write-serial: 'note warm-up\n'
     - wait-serial: { text: 'note: saved 1', timeout: 2s }
     - control: heap mark
     - write-serial: 'note one\n'
     - wait-serial: { text: 'note: saved 2', timeout: 2s }
     - write-serial: 'note two\n'
     - wait-serial: { text: 'note: saved 3', timeout: 2s }
     - write-serial: 'note three\n'
     - wait-serial: { text: 'note: saved 4', timeout: 2s }
     - control: { command: heap diff, expect: 'leaked=0 ' }
   ```

3. **Run it** with `--heap-trace` and the ELF:

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin --elf build/skill_demo.elf \
           --heap-trace --timeout 60s --script leak.yaml
   ```

   ```text
   Heap diff: 3 blocks live, 14 bytes since the mark
        BYTES   BLOCKS  ALLOCATED AT
           14        3  strdup < save_note < run_command < app_main
   Script: failed at step 12 (control): 'heap diff' answered 'ok leaked=14 blocks=3', expected 'leaked=0 '
   ```

   Exit code 1, and the table names the leak: three repeats, three blocks,
   made by `strdup` called from `save_note`. A row whose block count equals
   the number of repeats is the leak. After the fix the same command exits 0:
   keep the script as the regression test.

4. **Read a row.** The first name is the function that asked for the memory,
   with its source line when the ELF has one; the names after `<` are its
   callers. Library functions that allocate for their caller (`strdup`,
   `cJSON_Parse`, `xQueueCreate`) come first: the bug is in the first function
   of your own code.

5. **No suspect yet?** Let the firmware run and read the table the run ends
   with, which lists every block still allocated:

   ```sh
   esp-emu ... --heap-trace --timeout 60s
   # Heap trace: 952 allocations, 716 frees, peak 75105 bytes; 236 blocks live, 69485 bytes
   #      BYTES   BLOCKS  ALLOCATED AT
   #      24320        6  xTaskCreatePinnedToCore (...) < app_main < ...
   ```

   Most rows are not leaks: tasks, queues and drivers stay for as long as the
   firmware runs. Run twice with different `--timeout` values and compare: a
   row whose blocks grow with time is the one to mark and repeat.

## Pitfalls

- **`leaked=0 ` with the space.** `expect` looks for the text in the reply
  `ok leaked=BYTES blocks=N`; without the space, `leaked=0` would not tell 0
  from a number that starts with 0.
- **A block that is replaced is not a leak.** If each repeat frees the old
  block and makes a new one, `heap diff` shows one block, whatever the number
  of repeats. A cache that fills up to a limit also stops growing: repeat more
  times than the limit before deciding.
- **Mark after startup is over.** Wi-Fi connecting, or a task still starting,
  allocates memory that stays. If the diff lists Wi-Fi or driver functions,
  wait for a later console line before `heap mark`.
- **Wait for the work to finish before `heap diff`.** A request still being
  served holds its buffers. Wait for its last console line, or add a `delay`.
- **Network buffers come and go.** With Wi-Fi up, a few blocks of the network
  stack may be alive at any moment. Rows that do not grow with the repeats are
  noise.
- **The callers after the first may include a wrong one on RISC-V chips.**
  They are found by scanning the stack. The first function of a row, and the
  number of blocks, are exact.
- **Needs `--elf`.** Without it the flag is refused. A firmware that does not
  use the ESP-IDF heap has nothing to follow, and the emulator says so.
- **A chip reset starts the table over,** and `heap diff` then counts from
  the start of the new boot.

More: `docs/guides/HOST-INTERFACES.md` (Heap Tracing, Run Scripts) in the
esp-emu repository.
