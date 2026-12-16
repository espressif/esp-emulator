//! `esp-emu-relay`: gives the browser emulator's firmware TCP and UDP access to hosts, and
//! forwards ports on this computer to the firmware.

use std::io::{self, IsTerminal, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::exit;
use std::time::Duration;

use esp_emu_relay::conn::{reload_on_change, tls_config, Tls};
use esp_emu_relay::inbound::Forward;
use esp_emu_relay::policy::any_address;
use esp_emu_relay::server::{self, Config};
use esp_emu_relay::settings::{file_args, public_problems, VALUE_OPTIONS};

const USAGE: &str = "\
Usage: esp-emu-relay [OPTIONS]

  --version              print the version and exit
  --config FILE          read options from FILE, one per line (see below)
  --public               serve the public: require the settings it needs, refuse unsafe ones
  --check-config         check the options, print the settings and exit
  --port N               listen on port N (default 8787)
  --bind ADDR            listen on ADDR (default 127.0.0.1)
  --allow-origin PATTERN accept only pages from PATTERN, such as https://*.example.com
  --allow-host PATTERN   connect only to hosts that match PATTERN, such as *.example.com
  --allow-port N         connect only to port N
  --token TOKEN          every request but GET /version must carry TOKEN (16 to 128 letters,
                         digits, - or _); the emulator page gives a command with its own token
  --allow-private        also connect to loopback, private and link-local addresses
                         (needs a loopback --bind)
  --forward HPORT:FPORT  give connections to port HPORT on the --bind address to port FPORT
                         of the firmware, such as --forward 8080:80
  --max-connections N    open connections from all clients, flows included (default 256)
  --max-connections-per-ip N
                         open connections and flows per client address (default 64)
  --max-flow-time SECS   close a flow that is open for SECS (default: no limit; 3600 with --public)
  --max-mib-per-hour N   close the flows of a client address that moves N MiB in an hour,
                         up and down together, and refuse it new ones (default: no limit; 100 with
                         --public)
  --trusted-proxy CIDR   take the client address from the last X-Forwarded-For entry of
                         connections from CIDR, such as a CDN in front of the relay (needs
                         --proxy-client-ca, unless CIDR is a loopback range)
  --proxy-client-ca FILE a --trusted-proxy connection must also show a TLS client certificate from a
                         CA in this PEM file, because a CDN's addresses serve all its customers
                         (needs --tls-cert); none only when the proxy alone can reach the
                         relay's port, over a private network, not when the port is open to a
                         CDN's public addresses
  --idle-timeout SECS    close a flow with no data for SECS (default 300)
  --tls-cert FILE        serve wss:// with this PEM certificate chain (needs --tls-key); the relay
                         loads it and its key again when the files change
  --tls-key FILE         the PEM private key of --tls-cert

Each --allow-* option, --trusted-proxy and --forward repeats or takes a comma-separated list; with no --allow-*
list, that kind is not limited. With no --token and no --allow-origin, the relay makes a random token and
prints the URL with it, so that other web pages cannot use the relay. The per-client limits count an IPv6 client by its /56 prefix. '*' matches one DNS label. Without --allow-private, the relay
never connects to a private, loopback or link-local address. The firmware reaches this computer's
loopback address through its gateway address.

A configuration file has one option per line without its leading --, as name = value, or a switch
(public, allow-private) alone or as name = true; # starts a comment. Its options add up
with those on the command line, as if they were all given there.

--public makes each TCP flow start with a TLS ClientHello whose server name passes --allow-host,
refuses UDP flows, and with --trusted-proxy serves only the trusted proxies. It refuses to start
without https:// --allow-origin origins (a * only as the first label of a name with three more labels),
exact --allow-host names, --allow-port, --tls-cert and --proxy-client-ca for a --trusted-proxy (with
--proxy-client-ca none, neither TLS nor a CA file), and with --allow-private or --forward. It answers
/listen and /accept only when there are forwards.";

/// Defaults that --public sets when the options leave them unlimited.
const PUBLIC_FLOW_TIME: Duration = Duration::from_secs(3600);
const PUBLIC_MIB_PER_HOUR: u64 = 100;
/// How often the relay looks for a renewed certificate.
const TLS_RELOAD_CHECK: Duration = Duration::from_secs(30);

// A double-clicked binary's window closes on exit, so wait for Enter to show the error
fn fail(message: &str) -> ! {
    eprintln!("{message}");
    if io::stdin().is_terminal() {
        eprintln!("Press Enter to close.");
        let _ = io::stdin().read(&mut [0u8]);
    }
    exit(1);
}

fn usage_error(message: &str) -> ! {
    eprintln!("esp-emu-relay: {message}\n\n{USAGE}");
    exit(2);
}

fn number<T: std::str::FromStr>(flag: &str, value: &str) -> T {
    value.parse().unwrap_or_else(|_| usage_error(&format!("{flag}: '{value}' is not valid")))
}

fn list(value: &str) -> impl Iterator<Item = String> + '_ {
    value.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

/// Where the relay's token comes from, for the startup message.
#[derive(PartialEq)]
enum TokenFrom {
    None,
    Option,
    Random,
}

// The command line with each --config FILE replaced by the options in FILE
fn expand_config(args: impl Iterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut args = args;
    while let Some(arg) = args.next() {
        if arg != "--config" {
            out.push(arg);
            continue;
        }
        let Some(path) = args.next() else { usage_error("--config needs a value") };
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| fail(&format!("--config {path}: {e}")));
        out.extend(file_args(&text).unwrap_or_else(|e| usage_error(&format!("{path}: {e}"))));
    }
    out
}

