# skill_demo: the firmware the agent skills are shown on

One small ESP32-C3 firmware with one of everything the skills under
[`skills/`](../../skills) demonstrate, and the run scripts they use. Each
script is run against this firmware before a release, so what a skill shows
is what the emulator does.

| The firmware has | Console | Used by |
|---|---|---|
| a console that answers commands | `status` prints `status: ok presses=N requests=N` | `run-firmware`, `boot.yaml` |
| a command with a bug | `lookup wifi` prints `lookup: wifi=on`; `lookup volume` crashes on a NULL pointer | `debug-firmware`, `repro.yaml` |
| a command that burns CPU in one function | `spin 2000` runs `checksum_block` for 2 s, then `spin: done` | `profile-firmware`, `spin.yaml` |
| a command that leaks memory | `note TEXT` keeps a copy of TEXT and never frees the one before; prints `note: saved N` | `find-memory-leaks`, `leak.yaml` |
| a Wi-Fi station and an HTTP server | `net: got ip ...`; `GET /hello` answers `hello N` | `test-network-firmware` |
| a button on GPIO 9 | `presses: N` at each press | `test-with-virtual-parts`, `press.yaml`, `board.json` |

Build it in an ESP-IDF environment:

```sh
idf.py set-target esp32c3 && idf.py build && idf.py merge-bin
# build/merged-binary.bin and build/skill_demo.elf
```

`press.yaml` needs `pushbutton.wasm` next to `board.json`: it is in the
release's examples kit (`button/pushbutton.wasm`), or build
[`examples/parts/pushbutton`](../../examples/parts/pushbutton).
