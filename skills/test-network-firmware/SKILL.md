---
name: test-network-firmware
description: Test Wi-Fi or Ethernet ESP-IDF firmware on the esp-emu emulator with no access point, no board and no root. Reach the firmware's HTTP, MQTT or socket server from the host through a forwarded port, and soak it with requests while watching for a crash or restart. Use for web servers, REST APIs, OTA, MQTT, provisioning and endurance tests of network code.
---

# Test network firmware on esp-emu

The emulator carries its own Wi-Fi access point, DHCP and DNS, and passes the
firmware's connections through ordinary host sockets. Needs an esp-emu that
has `--fail-text` (`esp-emu --help | grep -e --fail-text`).

The example is run on `test_apps/skill_demo` of the esp-emu repository: a
Wi-Fi station with an HTTP server that answers `GET /hello` with a count.

1. **Match the Wi-Fi settings.** The built-in access point is `myssid` with
   password `mypassword` (WPA2 and WPA3). Build the firmware with those, or
   name its own:

   ```sh
   esp-emu ... --wifi-ssid 'Office' --wifi-password 'secret123'   # '' = open network
   ```

   ESP32-P4 has no radio: build it for Ethernet.

2. **Always pass `--net user`,** with a subnet and the ports to forward. It
   needs no setup on any OS:

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin --elf build/skill_demo.elf \
           --net "user,net=10.0.2.0/24,hostfwd=tcp:127.0.0.1:18080-:80"
   # net: got ip 10.0.2.2
   ```

   The firmware gets `10.0.2.2`; the gateway and DNS server are `10.0.2.1`.
   `hostfwd=PROTO:HOST_ADDR:HOST_PORT-:FIRMWARE_PORT` opens a port on the host
   that leads to the firmware; `tcp` or `udp`, repeatable.

3. **Make it a test.** Start the emulator in the background with a fail text,
   wait for the address, send the requests, then stop it:

   ```sh
   esp-emu --chip esp32c3 --firmware build/merged-binary.bin --elf build/skill_demo.elf \
       --net "user,net=10.0.2.0/24,hostfwd=tcp:127.0.0.1:18080-:80" \
       --fail-text 'Rebooting...' --timeout 120s > console.log 2>&1 &
   until grep -q 'net: got ip' console.log; do sleep 0.2; done
   for i in $(seq 200); do
     curl -sf http://127.0.0.1:18080/hello >/dev/null || { echo "request $i failed"; break; }
   done
   curl -s http://127.0.0.1:18080/hello      # hello 201
   kill -INT %1; wait %1; echo "exit $?"     # exit 0
   ```

   Exit code 0 means the emulator was still running when it was stopped. Had
   the firmware crashed or restarted during the requests, the emulator would
   have exited by itself with code 1, `curl` would have failed, and
   `console.log` would hold the backtrace.

4. **Check the firmware's side too.** When the firmware can report what it
   saw, ask it from a run script instead of stopping the emulator (see the
   `run-firmware` skill): `write-serial: 'status\n'`, then
   `wait-serial: 'requests=200'`.

## Pitfalls

- **Without `--net`, Linux uses the `tap0` device if one exists.** A test that
  must run the same everywhere names `--net user`.
- **Without `net=` the subnet is `192.168.4.0/24`,** the one ESP-IDF gives a
  firmware's own soft AP, and the emulator warns that this default will
  change. Pass `net=` and the test keeps working.
- **The firmware's address is not reachable from the host.** `ping 10.0.2.2`
  fails; only `hostfwd` ports are open.
- **`hostfwd` with an empty host address** (`tcp::18080-:80`) listens on every
  interface. Write `127.0.0.1` unless others should reach it.
- **A `delay` in a script is not a window for the host's requests:** the host
  and the chip keep different clocks. Wait for a line, or stop the emulator
  from the shell as in step 3.
- **`tcpdump` sees nothing:** the frames never reach a host interface.
  `RUST_LOG=esp_emu::host::net_user=trace` logs them instead.
- **About 60 ms a request** on this firmware: an HTTP soak of thousands of
  requests takes minutes.

More: `docs/guides/NETWORKING.md` in the esp-emu repository: a server on your
own machine reached through the gateway address, `restrict=yes` to block
everything the firmware sends, TAP networking, IPv6 and mDNS.