struct Parsed {
    addr: SocketAddr,
    config: Config,
    allow_private: bool,
    token_from: TokenFrom,
    public: bool,
    check: bool,
    /// The certificate, key and client CA files, for reloading
    tls_files: Option<(PathBuf, PathBuf, Option<PathBuf>)>,
}

fn parse_args() -> Parsed {
    let mut port: u16 = 8787;
    let mut bind = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut config = Config::default();
    let (mut cert, mut key, mut client_ca) = (None::<PathBuf>, None::<PathBuf>, None::<PathBuf>);
    // --proxy-client-ca none: a firewall, not a certificate, restricts the trusted proxies
    let mut proxy_by_network = false;
    let mut allow_private = false;
    let (mut public, mut check) = (false, false);
    let mut args = expand_config(std::env::args().skip(1)).into_iter();
    while let Some(flag) = args.next() {
        if flag == "-h" || flag == "--help" {
            println!("{USAGE}");
            exit(0);
        }
        if flag == "-V" || flag == "--version" {
            println!("esp-emu-relay {}", esp_emu_relay::VERSION);
            exit(0);
        }
        if flag == "--allow-private" {
            allow_private = true;
            continue;
        }
        if flag == "--public" {
            public = true;
            continue;
        }
        if flag == "--check-config" {
            check = true;
            continue;
        }
        if !flag.strip_prefix("--").is_some_and(|name| VALUE_OPTIONS.contains(&name)) {
            usage_error(&format!("unknown option {flag}"));
        }
        let Some(value) = args.next() else { usage_error(&format!("{flag} needs a value")) };
        match flag.as_str() {
            "--port" => port = number(&flag, &value),
            "--bind" => bind = number(&flag, &value),
            "--allow-origin" => config.policy.origins.extend(list(&value)),
            "--allow-host" => config.policy.hosts.extend(list(&value)),
            "--allow-port" => config.policy.ports.extend(list(&value).map(|p| number::<u16>(&flag, &p))),
            "--max-connections" => config.max_connections = number(&flag, &value),
            "--max-connections-per-ip" => config.max_connections_per_ip = number(&flag, &value),
            "--max-flow-time" => config.max_flow_time = Some(Duration::from_secs(number(&flag, &value))),
            "--max-mib-per-hour" => config.max_bytes_per_ip = Some(number::<u64>(&flag, &value).saturating_mul(1 << 20)),
            "--trusted-proxy" => {
                for c in list(&value) {
                    config.trusted_proxies.push(c.parse().unwrap_or_else(|e| usage_error(&format!("--trusted-proxy: {e}"))));
                }
            }
            "--idle-timeout" => config.idle = Duration::from_secs(number(&flag, &value)),
            "--tls-cert" => cert = Some(value.into()),
            "--tls-key" => key = Some(value.into()),
            "--proxy-client-ca" if value == "none" => proxy_by_network = true,
            "--proxy-client-ca" => client_ca = Some(value.into()),
            "--token" => {
                if !server::token_valid(&value) {
                    usage_error("--token takes 16 to 128 letters, digits, '-' or '_'");
                }
                config.token = Some(value);
            }
            "--forward" => {
                for f in list(&value) {
                    config.forwards.push(f.parse::<Forward>().unwrap_or_else(|e| usage_error(&format!("--forward: {e}"))));
                }
            }
            _ => usage_error(&format!("unknown option {flag}")),
        }
    }
    let loopback_only = config.trusted_proxies.iter().all(|c| c.is_loopback());
    if client_ca.is_some() && proxy_by_network {
        usage_error("--proxy-client-ca takes a CA file or none, not both");
    }
    if client_ca.is_none() && !proxy_by_network && !loopback_only {
        usage_error("--trusted-proxy needs --proxy-client-ca FILE, or none (see --help)");
    }
    if (client_ca.is_some() || proxy_by_network) && config.trusted_proxies.is_empty() {
        usage_error("--proxy-client-ca needs --trusted-proxy, because it checks only the connections of a trusted proxy");
    }
    let tls_files = match (&cert, &key) {
        (Some(cert), Some(key)) => Some((cert.clone(), key.clone(), client_ca.clone())),
        _ => None,
    };
    config.tls = match (cert, key) {
        (Some(cert), Some(key)) => {
            Some(Tls::new(tls_config(&cert, &key, client_ca.as_deref()).unwrap_or_else(|e| fail(&format!("TLS: {e}")))))
        }
        (None, None) if client_ca.is_some() => usage_error("--proxy-client-ca needs --tls-cert and --tls-key"),
        (None, None) => None,
        _ => usage_error("--tls-cert and --tls-key go together"),
    };
    config.proxy_client_cert = client_ca.is_some();
    config.proxy_by_network = proxy_by_network;
    // Any web page open in the browser could otherwise use the relay
    let token_from = match (&config.token, config.policy.origins.is_empty()) {
        (Some(_), _) => TokenFrom::Option,
        (None, true) => {
            config.token = Some(server::random_token());
            TokenFrom::Random
        }
        (None, false) => TokenFrom::None,
    };
    if allow_private {
        if !bind.is_loopback() {
            usage_error("--allow-private needs a loopback --bind, so that other machines cannot reach your network");
        }
        config.resolver.address_ok = any_address;
    }
    // One per-client cap: a flow is a connection too, so the connection cap is reached first
    config.max_flows_per_ip = config.max_connections_per_ip;
    if public {
        config.require_sni = true;
        config.proxy_only = !config.trusted_proxies.is_empty();
        config.max_flow_time.get_or_insert(PUBLIC_FLOW_TIME);
        config.max_bytes_per_ip.get_or_insert(PUBLIC_MIB_PER_HOUR << 20);
        let problems = public_problems(&config, allow_private);
        if !problems.is_empty() {
            eprintln!("esp-emu-relay: --public needs:");
            for problem in problems {
                eprintln!("  {problem}");
            }
            exit(2);
        }
    }
    Parsed { addr: SocketAddr::new(bind, port), config, allow_private, token_from, public, check, tls_files }
}

