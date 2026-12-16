# Changelog

The changes in each release of `esp-emu-relay`. The relay has its own version,
apart from the emulator's: the first number changes when an emulator page that
was built for the older relay cannot use the new one.

## [2.1.0] - 2026-12-16

This release fixes a crash of the Linux relay at a DNS lookup. It also adds a setting for a relay behind a proxy that cannot show a client certificate.

The emulator page that works with relay 2.0.0 works with this relay too. Nothing changes in how you start it.

### New

- **A proxy without a client certificate**: `--proxy-client-ca none` trusts the proxies in `--trusted-proxy` without a client certificate. Use it only when a firewall or a private network lets nothing but the proxy reach the relay's port. Do not use it when the port is open to the public addresses of a CDN. With `--public`, the relay then needs no `--tls-cert`: the proxy serves `wss://` to the page.

### Fixed

- **Crash at a DNS lookup on Linux**: the Linux relay crashed when it looked up a host name, on a computer whose name service uses `mdns4_minimal` or `myhostname`. Many desktop Linux systems do. The Linux relay now looks names up in `/etc/hosts` and at the DNS servers in `/etc/resolv.conf` only. The download names are the same as before.

## [2.0.0] - 2026-12-03

The relay now has a token, so that only your emulator page can use it. This release also adds a configuration file, limits for each client, and a `--public` mode for a relay that serves many users.

This relay needs the emulator page of a release after emulator 1.3.0. The page of emulator 1.0.0 to 1.3.0 cannot use it with its default settings. That page keeps working with relay 1.0.0, and its install command still installs 1.0.0.

### Upgrading from 1.0.0

- **Start the relay with the command from the page**: the **Network** panel of the page shows a command with the page's token, `esp-emu-relay --token <token>`. Copy it and run it in a terminal. Before, `esp-emu-relay` with no options was enough.
- **A relay with no options prints a URL**: when you start the relay with no `--token`, for example with a double click, it makes a new token and prints a URL such as `ws://127.0.0.1:8787/?token=…`. Paste that URL into **Relay URL** on the page. The token is new at each start.
- **`--max-flows` is removed**: use `--max-connections-per-ip`. It counts all connections of one client address, and its default is 64.
- **`--allow-private` and `--forward` no longer need `--allow-origin`**: the token protects them now.
- **If your own page talks to the relay**: add `token=TOKEN` to the query of every request except `GET /version`. For port forwards, `/listen` now sends a 16-byte session key in its first message, and each `/accept` must carry that key in hex as `session=KEY`.

### New

- **Token**: every request except `GET /version` must carry the relay's token. Before, any web page that was open in your browser could use a relay on your computer. Keep the token secret: a page that has it can use the relay. With `--allow-origin` and no `--token`, the relay has no token and accepts the pages from the allowed origins.
- **Configuration file**: `--config FILE` reads the options from a file, one option on each line. `--check-config` prints the settings that the relay would use, and exits.
- **Public mode**: `--public` is for a relay that serves everyone. The relay starts only when you name the allowed page origins, host names and ports, and give a TLS certificate. It does not start with `--allow-private` or `--forward`. The firmware can open only TLS connections, and only to the allowed host names. UDP is off. Each client address gets at most one hour for a connection and 100 MiB in an hour.
- **Limits**: `--max-connections` (default 256) is for all clients together. `--max-connections-per-ip` (default 64), `--max-flow-time` and `--max-mib-per-hour` are for each client address.
- **Relay behind a proxy or a CDN**: with `--trusted-proxy CIDR`, the limits count the real client behind the proxy, not the proxy's address. With `--proxy-client-ca FILE`, the relay accepts the proxy only when it shows a client certificate from your CA.
- **Certificate reload**: the relay loads `--tls-cert` and `--tls-key` again when the files change. A renewed certificate needs no restart.
- **Log lines**: each line starts with the UTC time and the client address.

Run `esp-emu-relay --help` for the full list of options.

### Fixed

- **The relay stopped taking connections**: about 20 idle connections used all the open files that the system gives the relay, and the relay then stopped. Now the relay keeps running. It closes a new connection above `--max-connections`, and a connection that does not send its request within 10 seconds.
- **Public IPv6 addresses on your own network**: a page could reach this computer and other devices on your network through their public IPv6 addresses. Now the relay refuses the public networks that this computer is on. `--allow-private` allows them again.
- **Port forwards**: an allowed page could take a connection that the relay forwarded for another page. Now only the page that listens for the forwards can take it.
- **Private host names**: the relay gave one answer for a host name that does not exist and another for a name with a private address. A page could use this to learn which names exist on your network. Now both get the same answer.
- **The URL printed with `--bind 0.0.0.0`**: the relay printed `ws://0.0.0.0:PORT`, and no page can connect to that address. It now prints `ws://HOST:PORT` and says that `HOST` is this computer's address.
- **Connections that never ended**: with `--tls-cert`, a client that sent more data after it closed its TLS session kept one relay thread busy forever. Also, a client or a host that stopped reading could keep a connection open past its limits. Both now end.

## [1.0.0] - 2026-11-07

The first release. The relay carries the firmware's TCP, UDP and DNS from the emulator page to the internet, and `--forward` gives a port on your computer to a server in the firmware.
