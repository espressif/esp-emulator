# Browser Emulation Guide

Run ESP32 and ESP32-C3/C5/C6/H2/P4/S2/S3/S31 firmware in a web browser using the WASM build of ESP-EMU. Everything runs inside the tab: the firmware image never leaves your machine.

## Hosted page

Every release is deployed to GitHub Pages at **<https://espressif.github.io/esp-emulator/>** by the public mirror's `publish-pages` workflow. It is the same `www/` bundle as the release's wasm tarball, served as static files; nothing runs server-side. For networking, run `esp-emu-relay` on your computer with the command from the page's **Network** panel (see [Browser Networking](#browser-networking)); the hosted page connects to it at `ws://127.0.0.1:8787`.

## Quick Start

Download `esp-emu-<version>-wasm.tar.gz` from the [latest release](https://github.com/espressif/esp-emulator/releases/latest), unpack it, and serve its `www/` folder:

```sh
tar xzf esp-emu-<version>-wasm.tar.gz
cd esp-emu-<version>-wasm/www
python3 serve.py 8080
```

Open `http://localhost:8080` in Chrome/Firefox/Safari. `serve.py` sends
no-cache headers, so a reload always loads what is in the folder.

### Load and run firmware

1. Select the target chip — the ROM button labels itself with the embedded default (e.g. `esp32c3 rev3 (embedded)`) and updates live when you change the chip. Click it to upload a custom ROM ELF as an override; the label switches to `Custom: <filename>`.
2. Set the **WiFi SSID** and **Password** fields to match your firmware's WiFi config
3. Drop a merged flash binary (`.bin`) on the **Firmware** box or the terminal, or click the box to pick one
4. Click **Run**

UART output appears in the terminal; typing in the terminal goes to the firmware's UART0. The firmware will connect to the emulated WiFi AP and get an IP address via DHCP.

### SD card

The **SD card** panel gives the firmware a card. Pick a raw card image (a FAT volume, with or without a partition table), or click **Blank 16 MiB card** for firmware that formats its card itself (`format_if_mount_failed`). **Options** takes the words of [`--sd`](CLI.md#sd-card) after the file name: empty puts the card in the SDMMC slot of an ESP32-P4, S3 or S31; `cs=PIN` puts it on an SPI bus of any chip, selected by that GPIO (`sdspi`); `ro`, `slot=N` and `cd=PIN` work as on the command line. The card goes in as the firmware loads, with the options as they are then, so set them first. Picking a card when a firmware is loaded loads that firmware again. A card the emulator refuses is reported in the terminal, and the firmware runs without it.

**Save image** downloads the card as the firmware left it. **Reset** keeps what the firmware wrote. Loading the firmware again starts from the image as it was picked, as the flash does. The card is held in the tab's memory: the page keeps the image as picked, and the emulator keeps the card. A page of your own does the same with the [SD card API](#sd-card-api).

### The dashboard

The right-hand panel shows the machine live while it runs (refreshed a few times a second) and after every **Step**:

- **Performance** — instruction rate, emulated time (from the chip's CPU clock), how fast emulated time advances against the wall clock right now (about 1× while the firmware idles, since the browser build is paced to the host clock and `vTaskDelay` takes real time; below 1× in compute-bound code), total cycles, and a 30-second sparkline of the instruction rate. Hover the chart for a reading.
- **Cores** — the program counter of each core. On the dual-core chips (P4, S3, S31) the second core shows as *held in reset* until the firmware releases it.
- **GPIO** — one square per pad the chip has. A pad the firmware configured as an output is drawn in orange, filled when driven high. The others are inputs, high by default (pull-up); click one to drive it low or high, which the firmware sees through GPIO reads and interrupts.
- **Registers** — the register file of core 0. RISC-V chips show `x0`–`x31` with their ABI names; ESP32, ESP32-S2 and ESP32-S3 show the Xtensa register window `a0`–`a15` plus `PS`, `SAR`, `WINDOWBASE`, `WINDOWSTART`, `EXCCAUSE`, `EXCVADDR`, `EPC1` and the loop registers. A value that changed since the previous refresh flashes orange.
- **Memory** — a hex dump of any address (64 B to 1 KiB). Tick **Refresh while running** to watch a buffer change live. Unmapped bytes read as `00`.

## Virtual parts

The browser build can add virtual components to the chip: a push button on a
GPIO, an SHT31 sensor on I2C, a TMP123 sensor on SPI, an MH-Z19B CO₂ sensor on
a UART, a rotary encoder counted by PCNT, an SG90 servo read as PWM, a
potentiometer on an ADC pad, a microphone and an amplifier on I2S, an IR
receiver timed by RMT, an OLED screen on I2C that the page draws, a DHT22
sensor whose reply on one wire the firmware times, an LED strip the chip
drives through RMT, and camera sensors on DVP and MIPI CSI whose frames the
firmware receives. `button-demo.html`, `sensor-demo.html`,
`thermometer-demo.html`, `co2-demo.html`, `encoder-demo.html`,
`servo-demo.html`, `adc-demo.html`, `audio-demo.html`, `ir-demo.html`,
`oled-demo.html`, `dht-demo.html`, `ws2812-demo.html` and `camera-demo.html`
are the examples. See
[PARTS.md](PARTS.md) for how to run them, how to write a part of your own, and
how to use parts in your own page.

`mosaico/` is a whole board: an ESP-Mosaico (ESP32-S31) running its Vibe
Mode firmware, with the screen in the middle and its touch panel, speaker
and microphone, motion sensor, camera or interaction module, storage and
internet round it. The page downloads the firmware the ESP-Mosaico project
publishes; `mosaico/README.md`, beside the page in the browser archive, says
what else it needs. The published page is
<https://espressif.github.io/esp-emulator/mosaico/>.

Two chips can run in one tab with their SDIO joined: an ESP32-P4 host and
its ESP32-C5 or C6 co-processor over ESP-Hosted, each in a worker.
`hosted-demo.html` is the example; see
[HOSTED.md](HOSTED.md#in-a-browser).

## Browser Networking

By default, the browser emulator runs in internal-only mode: WiFi association and DHCP work, but the firmware has no path to the real network. The **Network** panel connects it to `esp-emu-relay`, a small program that runs on Linux, macOS or Windows. A custom page can also bridge raw frames to a Linux TAP interface (see [TAP proxy](#tap-proxy)).

### Relay

The emulator's NAT ends the firmware's TCP and UDP inside the tab. The WASM module opens one WebSocket to the relay for each TCP flow and for each UDP flow (one firmware port to one server address and port). The relay opens the connection to the host. The firmware's DNS queries go to the relay's `/dns`, which answers them with the operating system's resolver. The page clock answers SNTP. TLS stays end to end between the firmware and the server. The relay can also give connections on its own ports to a server in the firmware (see [Port forwards](#port-forwards)).

```
Browser (WASM emulator, NAT)
  ↕ one WebSocket per TCP or UDP flow, GET /dns per DNS query, /listen for port forwards
esp-emu-relay (on your computer)
  ↕ TCP, UDP, system resolver
Internet
```

#### 1. Get the relay

Click the download button in the **Network** panel. The page selects the archive for your OS and CPU, from the relay release the page was built for. **Other OS downloads** lists the other archives. Safari and Firefox do not tell a page the CPU of a Mac, so the page then selects Apple silicon. On an Intel Mac, select **macOS (Intel)** from the list.

Or install it from a terminal. The **Network** panel shows the command for your OS, for that relay release. With no `--version`, the commands below install the relay release the installer was published with. On Linux and macOS, it goes to `~/.local/bin` (`--bin-dir` changes it):

```sh
curl -fsSL https://raw.githubusercontent.com/espressif/esp-emulator/main/install.sh | sh -s -- --relay
```

On Windows, from PowerShell, it goes to `%LOCALAPPDATA%\Programs\esp-emu-relay`, which the script adds to your user `PATH`:

```powershell
irm https://raw.githubusercontent.com/espressif/esp-emulator/main/install-relay.ps1 | iex
```

The relay has its own version and its own GitHub release, `relay-vX.Y.Z`, apart from the emulator's: a relay works with every page of the same `MAJOR`, and the page says so when it finds another. Each relay release has `esp-emu-relay-<version>-<target>.tar.gz` for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-apple-darwin` and `aarch64-apple-darwin`, and `esp-emu-relay-<version>-x86_64-pc-windows-gnu.zip`. The macOS binaries are signed and notarized. To build the relay from a checkout:

```sh
cargo build --release --manifest-path esp-emu-relay/Cargo.toml
./esp-emu-relay/target/release/esp-emu-relay
```

#### 2. Start it

In the **Network** panel, copy the command under **Start the relay with this page's token**, and run it in a terminal:

```sh
esp-emu-relay --token <the page's token>
```

The relay listens on `127.0.0.1:8787`, and only a page with the token can use it. The page makes its token once and keeps it. **New token** makes another one, for example after you showed the command to someone.

A relay that starts with no `--token`, for example with a double click, makes a new token at each start and prints the URL with it, such as `ws://127.0.0.1:8787/?token=…`. Paste that URL into **Relay URL**.

#### 3. Connect from the browser

1. In the **Network** panel, keep the URL `ws://127.0.0.1:8787`. The page remembers a URL that you change, without its token.
2. Click **Connect**. Until the relay answers, the page asks it again every 1.5 s for 10 minutes, so you can click **Connect** before you start the relay. If a relay with another token answers, the panel says so.
3. Click **Run**. The panel shows the open connections, and the terminal shows each host that the relay refuses.

A page served over HTTPS (such as the hosted page) can use `ws://127.0.0.1` and `ws://localhost`, because browsers treat loopback addresses as secure. For a relay on another machine, an HTTPS page needs `wss://`: start the relay with `--tls-cert` and `--tls-key`, or put it behind a TLS reverse proxy.

#### Relay options

| Flag | Default | Description |
|------|---------|-------------|
| `--config FILE` | — | Read options from FILE, one per line (see [Configuration file](#configuration-file)) |
| `--public` | off | For a relay that serves the public (see *Public relay* below) |
| `--check-config` | — | Print the settings the relay would use, and exit |
| `--port N` | `8787` | Listen port |
| `--bind ADDR` | `127.0.0.1` | Listen address |
| `--token TOKEN` | a random token, unless `--allow-origin` is given | Every request but `GET /version` must carry `token=TOKEN`. TOKEN is 16 to 128 letters, digits, `-` or `_`. The emulator page gives a command with its own token |
| `--allow-origin PATTERN` | any | Accept only pages from PATTERN, such as `https://*.example.com` |
| `--allow-host PATTERN` | any public host | Connect only to host names that match PATTERN, such as `*.example.com` |
| `--allow-port N` | any | Connect only to port N |
| `--allow-private` | off | Also connect to loopback, private and link-local addresses. Needs a loopback `--bind` |
| `--forward HPORT:FPORT` | — | Give connections to port HPORT on the `--bind` address to port FPORT of the firmware |
| `--max-connections N` | `256` | Open connections from all clients, flows included. Above this, the relay closes a new connection at once. Keep it below a quarter of the open-file limit (`ulimit -n`) |
| `--max-connections-per-ip N` | `64` | Open connections per client address, flows included. An IPv6 client counts by its /56 prefix |
| `--max-flow-time SECS` | no limit; `3600` with `--public` | Close a flow that is open for SECS |
| `--max-mib-per-hour N` | no limit; `100` with `--public` | Close the flows of a client address that moves N MiB in an hour, up and down together. Until the hour ends, the relay refuses that address new flows with `429 byte budget used` |
| `--trusted-proxy CIDR` | none | For connections from CIDR, such as the origin-facing ranges of a CDN in front of the relay, the client address is the last `X-Forwarded-For` entry. Limits and log lines use that address. Needs `--proxy-client-ca` unless CIDR is loopback |
| `--proxy-client-ca FILE` | none | A connection from a `--trusted-proxy` range must also show a TLS client certificate from a CA in the PEM file FILE, or the relay closes it with no reply. On a CDN, this is origin mutual TLS. Needs `--tls-cert` and `--trusted-proxy`. `none` instead of FILE trusts the proxy without a certificate (and, with `--public`, without TLS). Use it only when the proxy alone can reach the relay's port, over a private network. Not when the port is open to a CDN's public addresses, which the CDN's other customers share |
| `--idle-timeout SECS` | `300` | Close a flow with no data for SECS |
| `--tls-cert FILE` | — | Serve `wss://` and `https://` with this PEM certificate chain. Reloaded when the files change |
| `--tls-key FILE` | — | The PEM private key of `--tls-cert` |

Each `--allow-*` option and `--forward` repeats or takes a comma-separated list. `*` matches one DNS label.

Only a page with the token can use the relay. With no `--token` and no `--allow-origin`, the relay makes a random token at each start and prints the URL with it. With `--allow-origin` and no `--token`, any page from an allowed origin can use the relay.

**Caution:** do not share the token or the URL with the token. Any web page that has it can use the relay from your computer.

Without `--allow-private`, the relay never connects to a loopback, private, link-local, carrier-NAT, multicast or reserved address, also after a DNS lookup. It also refuses each public network on this computer's own interfaces, such as the global IPv6 `/64` of your LAN, and reads the interfaces again every 30 s.

**Caution:** a network that uses public addresses but is not on this computer's interfaces, such as an office network behind a router or a VPN route, is public to the relay. A page with the token can reach a service there.

#### Configuration file

`--config FILE` reads one option per line, without its leading `--`: `name = value`, or a switch alone. `#` starts a comment. Options in the file and on the command line add up.

<details>
<summary>Public relay</summary>

A relay that serves everyone runs with `--public`. It names any setting it still needs. An example:

```
public
bind = 0.0.0.0
port = 443
tls-cert = /etc/esp-emu-relay/fullchain.pem
tls-key = /etc/esp-emu-relay/privkey.pem
trusted-proxy = 192.0.2.0/24                      # the proxy in front of the relay
proxy-client-ca = /etc/esp-emu-relay/proxy-ca.pem  # a private CA for this proxy only
allow-origin = https://evaluation.example.com
allow-host = mqtt.example.com
allow-port = 8883
```

</details>

#### This computer and your network

To let the firmware reach a server on this computer (such as a local MQTT broker) or on your LAN, add `--allow-private` to the command from the emulator page:

```sh
esp-emu-relay --token <the page's token> --allow-private
```

The firmware reaches this computer's loopback address through its gateway address, `192.168.4.1`: `mqtt://192.168.4.1:1883` goes to port 1883 of `127.0.0.1` on the computer that runs the relay. This is the same as with `--net user` in the native emulator. LAN addresses and names that resolve to them work as they are.

**Caution:** `--allow-private` lets the page with the token, or the pages that `--allow-origin` accepts, reach every server on this computer and on your LAN. The relay refuses `--allow-private` with a `--bind` address that is not loopback.

#### Port forwards

To connect to a server in the firmware (such as the HTTP server example), add `--forward` to the command from the emulator page:

```sh
esp-emu-relay --token <the page's token> --forward 8080:80
```

Then open `http://127.0.0.1:8080/` in the browser. The **Network** panel shows each forward while the relay is connected. The relay gives each connection to the newest page that is connected to it. Only a page with the token can take the connections. With no page, or with no firmware on the network, the relay closes the connection. A firmware port with no server resets the connection.

#### Relay API

| Method | Description |
|--------|-------------|
| `net_set_relay(url)` | Relay the firmware's TCP, UDP, DNS and SNTP through the relay at `url` (`ws://`, `wss://`, `http://` or `https://`), and take the relay's port forwards. A `token` parameter in `url`, as in the URL that the relay prints (`ws://127.0.0.1:8787/?token=…`), goes on each request. Turns the NAT on and resets the open flows; the page gets a `TCP_CLOSE` abort for each flow that it held. `""` stops the relay. While a relay is set, `net_event_drain` returns only the `UDP6` events and those aborts |
| `net_relay_state()` | `{ connected, unreachable, flows, refused: [{ host, port, udp, status, reason }], forwards: [{ host_port, guest_port }] }`, or `null` with no relay set. `connected` is true once a WebSocket to the relay opens. Until `GET /version` finds a relay that takes the page's token, the client asks it again, up to every 60 s. `unreachable` is true when the last request got no answer, or when `/version` came from a server that is not a relay or from a relay with another token; only a later `/version` or an open WebSocket clears the second. `/listen` is only for port forwards and changes neither |

#### Relay protocol

A page that does not use `net_set_relay` can speak to the relay itself. When the relay has a token, add `token=TOKEN` to the query of each request but `GET /version`. A request without the right token gets `401 token required`, with the page's origin in `Access-Control-Allow-Origin`:

| Request | Answer |
|---------|--------|
| WebSocket `GET /tcp?host=H&port=P` | Binary messages carry the bytes of one TCP flow to `H:P`. An empty message is a FIN from its sender, and the other side can still send. The relay closes with code 1000 after a FIN from each side. A close from the page with code 1000 ends the flow with a FIN to the host; a close with another code or no code resets the flow. The relay closes with code 1008 when the flow passes `--max-flow-time` or its client's `--max-mib-per-hour`, or when a `--public` relay refuses its ClientHello. A message over 64 KiB closes the flow with code 1002 |
| `…&credit=1` on `/tcp` or `/accept` | Flow control: the relay sends at most 256 KiB of host bytes that the page has not credited. The page credits bytes with a text message that holds their count in decimal, such as `65536`. Without `credit=1`, a text message closes the flow with code 1003 |
| WebSocket `GET /udp?host=H&port=P` | Each binary message is one UDP datagram to or from `H:P`. The relay closes with code 1000 after the idle timeout |
| `GET /tcp?host=H&port=P` or `GET /udp?host=H&port=P` (no upgrade) | `204` when the relay accepts the target, or the status and reason (`403 no public address`, `403 origin not allowed`, `429 byte budget used`, …). A browser hides why a WebSocket failed, so a page asks here |
| WebSocket `GET /listen` | The relay sends `[3][session key, 16 bytes]` first, then `[1][HPORT u16][FPORT u16]` (big-endian) for each forward, then `[2][id u32][FPORT u16]` for each connection to a forward port. A newer `/listen` takes the forwards, and the relay closes the older one with code 4000. Without `--forward`, `/listen` and `/accept` get `404` |
| WebSocket `GET /accept?id=N&session=K` | Carries connection N as `/tcp` carries a flow. K is the session key of the `/listen` that got connection N, in hex. The relay answers `404` for a wrong key or a page that another `/listen` replaced, and keeps the connection for the right page. It closes a connection that no page claims in 10 s |
| `GET /version` | `{"name":"esp-emu-relay","version":"X.Y.Z","token":true}` for any origin, with or without a token. `token` is `false` when the relay has a token and the request does not carry it. The page asks before it connects, waits for a relay that does not answer yet, and warns when the `MAJOR` is not the one it was built for |
| `GET /dns?dns=Q` | `Q` is a DNS query in base64url, as RFC 8484 GET uses. The answer is an `application/dns-message` with the public IPv4 addresses (A). A name with no public address, or one that does not resolve, gets an empty answer; with `--allow-private`, a failed lookup gets SERVFAIL. AAAA gets an empty answer; other types get NOTIMP |

### TAP proxy

The bundled page has no TAP mode. A custom page can send the frames of `wifi_tx_drain()` to `ws-net-proxy` over a WebSocket and give each frame that it receives to `wifi_rx_push(frame)`, with the NAT off. The station is handed a frame only when it is addressed to its MAC or to a group; other unicast is dropped. The firmware then has a real Linux network interface: ICMP, inbound connections and mDNS work. The proxy and the TAP script are in this repository's `tools/`, not in a release, so run these steps from a checkout.

The soft AP answers the firmware's DHCP and its ARP for the gateway itself. `wifi_set_host_link(true)` leaves both to the machine behind the frames, for one that runs its own DHCP server and owns the gateway address. It has no effect while the NAT is on.

#### 1. Create TAP interface with NAT

```sh
sudo ./tools/setup-tap.sh
```

This creates `tap0` with IP `192.168.4.1/24`, enables IP forwarding, and adds iptables NAT rules. Run `sudo ./tools/setup-tap.sh --teardown` to clean up.

#### 2. Start the WebSocket proxy

```sh
pip install websockets
python3 tools/ws-net-proxy.py
```

It listens on `ws://localhost:8765` by default. The emulator's source tree also has the same proxy in Rust (`cargo build --release --features ws-proxy --bin ws-net-proxy`), which binds `0.0.0.0` by default.

#### 3. Connect from the page

Open a binary WebSocket to `ws://localhost:8765`. Each message is one Ethernet frame. `wifi_tx_drain()` returns the firmware's frames, each with a `u32` little-endian length before it.

#### Proxy options

| Flag | Default | Description |
|------|---------|-------------|
| `--tap NAME` | `tap0` | TAP interface name |
| `--port PORT` | `8765` | WebSocket listen port |
| `--host ADDR` | `localhost` | Bind address |

#### Verifying connectivity

After the firmware gets an IP (`192.168.4.2`), you can verify the network path:

```sh
# From the host, ping the emulated device
ping 192.168.4.2

# Watch traffic on the TAP interface
sudo tcpdump -i tap0 -n
```

## WiFi Configuration

The web UI has SSID and Password fields in the toolbar:

| Field | Default | Description |
|-------|---------|-------------|
| WiFi SSID | `myssid` | Must match the SSID configured in your firmware |
| Password | `mypassword` | WPA2-PSK passphrase (8-63 chars). Leave empty for Open mode |

These are applied when firmware is loaded. To change them, reload the firmware.

## BLE Central API

The built-in BLE controller has a virtual phone (a BLE central) that JavaScript drives. The emulator ends the link layer and L2CAP. JavaScript sends and receives ATT PDUs, so a `navigator.bluetooth` replacement does GATT itself. Load the app ELF with `load_app_elf` first: BLE interception needs its symbols.

| Method | Description |
|--------|-------------|
| `ble_scan(enable)` | Turn the scanner on or off |
| `ble_connect(addr)` | Connect to an advertiser. `addr` is 6 bytes, MSB first. The result comes as a `CONNECTED` event |
| `ble_disconnect(conn)` | End the link. The firmware gets Disconnection Complete, reason 0x13 |
| `ble_att_send(conn, pdu)` | Send one ATT PDU on CID 0x0004. The emulator fragments it into ACL packets |
| `ble_event_drain()` | All events since the last call: `[u32 len LE][u8 type][body]...`. `len` covers the type and the body |

| Type | Event | Body |
|------|-------|------|
| `0x01` | `ADV_REPORT` | `addr[6]`, `addr_type u8`, `connectable u8`, `rssi i8`, `adv_len u8`, `adv[]`, `rsp_len u8`, `rsp[]` |
| `0x02` | `CONNECTED` | `conn u16`, `addr[6]`, `status u8` (0 = OK; 0x3E and `conn` 0xFFFF when no connectable advertiser has `addr`) |
| `0x03` | `DISCONNECTED` | `conn u16`, `reason u8` (0x16 after `ble_disconnect`; the firmware's reason when it disconnects; 0x08 after a chip reset) |
| `0x04` | `ATT_RX` | `conn u16`, `pdu[]` (one reassembled SDU from CID 0x0004) |

An `ADV_REPORT` comes when scanning starts, when the firmware turns advertising on, and when it changes its advertising or scan response data. There is no event when advertising stops. The central accepts each L2CAP connection parameter update and replies Pairing Not Supported to SMP. It has no supervision timeout, so JavaScript can pause between batches. One connection at a time is supported.

### HCI forwarding

A BLE host stack in the page (for example Bumble in Pyodide) can take the firmware's HCI instead of the virtual central, as `--ble-hci tcp:` does natively. The firmware's packets are not processed in the emulator: the page carries them both ways.

| Method | Description |
|--------|-------------|
| `enable_ble_forwarding()` | Forward the firmware's HCI to the page. Call it before `load_app_elf` |
| `ble_hci_tx_drain()` | HCI packets from the firmware since the last call: `[u32 len LE][H4 packet]...` |
| `ble_hci_has_tx()` | Whether `ble_hci_tx_drain` has packets |
| `ble_hci_rx_push(packet)` | One H4 packet from the page's controller to the firmware. ACL longer than 251 bytes is fragmented |

## Browser NAT API

The emulator can end the firmware's IPv4 TCP and UDP itself, so the page needs no TAP and no frame proxy. Each TCP flow and each UDP datagram comes to JavaScript as an event. The page carries TCP to a byte relay (for example a WebSocket to TCP relay) and answers UDP itself (DNS, SNTP). `net_set_relay` (see [Relay API](#relay-api)) does all of this inside the module. TLS stays end to end. The soft AP still answers DHCP and ARP, and the emulator answers ICMP echo. On an Ethernet NIC (OpenETH, DW GMAC) the NAT answers DHCP and ARP itself. IPv6 is not routed.

The page can also be a peer on the firmware's link, for example a Matter commissioner after BLE provisioning. It opens UDP sockets on the NAT's link-local IPv6 address and can join IPv6 multicast groups, such as `ff02::fb` for mDNS. The NAT answers Neighbor Discovery for its own address only.

| Method | Description |
|--------|-------------|
| `net_enable(on)` | Send the firmware's frames to the NAT instead of `wifi_tx_drain`, which returns nothing while the NAT is on. `false` closes every open flow with a `TCP_CLOSE` abort |
| `net_event_drain()` | All events since the last call, in the BLE event format |
| `net_tcp_connect(guest_port)` | Open a TCP connection from the NAT to the firmware's `guest_port`, for a connection from the network, and return the flow ID. It has no `TCP_OPEN`; otherwise it is a flow as the firmware's are. A firmware port with no server gives a `TCP_CLOSE` abort |
| `net_tcp_opened(id, ok)` | The relay connected the flow, or failed. A failure resets the firmware's connection |
| `net_tcp_send(id, data)` | Bytes from the remote host to the firmware |
| `net_tcp_close(id, abort)` | The remote host sent FIN (`false`) or failed (`true`). After a FIN the firmware can still send |
| `net_udp_send(guest_port, src_ip, src_port, data)` | One datagram to the firmware's `guest_port`, from the 4-byte `src_ip` and `src_port` |
| `net_local_ipv6()` | The NAT's 16-byte link-local IPv6 address, which the `net_udp6_*` sockets send from |
| `net_udp6_open(port)` | Open a UDP socket on the NAT's IPv6 address and return its ID. `0` picks a free port. A port opens once |
| `net_udp6_send(id, dst_ip, dst_port, data)` | One datagram from socket `id` to the 16-byte `dst_ip` and `dst_port` |
| `net_udp6_close(id)` | Close socket `id` |
| `net_join_multicast(group)` | Receive the 16-byte IPv6 multicast `group` on the sockets |

| Type | Event | Body (little-endian) |
|------|-------|------|
| `1` | `TCP_OPEN` | `id u32`, `dst_ip[4]`, `dst_port u16` |
| `2` | `TCP_DATA` | `id u32`, bytes from the firmware |
| `3` | `TCP_CLOSE` | `id u32`, `abort u8` (0 = firmware FIN after all its data, 1 = firmware reset or flow removed). An abort can follow a FIN for the same flow |
| `4` | `UDP` | `guest_port u16`, `dst_ip[4]`, `dst_port u16`, payload |
| `5` | `UDP6` | `id u32`, `src_ip[16]`, `src_port u16`, payload: a datagram to socket `id` |

The NAT completes the firmware's handshake at once and holds the firmware's bytes until `net_tcp_opened(id, true)`. Flow IDs are not used again, also after `net_enable(false)` or `restart()`. Calls for a flow that is gone do nothing, because a close can cross a call from the page. `restart()` closes every open flow with an abort. The `net_udp6_*` sockets stay open across `restart()` and `net_enable(false)`. A flow whose firmware stays silent for 150 s, keep-alive probes included, closes with an abort. The NAT keeps the host's bytes for the firmware with no limit, so a fast download into slow firmware uses page memory. With `net_set_relay`, the relay's flow control holds each flow to 256 KiB. The methods throw when the network is off and on bad arguments.

## Host-controlled clock

A host that owns virtual time (a test bench with its own stimuli and device models) drives the emulator with `run_until` and reads time from `cycles`:

| Method | What it does |
|---|---|
| `run_until(cycles)` | Run for at most `cycles` of emulated time. A wait (`wfi`/`waiti`) is skipped to its wake-up or to the bound, whichever comes first, and the harts are still waiting at the bound. Returns UART output, like `run_batch`. |
| `run_batch(count)` | Run about `count` instructions, shared between the running harts. A wait runs on to its wake-up, so emulated time can pass `count` by up to a million cycles. |
| `cycles()` | Emulated time in CPU-clock cycles: the clock the firmware's timers count, the same on single- and dual-core chips. |
| `cycles_per_us()` | CPU-clock cycles per microsecond now. It follows the clock the firmware sets; for time, use `emulated_us()`. |
| `emulated_us()` | Emulated time in microseconds since the chip's reset. It stays right when the firmware changes its CPU frequency, so use it for a speed readout. |

After `run_until(n)`, `cycles()` has advanced by `n`, or by less when the run stopped early: a restart, a fault, or a virtual part that has not answered. A breakpoint instruction in the firmware does not stop it: the chip takes its breakpoint exception (RISC-V) or debug exception (Xtensa) and runs on. Read `cycles()` after each call instead of adding `n`. One exception to the bound: while the ESP32-C6 LP core runs, it can be passed by up to 9 cycles, the rest of one LP-core instruction.

`cycles()` counts CPU-clock cycles at whatever clock the firmware runs, so convert a difference of two readings with the `cycles_per_us()` of that interval; dividing the total is only right while the firmware keeps one CPU frequency. It starts again from zero at a chip reset.

## Camera frames

On ESP32-S2, S3, P4 and S31 the page can be the sensor on the DVP camera receiver, and see the frames the firmware received.

| Method | What it does |
|---|---|
| `camera_attach_host_source(on)` | Put the page's sensor on the receiver's bus, or take it off. Throws on a chip with no receiver, and while a co-simulated camera sensor is on the receiver's bus |
| `camera_push_frame(jpeg)` | Queue a whole JPEG frame. A frame sent while `camera_capturing()` is false is lost, as on the wire |
| `camera_push_frame_fmt(data, fourcc, width, height)` | Queue a frame in a declared format: `fourcc` is four ASCII characters, little-endian (`RGBP` RGB565 high byte first, `RGBR` low byte first, `UYVY`, `YUYV`, `YVYU`, `VYUY`, `GREY`, `JPEG`). Throws when a raw frame's length is not its geometry's |
| `camera_capturing()` | Whether the receiver is started, clocked and has the page's sensor |
| `camera_host_queue_len()` | Frames queued and not yet started. Keep one or two ahead |
| `camera_set_fps(fps)` | The rate frames are paced at, in emulated time. It holds across `restart()` |
| `camera_attach_host_sink(on)` | Start or stop keeping the frames the firmware receives. Sixteen wait; past that the oldest is dropped |
| `camera_sink_len()` | Frames kept and not yet drained |
| `camera_frame_drain()` | The oldest kept frame as the firmware received it, cut short where its descriptor chain was, or `undefined` |
| `camera_frame_format()` | The last drained frame's `(width << 20) \| (height << 8) \| fps`, 0 before the first. A JPEG frame's width and height are 0 |
| `camera_frame_fourcc()` | The last drained frame's fourcc, 0 before the first |

## External RAM (PSRAM)

The board's external RAM is fitted before the chip first runs, as
`--psram-size` does on the command line ([PSRAM Size](CLI.md#psram-size) has
the sizes each chip's device can name). An ESP32-S3 board with a 2 MB quad
part is `set_psram_size(2 * 1024 * 1024)`.

| Method | What it does |
|---|---|
| `set_psram_size(bytes)` | Fit a device of `bytes`, or none with 0: the device's answer to the driver's probe and the memory behind it change together. Throws on a size the chip's device cannot name, on a chip without external RAM, and once the chip has run |
| `psram_size()` | The size fitted, in bytes: the chip's default until set, 0 with no device |

## SD card API

On ESP32-P4 the MIPI CSI path has two calls, the command line's `--csi-sensor`
and `--csi-fps`.

| Method | What it does |
|---|---|
| `set_csi_sensor(spec)` | Answer a camera sensor's SCCB probe: `NAME` or `NAME@ADDR`, one of `sc2336`, `ov2710`, `ov5647`, `sc202cs`. Throws on a name it does not know |
| `set_csi_fps(fps)` | Frame rate of the CSI test pattern, 1 to 240 |

A page gives the firmware an SD card, and saves it back, with two calls.

| Method | What it does |
|---|---|
| `sd_attach(image, options)` | Put in an SD card holding `image`, a `Uint8Array` of whole 512-byte blocks. `options` are the words of `--sd` after the file name: `""` for the SDMMC slot (ESP32-P4, S3, S31), `"cs=3"` for an SPI bus of any chip, and `ro`, `slot=N`, `cd=PIN`. Before `load_firmware` the firmware boots with the card in; later the card is put in while it runs. Throws for an image under 512 KiB, on a chip with no SDMMC host when there is no `cs=`, and when a card is already in |
| `sd_eject()` | Take the card out while the firmware runs: the slot answers as an empty one. Throws with no card in. `sd_attach` then puts a card in again |
| `sd_image()` | The card's image as the firmware left it, a `Uint8Array`, or `undefined` with no card |
| `nand_attach(image, options)` | Put a serial NAND flash on an SPI bus. `image` is a `Uint8Array` saved by `nand_image`, or an empty one for a blank device. `options` are the words of `--nand` after the file name, such as `"cs=23"` or `"cs=23,chip=zb35q01c"`. Keep a separate image per NAND model. Call it before `load_firmware`; the device stays through `restart` |
| `nand_image()` | The NAND's image as the firmware left it, a `Uint8Array`, or `undefined` with no device. It is as long as the last page written needs |

The card stays in through `restart()`. The firmware sees a card of the image's last whole 512 KiB, as with `--sd`.

## Console stream

`set_console(mode)` chooses the stream `run_batch` returns, as `--console`
does: `"auto"` (the default), `"uart0"`, `"usb-jtag"` or `"usb-cdc"`. Use it
when a firmware logs to two streams and every line shows twice (`"auto"`
already shows a line logged to UART0 and to a USB CDC-ACM port once). It throws
for another word, and for `"usb-cdc"` on a chip with no USB-OTG port.

## Faults and firmware panics

A CPU fault stops the machine. So does a firmware panic once `load_app_elf` has loaded the app ELF: the emulator intercepts `esp_panic_handler`, `abort` and `esp_system_abort` and stops there, as the native CLI does with `--elf`.

| Method | What it does |
|---|---|
| `faulted()` | Whether a fault or an intercepted panic stopped the machine. `run_batch` and `run_until` then run nothing and return an empty string until `restart()` |
| `fault_report()` | The abort reason, the faulting PC and a backtrace, as the native CLI prints them. Symbolicated when the app ELF is loaded. Empty when not faulted |
| `set_panic_intercept(on)` | `false` lets the firmware's own panic handler run, print its `Guru Meditation Error` report and reboot (the CLI's `--no-panic-intercept`). Call it before `load_app_elf` |

Check `faulted()` after each run call, next to `needs_restart()`.

## Limitations

- **A host program** — Real networking needs `esp-emu-relay` on the host
- **Relay: IPv4 only, TCP port forwards only** — a UDP server in the firmware gets datagrams only from a host that it sent to first. A datagram larger than 1472 bytes does not reach the firmware. A UDP flow with no datagram for 60 s closes, and after a refusal the datagrams to that target are dropped for 30 s
- **Performance** — WASM runs ~2-5x slower than native. TCP-heavy workloads may experience higher latency
- **Pacing** — Emulated time is held to the host clock: when firmware idles (WFI, `vTaskDelay`) the worker waits the difference in `setTimeout` instead of running ahead, so delays and timeouts take real time as on a board. With the network attached each wait is capped at 5 ms so incoming frames are not left queued
- **TAP proxy: custom pages, Linux only** — The bundled page has no TAP mode. The proxy supports one browser tab at a time per TAP interface

## Troubleshooting

### "WASM module loaded" never appears
- Make sure you're serving via HTTP (`python3 serve.py 8080` in `www/`), not opening `index.html` directly (`file://` URLs block WASM imports)

### Firmware doesn't connect to WiFi
- Check that the SSID/Password fields match your firmware's WiFi configuration
- The fields must be set **before** clicking Load Firmware

### "Cannot reach the relay"
- Start the relay with the command from the **Network** panel and keep its window open
- Check that the URL in the **Network** panel has the address that the relay printed
- From an HTTPS page, use `ws://127.0.0.1`, `ws://localhost` or a `wss://` URL

### "The relay refused HOST:PORT: REASON"
- `no public address`: the host does not resolve, or it resolves only to a loopback, private or reserved address, or it is the gateway address. The relay gives one answer for both cases, so that a page cannot learn which private names exist; with `--allow-private`, a name that does not resolve gets `502 lookup failed`. Add `--allow-private` to the command from the **Network** panel (see [This computer and your network](#this-computer-and-your-network))
- `token required`: the relay has another token than the page. Stop the relay and start it with the command from the **Network** panel
- `host not allowed` or `port not allowed`: the relay runs with `--allow-host` or `--allow-port`, and the target is not on the list
- `origin not allowed`: the relay runs with `--allow-origin`, and this page is not on the list

### Staircase text in terminal
- This is fixed by `convertEol: true` in the terminal config. If you see it, hard-refresh the page (Ctrl+Shift+R)

## File Structure

```
www/
├── index.html          # Main page: controls, terminal, live dashboard
├── app.js              # UI orchestration, worker communication
├── relay-download.js   # Picks the esp-emu-relay archive for the visitor's OS and CPU
├── worker.js           # Web Worker: WASM emulation loop, relay URL
├── button-demo.html    # Virtual parts demo: C3 firmware + a push button (PARTS.md)
├── sensor-demo.html    # Virtual parts demo: C3 firmware + an I2C sensor (PARTS.md)
├── thermometer-demo.html # Virtual parts demo: C3 firmware + an SPI thermometer (PARTS.md)
├── co2-demo.html       # Virtual parts demo: C3 firmware + a serial CO2 sensor (PARTS.md)
├── encoder-demo.html   # Virtual parts demo: C6 firmware + a rotary encoder on PCNT (PARTS.md)
├── servo-demo.html     # Virtual parts demo: C3 firmware + a servo read as PWM (PARTS.md)
├── adc-demo.html       # Virtual parts demo: C3 firmware + a potentiometer on an ADC pad (PARTS.md)
├── audio-demo.html     # Virtual parts demo: C3 firmware + a microphone and an amplifier on I2S, heard and spoken into (PARTS.md)
├── ir-demo.html        # Virtual parts demo: C3 firmware + an IR remote timed by RMT (PARTS.md)
├── dht-demo.html       # Virtual parts demo: C3 firmware + a DHT22 timed on one wire (PARTS.md)
├── ws2812-demo.html    # Virtual parts demo: C3 firmware + a WS2812 strip driven by RMT (PARTS.md)
├── oled-demo.html      # Virtual parts demo: C3 firmware + an OLED screen the page draws (PARTS.md)
├── mosaico/            # An ESP-Mosaico (ESP32-S31) with its parts round the screen, running Vibe Mode (its README.md)
├── camera-demo.html    # Virtual parts demo: S3 or P4 firmware + camera sensors on DVP and CSI (PARTS.md)
├── hosted-demo.html    # Two chips: an ESP32-P4 host and its ESP32-C5 co-processor over ESP-Hosted (HOSTED.md)
├── cosim.js            # CosimPump: connects the emulator to each part's worker
├── part-worker.js      # Web Worker: runs one part, a WebAssembly module
├── chip-worker.js      # Web Worker: runs one chip under a CosimPump, for a page with several
├── sdio-bridge.js      # Joins one chip's SD/MMC host to another's SDIO slave (HOSTED.md)
├── vendor/
│   └── esp_cosim_pb.js # JavaScript bindings for proto/esp_cosim.proto
└── pkg/                # the emulator, as WebAssembly
    ├── esp_emu.js      # JS bindings
    └── esp_emu_bg.wasm # WASM binary

esp-emu-relay/          # esp-emu-relay: WebSocket relay for TCP and UDP, its own Cargo workspace

tools/
├── setup-tap.sh        # Create/teardown TAP interface with NAT
└── ws-net-proxy.py     # WebSocket-to-TAP proxy for custom pages
```