fn describe<T: ToString>(items: &[T], none: &str) -> String {
    if items.is_empty() {
        none.to_string()
    } else {
        items.iter().map(T::to_string).collect::<Vec<_>>().join(", ")
    }
}

// What the relay accepts, for its start and for --check-config
fn print_settings(addr: SocketAddr, config: &Config, allow_private: bool, public: bool) {
    println!("Listen: {addr}, {}", if config.tls.is_some() { "wss://" } else { "ws://" });
    println!("Origins: {}", describe(&config.policy.origins, "any"));
    let any_host = if allow_private { "any host" } else { "any public host" };
    println!("Hosts: {}", describe(&config.policy.hosts, any_host));
    println!("Ports: {}", describe(&config.policy.ports, "any"));
    if config.require_sni {
        println!("TLS server name: must pass the host list; no UDP flows");
    }
    if !config.trusted_proxies.is_empty() {
        let cert = match (config.proxy_client_cert, config.proxy_by_network) {
            (true, _) => ", with a client certificate",
            (false, true) => ", without a certificate (a firewall restricts them)",
            (false, false) => "",
        };
        let only = if config.proxy_only { "; no other connections" } else { "" };
        println!("Trusted proxies: {} ranges{cert}{only}", config.trusted_proxies.len());
    }
    let secs = |d: Option<Duration>| d.map_or("no limit".to_string(), |d| format!("{} s", d.as_secs()));
    let mib = config.max_bytes_per_ip.map_or("no limit".to_string(), |b| format!("{} MiB per hour", b >> 20));
    println!(
        "Limits: {} connections, {} per client, flow time {}, idle {} s, {mib}",
        config.max_connections,
        config.max_connections_per_ip,
        secs(config.max_flow_time),
        config.idle.as_secs()
    );
    for f in &config.forwards {
        println!("Forward: {}:{} -> firmware port {}", addr.ip(), f.host_port, f.guest_port);
    }
    if public {
        println!("Public relay: the settings above passed the --public checks");
    }
}

