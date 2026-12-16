# Thread / 802.15.4 Emulation

Run Thread firmware (OpenThread-based `ot_cli` and `ot_br`) for ESP32-C5,
ESP32-C6, ESP32-H2 and ESP32-S31 in ESP-EMU. Single-node operation works out
of the box; multi-node Thread networks use the `--thread-sim` UDP bridge to
connect two emulator instances into one mesh.

## Overview

ESP32-C5, ESP32-C6 and ESP32-S31 have Wi-Fi and an IEEE 802.15.4 radio on
the same die; ESP32-H2 pairs its 802.15.4 radio with BLE. Everything below
is written for ESP32-C6 and works the same on the other three — substitute
`esp32c5`, `esp32h2` or `esp32s31` for `esp32c6` in the build and run
commands. The two nodes of a network need not be the same chip. The
emulator intercepts the open-source `esp_ieee802154_*` driver API at the
symbol level (EBREAK-patched via the application ELF), captures TX frames,
and injects RX frames back as `esp_ieee802154_receive_done()` upcalls via a
WFI-time trampoline — the same pattern used for BLE HCI. No MMIO model
for the IEEE 802.15.4 peripheral is needed because the hardware-touching
driver functions are stubbed wholesale.

```
  emulator A (ot_cli)         emulator B (ot_cli or ot_br)
  ┌─────────────────┐         ┌─────────────────┐
  │ OpenThread      │         │ OpenThread      │
  │   ↕             │         │   ↕             │
  │ esp_ieee802154_*│ ← stub  │ esp_ieee802154_*│ ← stub
  │   ↓ frame       │         │   ↑ frame       │
  │ 802.15.4 bridge │         │ 802.15.4 bridge │
  └────── UDP ──────┴─────────┴──── UDP ────────┘
```

Overhead: a tiny, localhost-bound UDP socket per emulator instance.

## Prerequisites

- ESP-IDF environment sourced (`source /path/to/esp-idf/export.sh`)
- Target chip: `esp32c5`, `esp32c6`, `esp32h2` or `esp32s31` for `ot_cli`.
  The border router below needs Wi-Fi beside the 802.15.4 radio and is
  described for `esp32c6`.
- `esp-emu` installed and on your `PATH`

## Single-node `ot_cli`

This is the minimum setup — one emulator, no bridge. The node forms its
own Thread partition (no peer to attach to) and becomes Leader.

### Build the firmware

```sh
cp -r $IDF_PATH/examples/openthread/ot_cli /tmp/ot_cli_c6
cd /tmp/ot_cli_c6
idf.py set-target esp32c6
idf.py build
cd build && python -m esptool --chip esp32c6 merge-bin -o merged_flash.bin @flash_args
```

Artefacts: `/tmp/ot_cli_c6/build/merged_flash.bin` and
`/tmp/ot_cli_c6/build/esp_ot_cli.elf`.

### Run

```sh
./esp-emu \
  --chip esp32c6 \
  --firmware /tmp/ot_cli_c6/build/merged_flash.bin \
  --elf /tmp/ot_cli_c6/build/esp_ot_cli.elf
```

`--elf` is required — the emulator reads IEEE 802.15.4 driver symbols
from it to install interception stubs.

### Drive the CLI

Because the CLI prompt is only ready after OpenThread finishes booting,
trigger the first command on the `"OpenThread enter mainloop"` marker, not
on the early `esp32c6>` prompt:

```sh
./esp-emu ... \
  --inject-on "OpenThread enter mainloop" --inject "ot ifconfig up\r\n" \
  --inject-on "OT_STATE: netif up"         --inject "ot thread start\r\n" \
  --inject-on "Role detached -> leader"    --inject "ot state\r\n"
```

Expected flow (~8 s):

```
Role disabled -> detached
Attach attempt 1, AnyPartition
Allocate router id N
RLOC16 fffe -> ....
Role detached -> leader
Partition ID 0x........
```

A lone node with no peers always ends up Leader after MLE attach times
out.

## Two-node network with the UDP bridge

