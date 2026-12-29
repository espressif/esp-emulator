# ESP-Hosted (P4 ↔ C5/C6 SDIO) Emulation

Run the [ESP-Hosted MCU](https://github.com/espressif/esp-hosted-mcu) demo
end-to-end inside ESP-EMU: an ESP32-P4 host (no native Wi-Fi/BLE) talks
over SDIO to an ESP32-C6 slave that brings up Wi-Fi + BLE on the host's
behalf. Two emulator processes are bridged through a Unix-domain stream
socket — no real hardware required. An ESP32-C5 can be the slave in place
of the C6 (see [C5 as the slave](#c5-as-the-slave)).

The two chips also run in one browser tab, joined over the co-simulation
bus: see [In a browser](#in-a-browser).

## Overview

ESP-Hosted is Espressif's protocol for using a wireless co-processor over
SDIO/SPI/UART. ESP-EMU emulates the SDIO transport between the two MCUs:

```
  P4 instance (peer_data_example)         C6 instance (network_adapter)
  ┌─────────────────────────────┐         ┌─────────────────────────────┐
  │ peer_data app               │         │ Wi-Fi / BLE stack           │
  │   ↕ esp_hosted_*            │         │   ↕ slave RPC handler       │
  │ SDMMC host driver           │         │ SDIO slave driver           │
  │   ↕                         │         │   ↕                         │
  │ Synopsys MSHC + IDMAC model │         │ SLC / SLCHOST model         │
  │   (host-side SDIO bridge)   │         │   (slave-side SDIO model)   │
  └────────── Unix SOCK_STREAM ─┴─────────┴── (SDIO transport) ─────────┘
```

The bridge carries framed CMD52 / CMD53 / INT_RAISE messages. CMD52
exchanges run inline; CMD53 chains are walked through guest IDMAC
descriptors so DMA scatter-gather works exactly as on real silicon. DAT1
(the SDIO IO interrupt line) is mirrored onto the pad the firmware routes
to slot 1's DATA1 input (GPIO 15 on the P4 Function EV Board) so IDF's
`gpio_get_level()` fast-path drains queued packets without a syscall.

## Prerequisites

- ESP-IDF v5.5 or newer environment sourced
  (`source $IDF_PATH/export.sh`).
- `esp-hosted-mcu` checked out for the firmware sources. Either:
  - Add it as a managed component to your project, or
  - Clone `https://github.com/espressif/esp-hosted-mcu` and follow its
    `examples/` README.
- `esp-emu` installed and on your `PATH`

## Build the firmware images

You need two firmware images: the **slave** (C6) and the **host** (P4).

### C6 slave: `network_adapter`

The standard ESP-Hosted slave firmware. It exposes SDIO endpoints and
runs Wi-Fi + BLE locally on the C6 on the host's behalf.

```sh
cp -r <esp-hosted-mcu>/slave /tmp/hosted_c6_build
cd /tmp/hosted_c6_build
idf.py set-target esp32c6
idf.py build
cd build && python -m esptool --chip esp32c6 merge-bin -o merged_flash.bin @flash_args
```

Artefacts:
- `/tmp/hosted_c6_build/build/merged_flash.bin`
- `/tmp/hosted_c6_build/build/network_adapter.elf`

### P4 host: `peer_data_example`

The example host application that exercises the RPC path with
synthetic peer messages (MEOW / WOOF / HELLO).

```sh
cp -r <esp-hosted-mcu>/examples/peer_data_example /tmp/hosted_p4_build
cd /tmp/hosted_p4_build
idf.py set-target esp32p4
idf.py build
cd build && python -m esptool --chip esp32p4 merge-bin -o merged_flash.bin @flash_args
```

Artefacts:
- `/tmp/hosted_p4_build/build/merged_flash.bin`
- `/tmp/hosted_p4_build/build/peer_data_example.elf`

> The P4 emulator's boot stack assumes rev>=3 layout (`__stack =
> 0x4FFBCFC0`), which matches `CONFIG_ESP32P4_REV_MIN_FULL=301` —
> ESP-IDF's default for P4 v5.5+.

### C5 as the slave

The C5's SDIO slave is the C6's block at the same addresses, and the emulator
runs both with one model. Build the slave firmware with
`idf.py set-target esp32c5` and start it with `--chip esp32c5` in place of
`--chip esp32c6` below.

The host must be built for a C5 slave too: `CONFIG_SLAVE_IDF_TARGET_ESP32C5=y`
(`esp_wifi_remote`'s slave target, which selects
`CONFIG_ESP_HOSTED_CP_TARGET_ESP32C5`). The host library checks the chip the
slave reports against that setting.

Verified with `esp_hosted` 2.13.1, its own `slave/` project built for
esp32c5, against two ESP32-P4 hosts: IDF's `wifi/getting_started/station`
(connects to the emulator's soft AP and leases an address) and the
component's `host_nimble_bleprph_host_only_vhci` (advertises, and a Bumble
central behind the slave's `--ble-hci tcp:localhost:9544` connects, discovers
its services, writes and subscribes; `tools/bumble_test.py`).

## Run the demo

The slave must be started first so its Unix socket is listening when the
host connects.

### 1. Start the C6 slave

```sh
rm -f /tmp/hosted_demo.sock
RUST_LOG=info esp-emu \
  --chip esp32c6 \
  --firmware /tmp/hosted_c6_build/build/merged_flash.bin \
  --elf /tmp/hosted_c6_build/build/network_adapter.elf \
  --hosted bridge:slave:/tmp/hosted_demo.sock \
  --net user
```

`--elf` is required for symbol-based interception of the slave-side
Wi-Fi/BLE blob entry points. `--net user` gives the slave NAT'd
networking so it can actually reach the outside world on the host's
behalf.

### 2. Start the P4 host (in a second terminal, ~2 s later)

```sh
RUST_LOG=info esp-emu \
  --chip esp32p4 \
  --firmware /tmp/hosted_p4_build/build/merged_flash.bin \
  --elf /tmp/hosted_p4_build/build/peer_data_example.elf \
  --hosted bridge:host:/tmp/hosted_demo.sock
```

The host connects to the slave's Unix socket; the SDMMC host driver
enumerates the slave card; transport reaches `TRANSPORT_TX_ACTIVE` and
`peer_data_example` registers its RPC callbacks.

### Expected output (host side)

```
H_SDIO_DRV: SDIO host init starting
H_SDIO_DRV: Card detected
hosted_sdio: SDIO card initialized
transport: ESP-Hosted slave detected
peer_data_example: Response callbacks registered: MEOW, WOOF, HELLO
peer_data_example: Cycle 1 — sending CAT
slave ---> host: CAT/MEOW
peer_data_example: Cycle 2 — sending DOG
slave ---> host: DOG/WOOF
peer_data_example: Cycle 3 — sending HI
slave ---> host: HI/HELLO
```

### Expected output (slave side)

```
co-pro-main: Start Data Path
slave_rpc: event ESPInit
slave: Received CAT, replying MEOW
slave: Received DOG, replying WOOF
slave: Received HI, replying HELLO
```

## CLI reference

The bridge is configured via `--hosted=<spec>`, two forms:

| Spec | Side | Behaviour |
|------|------|-----------|
| `bridge:host:<path>` | P4 host | Connects to an existing slave socket. Required `--chip esp32p4`. |
| `bridge:slave:<path>` | C5/C6 slave | Binds and listens on `<path>`. Required `--chip esp32c5` or `--chip esp32c6`. |

On the host side, `--hosted-reset-gpio PIN` names the P4 GPIO wired to the
slave's EN pin: when the firmware pulses it, the slave instance reboots. It
must match the firmware's reset-GPIO Kconfig. `--hosted-reset-active-high`
makes the pin active-high (default: active-low).

On the slave side, `--hosted-wake-gpio PIN` names the co-processor GPIO wired
to the host's wake input (ESP-Hosted host power-save). When the firmware
asserts it, the host wakes if it sleeps with its GPIO wake source armed: a
light sleep resumes, and a deep sleep restarts with the deep-sleep reset
reason. It must match the firmware's host-wakeup-GPIO Kconfig.
`--hosted-wake-active-low` makes the pin active-low (default: active-high).

The transport is a length-prefixed Unix `SOCK_STREAM` so it never drops
bytes — even at high RPC throughput the queue grows on either side
without packet loss.

## In a browser

A page has no socket, so there the two chips are joined over the
co-simulation bus. Each chip is a `WasmEmulator` of its own, and
`www/sdio-bridge.js` is a part on both boards:

- On the host chip it holds an `SdioClaim`: it is the card on the SD/MMC
  host, and each CMD52 and CMD53 the firmware sends reaches it as a
  `BusRequest`. The emulator stops until the answer is in, as it does for an
  I2C or SPI part, so the firmware sees the same timing however long the
  answer took.
- On the co-processor it holds an `SdioHostClaim`: it is the host of the
  SDIO slave controller, sends each command on as an `SdioHostTransfer`, and
  is told the interrupt line (DAT1) as it moves.
- The host chip's reset pad is the co-processor's EN: the bridge watches the
  pad and drives EN, so the firmware's reset pulse restarts the co-processor.

```js
import { SdioBridge } from "./sdio-bridge.js";

const bridge = new SdioBridge({ resetPin: 54 });   // CONFIG_ESP_HOSTED_HOST_RESET_GPIO
hostPump.addPart("sdio", bridge.hostPort);         // the ESP32-P4's CosimPump
slavePump.addPart("sdio", bridge.slavePort);       // the ESP32-C5's or C6's
```

Each end is a `MessagePort`, so the two emulators can run in two workers:
`www/chip-worker.js` runs one chip under a `CosimPump` and takes its parts'
ports from the page. `www/hosted-demo.html` does that for an ESP32-P4 and an
ESP32-C5 and shows both consoles. It loads `_hosted_host_fw.bin` and
`_hosted_cp_fw.bin` from beside the page, or asks for the two merged flash
images. Other parts go on either chip's pump beside the bridge.

Checked with esp-hosted-mcu 3.0.9 and its `examples/ota/coprocessor_ota`:
the P4 host brings the C5 up over SDIO, pushes
a 1.2 MB co-processor image from its `slave_fw` partition through the OTA
RPCs and activates it, and the C5 restarts into the new image. That example's
`ota_partition.c` sends 1500-byte chunks, more than the 1488 bytes
`EH_HOST_CP_OTA_CHUNK_MAX` allows in that version, so its first write is
refused; the check builds it with `CHUNK_SIZE` 1400.

What to expect:

- **Speed.** Every SDIO command crosses between two workers. The 1.2 MB
  update takes about 3,900 commands and 20 to 45 s in Chromium on a desktop,
  varying from run to run; the native socket bridge takes about 17 s for the
  same update.
- **Two clocks.** Each chip keeps its own emulated time against the wall
  clock, as two native processes do. A chip that waits on the other stands
  still meanwhile.
- **An answer must come.** A co-processor held in reset answers as an empty
  slot. One whose page has stopped running it does not answer at all, and the
  host chip's pump gives up after 5 s, as for any part.
- **Not carried.** A `.wasm` part cannot be an SDIO device or host yet
  (`proto/PART_ABI.md`).

Outside a browser the same claims work over `--cosim-tcp`, for a consumer
that speaks the protocol; `tools/cosim-tcp.py` has no SDIO mode.

## Troubleshooting

### Slave already running on this socket

```
Failed to bind slave socket /tmp/hosted_demo.sock: Address already in use
```

Remove the stale socket file (`rm -f /tmp/hosted_demo.sock`) before
starting the slave. The previous run may have crashed before
unlinking.

### Host can't connect

```
Failed to connect to slave socket /tmp/hosted_demo.sock: ...
(Did you start the slave instance first?)
```

The slave must already be listening. Watch for `H_SDIO_DRV: Card
detected` on the host side once both processes are up.

### Host hangs at "Starting SDIO process rx task"

The slave's SLCINTVEC_TOHOST writes aren't reaching the host. Verify:
- both sides are running the same `esp-hosted-mcu` version,
- you used `network_adapter` for the slave (not a custom firmware that
  skips `sdio_init()`).

### Demo flakiness

`peer_data_example` has a known firmware-side producer-consumer race
in `process_rx_task` that can cause "task still writing Rx data to
queue!" warnings and occasionally drop one of the three RPC echoes per
run. This is not an emulator bug — running again usually clears it.

## Other verified host firmware

The same C6 slave (`network_adapter`) supports any ESP-IDF firmware that
needs the C6 to act as the radio. Confirmed working on the P4 host side
through the same SDIO bridge:

| P4 host firmware | What it exercises |
|---|---|
| [`esp-hosted-mcu/examples/peer_data_transfer/mcu_host`](https://github.com/espressif/esp-hosted-mcu/tree/main/examples/peer_data_transfer/mcu_host) | RPC custom-data echo (CAT/DOG/HUMAN ↔ MEOW/WOOF/HELLO) at 1 B – 8166 B payloads |
| `$IDF_PATH/examples/wifi/getting_started/station` | STA connect + DHCP + IPv6 SLAAC |
| `$IDF_PATH/examples/wifi/scan` | Active scan + AP list |
| `$IDF_PATH/examples/wifi/iperf` | Console-driven STA + DHCP (connect phase) |
| `$IDF_PATH/examples/protocols/http_request` | HTTP GET to example.com (DNS + TCP) |
| `$IDF_PATH/examples/protocols/https_request` | TLS 1.3 handshake + HTTPS GET |

The IDF `wifi/*` and `protocols/*` examples auto-pull the
`espressif/esp_hosted` managed component when their target is
`esp32p4`, so you don't have to wire it up manually — just
`idf.py set-target esp32p4 && idf.py build`. For `protocols/*`
examples, override the default Ethernet path with WiFi by adding
`espressif/esp_hosted` to the project's `main/idf_component.yml` (rules
gated on target) and setting `CONFIG_EXAMPLE_CONNECT_WIFI=y`,
`CONFIG_EXAMPLE_WIFI_SSID="myssid"`,
`CONFIG_EXAMPLE_WIFI_PASSWORD="mypassword"` in `sdkconfig.defaults`.

## Debugging

A handful of env-gated debug knobs help trace memory corruption, task
starvation, and bus writes inside the bridged demo:

- `ESP_EMU_DEBUG_PC_SAMPLE=1` — periodic per-hart PC sampler
- `ESP_EMU_DEBUG_PC_TRIGGER=0xADDR` — load-watch / fault dump on a PC
- `ESP_EMU_DEBUG_LOAD_FAULTS=1` — log every load that traps
- `ESP_EMU_DEBUG_WATCH_LO/HI` — bus-write watcher window
- `ESP_EMU_DEBUG_TASK_SAMPLE` — periodic task-running histogram

These are gated on `#[cfg(debug_assertions)]` and only fire in debug
builds.