fn main() {
    let Parsed { addr, config, allow_private, token_from, public, check, tls_files } = parse_args();
    if check {
        print_settings(addr, &config, allow_private, public);
        println!("The options are valid.");
        return;
    }
    if let (Some(tls), Some((cert, key, client_ca))) = (config.tls.clone(), tls_files) {
        reload_on_change(tls, cert, key, client_ca, TLS_RELOAD_CHECK);
    }
    let listener = TcpListener::bind(addr).unwrap_or_else(|e| match e.kind() {
        io::ErrorKind::AddrInUse => fail(&format!(
            "Port {} is in use: a relay may already run. Use --port to pick another port.",
            addr.port()
        )),
        _ => fail(&format!("The relay cannot start: {e}")),
    });
    let forwards = server::bind_forwards(addr.ip(), &config.forwards).unwrap_or_else(|e| match e.kind() {
        io::ErrorKind::AddrInUse => fail(&format!("{e}. Another program uses the port: pick another HPORT in --forward.")),
        _ => fail(&format!("The relay cannot start: {e}")),
    });
    println!("ESP Emulator Relay {} is running.", esp_emu_relay::VERSION);
    let (base, host_note) = match config.tls {
        Some(_) => (format!("wss://HOST:{}", addr.port()), ", where HOST is a name on the certificate"),
        // No page can connect to the wildcard address
        None if addr.ip().is_unspecified() => (format!("ws://HOST:{}", addr.port()), ", where HOST is this computer's address"),
        None => (format!("ws://{addr}"), ""),
    };
    let url = match &config.token {
        Some(token) => format!("{base}/?token={token}"),
        None => base,
    };
    println!("Paste this URL into the emulator page: {url}{host_note}");
    match token_from {
        TokenFrom::Option => println!("The emulator page that gave the --token command connects without the URL."),
        TokenFrom::Random => println!("The token changes each time the relay starts. To keep one, use the command from the emulator page."),
        TokenFrom::None => {}
    }
    print_settings(addr, &config, allow_private, public);
    println!("Keep this window open. Press Ctrl+C to stop.");
    if let Err(e) = server::serve_bound(listener, forwards, config) {
        fail(&format!("The relay stopped: {e}"));
    }
}