`--thread-sim bind:<PORT>,peer:<HOST>:<PORT>` forwards 802.15.4 frames
between two emulator instances over localhost UDP. A datagram is the raw
PHY payload and the channel it was sent on, `[length_byte][PSDU incl
FCS][channel]`, so both emulators must be 1.6.0 or later (see
[How the bridge works](#how-the-bridge-works)).

For two nodes to form **one** Thread partition (rather than each becoming
its own Leader) they must share an Active Dataset. The easiest way is to
build both firmware images with `OPENTHREAD_NETWORK_AUTO_START=y` — the
dataset is then loaded from compile-time Kconfig values (`network name`,
`channel`, `panid`, `extpanid`, `master key`, `PSKc`), which default to
identical values across examples.

### Rebuild with auto-start on both sides

```sh
cp -r $IDF_PATH/examples/openthread/ot_cli /tmp/ot_cli_c6
echo 'CONFIG_OPENTHREAD_NETWORK_AUTO_START=y' > /tmp/ot_cli_c6/sdkconfig.emu
cd /tmp/ot_cli_c6
SDKCONFIG_DEFAULTS='sdkconfig.defaults;sdkconfig.emu' idf.py set-target esp32c6
SDKCONFIG_DEFAULTS='sdkconfig.defaults;sdkconfig.emu' idf.py build
cd build && python -m esptool --chip esp32c6 merge-bin -o merged_flash.bin @flash_args
```

### Run both nodes

Two shells. Node A binds `:9001`, sends to `:9002`; node B binds `:9002`,
sends to `:9001`:

```sh
# shell A
./esp-emu --chip esp32c6 \
  --firmware /tmp/ot_cli_c6/build/merged_flash.bin \
  --elf /tmp/ot_cli_c6/build/esp_ot_cli.elf \
  --thread-sim "bind:9001,peer:127.0.0.1:9002"

# shell B
./esp-emu --chip esp32c6 \
  --firmware /tmp/ot_cli_c6/build/merged_flash.bin \
  --elf /tmp/ot_cli_c6/build/esp_ot_cli.elf \
  --thread-sim "bind:9002,peer:127.0.0.1:9001"
```

Whichever node starts first becomes Leader; the second node detects the
Leader's MLE Advertisement, transitions `leader → detached → child`, and
joins the same partition. Verify with `ot state`, `ot rloc16`, and
`ot partitionid` on both nodes — the partition IDs must match.

### Without rebuilding: hand over the network key

The stock `ot_cli` build joins a network from its console too. Form the
network on the first node:

```
ot dataset init new
ot dataset networkkey 00112233445566778899aabbccddeeff
ot dataset channel 15
ot dataset panid 0x1234
ot dataset commit active
ot ifconfig up
ot thread start
```

Once it reports `Role detached -> leader`, give the second node the same
key, channel and PAN ID (everything above but `ot dataset init new`). It
attaches as a child. This is what the emulator's own test of the example
does on each chip.

## Checking the link

On the child, once it has attached:

```
ot ping ff03::1 32 3      # the leader answers the all-nodes address
ot scan                   # finds the leader on its channel
ot scan energy 50         # 50 ms on each channel
```

A frame is heard only by a radio tuned to the channel it was sent on, so an
active scan lists the peer once. An energy scan reads −100 dBm on a channel
nothing was sent on during the measurement and −50 dBm where the peer
transmitted.

## Border Router + end device

`ot_br` runs the OpenThread Border Router stack on C6 in native-radio
mode (no external RCP). The device side is the same `ot_cli` build from
above.

### Build `ot_br` for C6 native radio

The stock `ot_br` example defaults to a two-chip setup (Wi-Fi host +
external H2 RCP over UART) and ships with the CLI disabled. Enable
native radio, the CLI, and point Wi-Fi STA at the emulator's built-in
SoftAP:

```sh
cp -r $IDF_PATH/examples/openthread/ot_br /tmp/ot_br_c6
cat > /tmp/ot_br_c6/sdkconfig.emu <<'EOF'
CONFIG_OPENTHREAD_RADIO_NATIVE=y
CONFIG_OPENTHREAD_RADIO_SPINEL_UART=n
CONFIG_ESP_COEX_SW_COEXIST_ENABLE=y
CONFIG_OPENTHREAD_NETWORK_AUTO_START=y
CONFIG_OPENTHREAD_BR_AUTO_START=y
CONFIG_EXAMPLE_WIFI_SSID="myssid"
CONFIG_EXAMPLE_WIFI_PASSWORD="mypassword"
CONFIG_EXAMPLE_CONNECT_WIFI=y
CONFIG_EXAMPLE_CONNECT_ETHERNET=n
CONFIG_OPENTHREAD_CLI=y
CONFIG_OPENTHREAD_CONSOLE_ENABLE=y
EOF
cd /tmp/ot_br_c6
SDKCONFIG_DEFAULTS='sdkconfig.defaults;sdkconfig.emu' idf.py set-target esp32c6
SDKCONFIG_DEFAULTS='sdkconfig.defaults;sdkconfig.emu' idf.py build
cd build && python -m esptool --chip esp32c6 merge-bin -o merged_flash.bin @flash_args
```

### Run the topology

```sh
# BR first (port 9001)
./esp-emu --chip esp32c6 \
  --firmware /tmp/ot_br_c6/build/merged_flash.bin \
  --elf /tmp/ot_br_c6/build/esp_ot_br.elf \
  --thread-sim "bind:9001,peer:127.0.0.1:9002" &
sleep 2

# Device (port 9002)
./esp-emu --chip esp32c6 \
  --firmware /tmp/ot_cli_c6/build/merged_flash.bin \
  --elf /tmp/ot_cli_c6/build/esp_ot_cli.elf \
  --thread-sim "bind:9002,peer:127.0.0.1:9001" &
wait
```

Expected topology:

| | BR | Device |
|---|---|---|
| `ot state` | `leader` | `child` |
| `ot rloc16` | `0xNN00` | `0xNN01` |
| `ot partitionid` | `0x........` | identical to BR |
| `ot parent` (device) | — | `Rloc: 0xNN00`, BR's ext addr |

The device's RLOC16 is `BR_RLOC16 + 1`, confirming the BR is the parent.

### Wi-Fi backbone and NAT64

The BR's Wi-Fi STA associates with the emulator's own built-in SoftAP,
whose uplink is the `--net` backend — so with plain `--net user` the BR
gets a DHCP lease (192.168.4.2) and reaches the real internet through the
host NAT. That is enough for the full backbone path: **NAT64 + DNS64 is
verified end-to-end** — a Thread-only `ot_cli` node on ESP32-H2 resolving
and fetching `https://www.example.com/` through the BR
(`examples/openthread/pytest_otbr.py::test_https_NAT64_DNS`, adapted to
BR=C6 native radio because the CI's ESP32-S3 BR is Xtensa). NAT64 on the
ESP BR is a lwIP netif with its own session tables, so the translated
IPv4 traffic leaves via the STA netif and needs nothing special from the
emulator.

Host-side checks in the upstream CI that assume the BR shares an L2
segment with the test runner (`avahi-browse` for the `_meshcop._udp`
service, `ip -6 route` RA checks) do not apply to `--net user`, whose NAT
is internal to the emulator process. For those, run the BR with
`--net "tap,ifname=tap0"` pointed at a host bridge and keep the device on
`--net user`.

## How the bridge works

- **CLI flag**: `--thread-sim bind:<port>,peer:<host>:<port>` (either
  side is optional — bind-only emulator can only receive, peer-only can
  only send). Localhost bind only.
- **Wire format**: raw UDP datagram, one 802.15.4 PHY frame per
  datagram. Byte 0 is the length (including FCS), bytes 1..=length hold
  PSDU + FCS, and one more byte is the channel (11–26) the frame was sent
  on. A datagram without the channel byte is accepted and heard on every
  channel, which suits a script that feeds raw frames. Both emulators of a
  pair must be of a version that sends the channel byte: an older one
  rejects it.
- **TX path**: firmware's `esp_ieee802154_transmit()` is EBREAK-patched.
  The stub reads the frame from guest RAM, sends it as UDP, and queues a
  transmit-done upcall for the next WFI tick.
- **TX security**: `esp_ieee802154_set_transmit_security()` only arms the
  MAC engine on real silicon — the frame in RAM stays plaintext with the
  MIC bytes merely reserved, and the radio encrypts as it streams out.
  OpenThread relies on that (`OT_RADIO_CAPS_TRANSMIT_SEC`) and never
  encrypts in software, while receivers always validate in software. The
  emulator therefore does the CCM* pass itself in
  `periph/radio/ieee802154_sec.rs`. Without it every secured frame — that is,
  everything from the Child ID Response onward — is dropped by the peer
  with a MIC failure, and attaching loops forever on
  `Failed to process Child ID Request - Security`.
- **RX path**: incoming UDP frames sent on the channel the radio is tuned
  to are copied into an emulator-private scratch window directly above the
  chip's LP RAM (`0x50004200+` on C5 and C6, `0x50001200+` on H2,
  `0x2E008200+` on S31). When the firmware next issues a WFI
  and has called `esp_ieee802154_enable()`, a trampoline injects
  receive-done on its behalf. RX decryption needs no emulation — the host
  stack does it in software.
- **Energy detection**: `esp_ieee802154_energy_detect()` completes after
  the duration it was given, through its done upcall, with the level of
  the strongest frame heard on the channel meanwhile. Such a frame is not
  received: the radio was measuring.
- **Upcall symbols**: the driver dispatches events through
  `ieee802154_inner_*_done()`, which prefers the callback struct
  registered via `esp_ieee802154_event_callback_list_register()` and only
  falls back to the legacy weak `esp_ieee802154_*_done` symbols when
  nothing is registered. OpenThread registers, so the emulator injects the
  `inner` functions (legacy names remain a fallback for older IDF).
  Calling the weak symbol instead lands in a no-op and the MAC stalls
  after its first transmit.
- **Event gating**: upcalls fire only after `esp_ieee802154_enable()`
  succeeds. This avoids a race where receive-done runs before
  `esp_openthread_radio_init()` has created the radio `eventfd`, which
  would trip an assertion in `set_event()` inside
  `esp_openthread_radio.c`.
- **Chip reset**: the bridge socket survives a guest reboot
  (`Emulator::restart` carries it across the peripheral rebuild). The
  OpenThread CLI's `factoryreset` reboots the chip, so without that the
  radio would go silent right at the start of any CI-style test.

## What is not emulated

- **Acknowledgements.** Every transmit completes at once with no ACK
  frame, so a frame to a node that is not there succeeds, and the
  frame-pending bit a sleepy end device reads from the ACK of its data poll
  is never set. Sleepy end devices (`ot_sleepy_device`) are not supported.
- **CCA and transmit failures.** The channel is always clear.
- **The hardware address filter.** Every frame on the channel reaches the
  stack, which filters by PAN ID and address itself.
- **Receiver state and timed operations.** The receiver is always on, and
  a transmit or receive scheduled for a time (CSL) happens at once.
- **Signal levels.** Every received frame reports −50 dBm and LQI 200.
- **More than two nodes.** The bridge joins one peer.
- **Events while the firmware is busy.** Radio events are delivered when
  every core is idle; a firmware that never idles does not get them.

## Troubleshooting

**`ot` commands return `Unrecognized command`**

OpenThread registers its CLI after `esp_openthread_init()` completes.
Don't trigger on the first `esp32c6>` prompt — use
`--inject-on "OpenThread enter mainloop"` (appears ~1.1 s after boot).

**Both nodes end up `leader` of different partitions**

They have different Active Datasets. Either:
- Rebuild both firmwares with `OPENTHREAD_NETWORK_AUTO_START=y` so both
  auto-load the identical compile-time dataset (recommended).
- Or run `ot dataset active -x` on one node to print the TLV hex, then
  inject `ot dataset set active <hex>` on the other. This works thanks
  to the level-triggered UART RX fix — long inject payloads (>31 bytes)
  now process correctly.

**`assert(ret == sizeof(event_write))` on Node B after the first RX frame**

Symptom: Node B panics soon after startup when Node A starts
transmitting. Cause: a pre-2026-04 build of the emulator fired
`receive_done` before `esp_openthread_radio_init()` was done. Fixed by
gating event delivery on the `enabled` flag set by the `thr_enable` stub.
Rebuild the emulator from current source.

**Device stays `detached` forever (no attachment)**

- Verify the bridge actually transports frames: run with
  `RUST_LOG=esp_emu::periph::radio::thread_radio=debug` and check for
  `Thread: TX` and `Thread: RX` log lines on both sides.
- Confirm both nodes have the same channel (`ot channel`) and panid
  (`ot panid`): a frame sent on another channel is not heard.

## Reference

- ESP-IDF sources:
  - `$IDF_PATH/components/openthread/src/port/esp_openthread_radio.c` — otPlatRadio → esp_ieee802154 wrappers and upcall implementations
  - `$IDF_PATH/components/ieee802154/include/esp_ieee802154.h` — public driver API
  - `$IDF_PATH/examples/openthread/ot_cli/`, `$IDF_PATH/examples/openthread/ot_br/`
