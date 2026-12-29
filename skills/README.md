# esp-emu agent skills

Skills that teach an AI coding agent (Claude Code, Cursor, Codex, Copilot and
others) to run, test, debug and profile ESP32 firmware on the
[esp-emu](https://github.com/espressif/esp-emulator) emulator, with no board
attached. One folder per skill, each a `SKILL.md` in the open
[Agent Skills](https://agentskills.io/specification) format.

| Skill | Use it to |
|---|---|
| [`run-firmware`](run-firmware/SKILL.md) | Run an ESP-IDF build and get a pass or fail verdict from its console output |
| [`debug-firmware`](debug-firmware/SKILL.md) | Read a crash backtrace, reproduce the bug with scripted input, attach GDB without a probe |
| [`find-memory-leaks`](find-memory-leaks/SKILL.md) | Count the heap blocks a piece of work leaves behind and get the function that allocated them, with no rebuild |
| [`profile-firmware`](profile-firmware/SKILL.md) | Find which task and function the CPU time goes to, with no change to the firmware |
| [`test-network-firmware`](test-network-firmware/SKILL.md) | Test a Wi-Fi or Ethernet firmware's servers and clients from the host, with no network setup |
| [`flash-and-efuse`](flash-and-efuse/SKILL.md) | Run esptool and espefuse against the emulator, and try eFuse burns that cannot be undone on a chip |
| [`test-with-virtual-parts`](test-with-virtual-parts/SKILL.md) | Put buttons, sensors and displays on the pins and drive them from a test |

## Install

**Claude Code, as a plugin** (all skills, as `/esp-emu:<skill>`):

```text
/plugin marketplace add espressif/esp-emulator
/plugin install esp-emu@esp-emulator
```

**Claude Code, one project:** copy `skills/<name>/` into the project's
`.claude/skills/`, or into `~/.claude/skills/` for every project.

**Any other agent:** copy the folder to where that agent loads skills from, or
paste the body of `SKILL.md` into the instructions file it reads
(`AGENTS.md`, `.cursorrules`, `copilot-instructions.md`).

The examples in the skills are run on one small firmware,
[`test_apps/skill_demo`](../test_apps/skill_demo), which holds the run scripts
they show.

Each skill says which esp-emu version it needs. `esp-emu --version` prints
yours and `esp-emu update` installs the latest.
