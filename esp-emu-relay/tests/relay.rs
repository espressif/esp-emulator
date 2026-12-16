use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use esp_emu_relay::http::{percent_decode, read_request};
use esp_emu_relay::inbound::{Forward, CLOSE_REPLACED, MSG_CONNECTION, MSG_FORWARD, MSG_SESSION};
use esp_emu_relay::policy::{is_public, is_public_here, local_net, on_net, pattern_matches, Policy, Refusal, Resolver};
use esp_emu_relay::clients::{client_key, format_utc, Cidr};
use esp_emu_relay::conn::{reload_on_change, tls_config, Tls};
use esp_emu_relay::server::{client_of, random_token, serve, serve_bound, token_valid, Config, WINDOW};
use esp_emu_relay::settings::{file_args, public_origin, public_problems};
use esp_emu_relay::ws::{accept_key, Frame, FrameReader, CLOSE_ERROR, CLOSE_POLICY, CLOSE_PROTOCOL, CLOSE_UNSUPPORTED};
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Error, Message};

fn any_address(_: IpAddr) -> bool {
    true
}

fn loopback_ok() -> Resolver {
    Resolver { address_ok: any_address, ..Resolver::default() }
}

fn fixed_lookup(_: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    Ok(vec![SocketAddr::from(([10, 0, 0, 1], port)), SocketAddr::from(([93, 184, 215, 14], port))])
}

#[test]
fn star_matches_one_label() {
    assert!(pattern_matches("*.cloud.example.com", "api.Cloud.Example.com"));
    assert!(!pattern_matches("*.cloud.example.com", "cloud.example.com"));
    assert!(!pattern_matches("*.cloud.example.com", "a.b.cloud.example.com"));
    assert!(pattern_matches("*.iot.*.example.net", "a1b2-ats.iot.region-1.example.net"));
    assert!(pattern_matches("https://*.*.previews.example.com", "https://mr-1.app.previews.example.com"));
    assert!(!pattern_matches("http://localhost:5173", "http://localhost:51730"));
}

#[test]
fn public_address_table() {
    for private in ["0.1.2.3", "10.1.1.1", "100.64.0.1", "127.0.0.1", "169.254.169.254", "172.31.0.1",
        "192.168.1.1", "198.19.0.1", "224.0.0.251", "255.255.255.255", "168.63.129.16", "::", "::1",
        "::a00:1", "::ffff:8.8.8.8", "64:ff9b::808:808", "64:ff9b:1::a00:1", "2001:db8::1", "2002::1",
        "fd00::1", "fe80::1", "ff02::fb"]
    {
        assert!(!is_public(private.parse().unwrap()), "{private} counted as public");
    }
    for public in ["8.8.8.8", "1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:4700:4700::1111"] {
        assert!(is_public(public.parse().unwrap()), "{public} counted as private");
    }
}

#[test]
fn no_allowlist_allows_any_public_host() {
    let resolver = Resolver { lookup: fixed_lookup, ..Resolver::default() };
    let policy = Policy::default();
    assert!(policy.origin_allowed(None));
    assert!(policy.origin_allowed(Some("https://anything.example")));
    let addr = policy.check("Example.COM.", 4242, &resolver).unwrap();
    assert_eq!(addr, SocketAddr::from(([93, 184, 215, 14], 4242)), "the first public address wins");
}

#[test]
fn allowlists_limit_origins_hosts_and_ports() {
    let resolver = Resolver { lookup: fixed_lookup, ..Resolver::default() };
    let policy = Policy {
        origins: vec!["https://*.example.com".into()],
        hosts: vec!["*.example.com".into()],
        ports: vec![443],
    };
    assert!(policy.origin_allowed(Some("https://app.example.com")));
    assert!(!policy.origin_allowed(Some("https://evil.test")));
    assert!(!policy.origin_allowed(None));
    assert!(policy.check("mqtt.example.com", 443, &resolver).is_ok());
    assert_eq!(policy.check("mqtt.example.org", 443, &resolver), Err(Refusal::HOST));
    assert_eq!(policy.check("93.184.215.14", 443, &resolver), Err(Refusal::HOST));
    assert_eq!(policy.check("mqtt.example.com", 8883, &resolver), Err(Refusal::PORT));
}

#[test]
fn check_refuses_bad_and_private_targets() {
    let policy = Policy::default();
    let resolver = Resolver::default();
    assert_eq!(policy.check("", 443, &resolver), Err(Refusal::BAD_HOST));
    assert_eq!(policy.check("a b", 443, &resolver), Err(Refusal::BAD_HOST));
    assert_eq!(policy.check("example.com", 0, &resolver), Err(Refusal::BAD_PORT));
    assert_eq!(policy.check("127.0.0.1", 443, &resolver), Err(Refusal::NOT_PUBLIC));
    assert_eq!(policy.check("::1", 443, &resolver), Err(Refusal::NOT_PUBLIC));
    assert_eq!(policy.check("localhost", 443, &resolver), Err(Refusal::NOT_PUBLIC));
    let failing = Resolver { lookup: |_, _| Err(std::io::ErrorKind::NotFound.into()), ..Resolver::default() };
    assert_eq!(policy.check("example.com", 443, &failing), Err(Refusal::NOT_PUBLIC), "a missing name looks like a private one");
    let empty = Resolver { lookup: |_, _| Ok(vec![]), ..Resolver::default() };
    assert_eq!(policy.check("example.com", 443, &empty), Err(Refusal::NOT_PUBLIC));
    let private = Resolver { address_ok: any_address, ..failing };
    assert_eq!(policy.check("example.com", 443, &private), Err(Refusal::LOOKUP), "with --allow-private, the lookup error");
}

#[test]
fn dns_gives_one_answer_for_a_missing_and_a_private_name() {
    use esp_emu_relay::dns::{resolve, RCODE_SERVFAIL, TYPE_A};
    let open = Policy::default();
    let a = dns_query("intranet.example", TYPE_A);
    let private = Resolver { lookup: |_, port| Ok(vec![SocketAddr::from(([10, 0, 0, 1], port))]), ..Resolver::default() };
    let failing = Resolver { lookup: |_, _| Err(std::io::ErrorKind::NotFound.into()), ..Resolver::default() };
    let hidden = dns_reply(&resolve(&a, &open, &private).unwrap(), "intranet.example");
    assert_eq!(hidden, (0, vec![]));
    assert_eq!(dns_reply(&resolve(&a, &open, &failing).unwrap(), "intranet.example"), hidden);
    let allow_private = Resolver { address_ok: any_address, ..failing };
    assert_eq!(dns_reply(&resolve(&a, &open, &allow_private).unwrap(), "intranet.example").0, RCODE_SERVFAIL);
}

#[test]
fn request_head_and_query() {
    let raw = b"GET /tcp?host=a%2Eexample.com&port=443 HTTP/1.1\r\nOrigin: https://x\r\nUpgrade: websocket\r\n\r\nextra";
    let (req, rest) = read_request(&mut &raw[..], Duration::from_secs(1)).unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("GET", "/tcp"));
    assert_eq!(req.param("host"), Some("a.example.com"));
    assert_eq!(req.param("port"), Some("443"));
    assert_eq!(req.header("origin"), Some("https://x"));
    assert_eq!(rest, b"extra");
    assert_eq!(percent_decode("a+b%2"), "a b%2");
}

fn masked(opcode: u8, payload: &[u8]) -> Vec<u8> {
    masked_frame(0x80 | opcode, payload)
}

// `b0` carries the FIN bit and the opcode
fn masked_frame(b0: u8, payload: &[u8]) -> Vec<u8> {
    let mask = [0x11, 0x22, 0x33, 0x44];
    let mut out = vec![b0];
    if payload.len() < 126 {
        out.push(0x80 | payload.len() as u8);
    } else {
        out.push(0x80 | 126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
    out
}

#[test]
fn websocket_frames() {
    assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    let mut reader = FrameReader::default();
    let big = vec![7u8; 300];
    let mut bytes = masked(2, b"hello");
    bytes.extend(masked(2, &big));
    bytes.extend(masked(9, b"p"));
    bytes.extend(masked(8, &1001u16.to_be_bytes()));
    let (first, second) = bytes.split_at(9);
    reader.push(first);
    assert_eq!(reader.next(), Ok(None), "a partial frame waits for more bytes");
    reader.push(second);
    assert_eq!(reader.next(), Ok(Some(Frame::Data(b"hello".to_vec()))));
    assert_eq!(reader.next(), Ok(Some(Frame::Data(big))));
    assert_eq!(reader.next(), Ok(Some(Frame::Ping(b"p".to_vec()))));
    assert_eq!(reader.next(), Ok(Some(Frame::Close(1001))));
    assert_eq!(reader.next(), Ok(None));

    let mut text = FrameReader::default();
    text.push(&masked(1, b"65536"));
    assert_eq!(text.next(), Ok(Some(Frame::Text(b"65536".to_vec()))));
    let mut long = FrameReader::default();
    long.push(&masked(1, &[b'1'; 33]));
    assert_eq!(long.next(), Err(CLOSE_UNSUPPORTED), "a credit is a short text message");
    let mut split = FrameReader::default();
    split.push(&masked_frame(0x01, b"1"));
    assert_eq!(split.next(), Err(CLOSE_UNSUPPORTED), "a credit comes in one frame");
    let mut unmasked = FrameReader::default();
    unmasked.push(&[0x82, 0x01, 0x00]);
    assert_eq!(unmasked.next(), Err(CLOSE_PROTOCOL));
}

#[test]
fn fragmented_message_is_one_data_frame() {
    let mut reader = FrameReader::default();
    let mut bytes = masked_frame(0x02, b"one ");
    bytes.extend(masked(9, b"p"));
    bytes.extend(masked_frame(0x00, b"two "));
    bytes.extend(masked_frame(0x80, b"three"));
    reader.push(&bytes);
    assert_eq!(reader.next(), Ok(Some(Frame::Ping(b"p".to_vec()))), "a control frame can come between fragments");
    assert_eq!(reader.next(), Ok(Some(Frame::Data(b"one two three".to_vec()))));
    assert_eq!(reader.next(), Ok(None));

    let mut stray = FrameReader::default();
    stray.push(&masked_frame(0x80, b"x"));
    assert_eq!(stray.next(), Err(CLOSE_PROTOCOL), "a continuation needs a first fragment");
    let mut interleaved = FrameReader::default();
    interleaved.push(&masked_frame(0x02, b"a"));
    interleaved.push(&masked(2, b"b"));
    assert_eq!(interleaved.next(), Err(CLOSE_PROTOCOL), "a new message cannot start inside another");
}

#[test]
fn forward_parses_hport_fport() {
    assert_eq!("8080:80".parse(), Ok(Forward { host_port: 8080, guest_port: 80 }));
    for bad in ["80", "0:80", "8080:0", "a:80", "8080:80:1", "70000:80"] {
        assert!(bad.parse::<Forward>().is_err(), "{bad} parsed");
    }
}

fn start_relay(config: Config) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || serve(listener, config));
    port
}

/// A host that sends `greeting`, echoes until EOF, then closes.
fn start_echo(greeting: &'static [u8]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                stream.write_all(greeting).unwrap();
                let mut buf = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 || stream.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

type Client = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

fn connect(relay: u16, host: &str, port: u16, origin: &str) -> Result<Client, Error> {
    ws_connect(relay, &format!("/tcp?host={host}&port={port}"), origin)
}

fn ws_connect(relay: u16, path: &str, origin: &str) -> Result<Client, Error> {
    let mut req = format!("ws://127.0.0.1:{relay}{path}").into_client_request().unwrap();
    req.headers_mut().insert("Origin", origin.parse().unwrap());
    tungstenite::connect(req).map(|(ws, _)| ws)
}

fn refused_status(result: Result<Client, Error>) -> u16 {
    match result {
        Err(Error::Http(response)) => response.status().as_u16(),
        Err(e) => panic!("expected an HTTP refusal, got {e}"),
        Ok(_) => panic!("expected an HTTP refusal, got a WebSocket"),
    }
}

fn read_binary(ws: &mut Client) -> Vec<u8> {
    let mut got = Vec::new();
    while let Message::Binary(data) = ws.read().unwrap() {
        got.extend_from_slice(&data);
        if !got.is_empty() {
            return got;
        }
    }
    panic!("expected binary data")
}

#[test]
fn relays_bytes_both_ways_and_closes_on_page_close() {
    let echo = start_echo(b"hi");
    let relay = start_relay(Config { resolver: loopback_ok(), ..Config::default() });
    let mut ws = connect(relay, "127.0.0.1", echo, "https://any.example").unwrap();
    assert_eq!(read_binary(&mut ws), b"hi");
    ws.send(Message::Binary(b"ping-pong".to_vec().into())).unwrap();
    assert_eq!(read_binary(&mut ws), b"ping-pong");
    ws.close(None).unwrap();
    loop {
        match ws.read() {
            Ok(Message::Close(_)) | Err(Error::ConnectionClosed) => break,
            Ok(_) => {}
            Err(e) => panic!("unexpected error after close: {e}"),
        }
    }
}

fn expect_fin(ws: &mut Client) {
    match ws.read().unwrap() {
        Message::Binary(data) => assert!(data.is_empty(), "expected the host's FIN, got {data:?}"),
        other => panic!("expected an empty binary message, got {other:?}"),
    }
}

fn expect_normal_close(ws: &mut Client) {
    match ws.read().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Normal),
        other => panic!("expected a close frame, got {other:?}"),
    }
}

fn send_fin(ws: &mut Client) {
    ws.send(Message::Binary(Vec::new().into())).unwrap();
}

#[test]
fn host_fin_is_an_empty_message_and_both_fins_close_normally() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.write_all(b"bye").unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut after = Vec::new();
        stream.read_to_end(&mut after).unwrap();
        tx.send(after).unwrap();
    });
    let relay = start_relay(Config { resolver: loopback_ok(), ..Config::default() });
    let mut ws = connect(relay, "127.0.0.1", host, "https://any.example").unwrap();
    assert_eq!(read_binary(&mut ws), b"bye");
    expect_fin(&mut ws);
    ws.send(Message::Binary(b"after host fin".to_vec().into())).unwrap();
    send_fin(&mut ws);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), b"after host fin", "the page can send after the host's FIN");
    expect_normal_close(&mut ws);
}

#[test]
fn host_answers_after_the_page_fin() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        stream.read_to_end(&mut request).unwrap();
        stream.write_all(&[b"re: ", &request[..]].concat()).unwrap();
    });
    let relay = start_relay(Config { resolver: loopback_ok(), ..Config::default() });
    let mut ws = connect(relay, "127.0.0.1", host, "https://any.example").unwrap();
    ws.send(Message::Binary(b"req".to_vec().into())).unwrap();
    send_fin(&mut ws);
    assert_eq!(read_binary(&mut ws), b"re: req");
    expect_fin(&mut ws);
    expect_normal_close(&mut ws);
}

#[test]
fn default_relay_refuses_loopback_targets() {
    let echo = start_echo(b"");
    let relay = start_relay(Config::default());
    assert_eq!(refused_status(connect(relay, "127.0.0.1", echo, "https://any.example")), 403);
}

#[test]
fn origin_allowlist_and_flow_cap() {
    let echo = start_echo(b"x");
    let mut config = Config { resolver: loopback_ok(), max_flows_per_ip: 1, ..Config::default() };
    config.policy.origins = vec!["https://ok.example".into()];
    let relay = start_relay(config);
    assert_eq!(refused_status(connect(relay, "127.0.0.1", echo, "https://bad.example")), 403);
    let mut first = connect(relay, "127.0.0.1", echo, "https://ok.example").unwrap();
    assert_eq!(read_binary(&mut first), b"x");
    assert_eq!(refused_status(connect(relay, "127.0.0.1", echo, "https://ok.example")), 429);
    drop(first);
    // The slot frees once the relay sees the page's socket close
    for _ in 0..50 {
        if connect(relay, "127.0.0.1", echo, "https://ok.example").is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("the flow slot was not released");
}

/// A host that sends `size` bytes, then closes.
fn start_source(size: usize) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let _ = stream.write_all(&vec![0x5a; size]);
            });
        }
    });
    port
}

// Host bytes that arrive before `quiet` passes with none
fn read_until_quiet(ws: &mut Client, quiet: Duration) -> usize {
    let tungstenite::stream::MaybeTlsStream::Plain(sock) = ws.get_ref() else { panic!("plain socket") };
    sock.set_read_timeout(Some(quiet)).unwrap();
    let mut got = 0;
    loop {
        match ws.read() {
            Ok(Message::Binary(data)) => got += data.len(),
            Ok(_) => {}
            Err(Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return got,
            // A signal can cut the blocking read short; it is not the end of the data.
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => panic!("{e}"),
        }
    }
}

#[test]
fn credit_holds_the_host_to_the_window() {
    let source = start_source(4 * WINDOW as usize);
    let relay = start_relay(Config { resolver: loopback_ok(), ..Config::default() });
    let mut ws = ws_connect(relay, &format!("/tcp?host=127.0.0.1&port={source}&credit=1"), "https://any.example").unwrap();
    let first = read_until_quiet(&mut ws, Duration::from_millis(500));
    assert!(first >= WINDOW as usize && first < WINDOW as usize + 16 * 1024, "the relay stops at the window: {first} B");
    ws.send(Message::Text(first.to_string().into())).unwrap();
    let second = read_until_quiet(&mut ws, Duration::from_millis(500));
    assert!(second >= WINDOW as usize && second < WINDOW as usize + 16 * 1024, "a credit opens the window again: {second} B");
}

#[test]
fn text_without_credit_closes_the_flow() {
    let echo = start_echo(b"hi");
    let relay = start_relay(Config { resolver: loopback_ok(), ..Config::default() });
    let mut ws = connect(relay, "127.0.0.1", echo, "https://any.example").unwrap();
    assert_eq!(read_binary(&mut ws), b"hi");
    ws.send(Message::Text("100".into())).unwrap();
    loop {
        match ws.read() {
            Ok(Message::Close(Some(frame))) => return assert_eq!(u16::from(frame.code), CLOSE_UNSUPPORTED),
            Ok(_) => {}
            Err(e) => panic!("expected a close frame, got {e}"),
        }
    }
}

fn verdict(relay: u16, query: &str, origin: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    write!(stream, "GET /tcp?{query} HTTP/1.1\r\nHost: x\r\nOrigin: {origin}\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

#[test]
fn verdict_reports_why_a_flow_fails() {
    let mut config = Config::default();
    config.policy.origins = vec!["https://ok.example".into()];
    let relay = start_relay(config);
    let reply = verdict(relay, "host=127.0.0.1&port=80", "https://ok.example");
    assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    assert!(reply.contains("Access-Control-Allow-Origin: https://ok.example"), "{reply}");
    assert!(reply.ends_with("no public address"), "{reply}");
    let reply = verdict(relay, "host=example.com&port=443", "https://bad.example");
    assert!(reply.ends_with("origin not allowed"), "{reply}");
}

#[test]
fn verdict_reports_a_full_flow_cap() {
    let echo = start_echo(b"x");
    let relay = start_relay(Config { resolver: loopback_ok(), max_flows_per_ip: 1, ..Config::default() });
    let mut first = connect(relay, "127.0.0.1", echo, "https://ok.example").unwrap();
    assert_eq!(read_binary(&mut first), b"x");
    let reply = verdict(relay, &format!("host=127.0.0.1&port={echo}"), "https://ok.example");
    assert!(reply.starts_with("HTTP/1.1 429") && reply.ends_with("too many flows"), "{reply}");
}

fn dns_query(name: &str, qtype: u16) -> Vec<u8> {
    let mut q = vec![0xab, 0xcd, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&qtype.to_be_bytes());
    q.extend_from_slice(&[0, 1]);
    q
}

/// The rcode and the A record addresses of `reply` to a query for `name`.
fn dns_reply(reply: &[u8], name: &str) -> (u8, Vec<[u8; 4]>) {
    assert_eq!(&reply[..2], &[0xab, 0xcd], "the ID is echoed");
    assert_eq!(reply[2] & 0x81, 0x81, "QR and RD set");
    let count = u16::from_be_bytes([reply[6], reply[7]]) as usize;
    let mut at = 12 + name.len() + 2 + 4;
    let mut addrs = Vec::new();
    for _ in 0..count {
        assert_eq!(&reply[at..at + 12], &[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        addrs.push(reply[at + 12..at + 16].try_into().unwrap());
        at += 16;
    }
    assert_eq!(at, reply.len());
    (reply[3] & 0x0f, addrs)
}

#[test]
fn dns_answers_a_with_public_addresses_only() {
    use esp_emu_relay::dns::{resolve, RCODE_NOTIMP, RCODE_REFUSED, TYPE_A, TYPE_AAAA};
    let resolver = Resolver { lookup: fixed_lookup, ..Resolver::default() };
    let open = Policy::default();
    let a = dns_query("mqtt.example.com", TYPE_A);
    assert_eq!(dns_reply(&resolve(&a, &open, &resolver).unwrap(), "mqtt.example.com"), (0, vec![[93, 184, 215, 14]]));
    let aaaa = dns_query("mqtt.example.com", TYPE_AAAA);
    assert_eq!(dns_reply(&resolve(&aaaa, &open, &resolver).unwrap(), "mqtt.example.com"), (0, vec![]));
    let txt = dns_query("mqtt.example.com", 16);
    assert_eq!(dns_reply(&resolve(&txt, &open, &resolver).unwrap(), "mqtt.example.com").0, RCODE_NOTIMP);
    let limited = Policy { hosts: vec!["*.example.org".into()], ..Policy::default() };
    assert_eq!(dns_reply(&resolve(&a, &limited, &resolver).unwrap(), "mqtt.example.com").0, RCODE_REFUSED);
    assert!(resolve(&a[..20], &open, &resolver).is_none(), "a truncated query gets no answer");
}

#[test]
fn dns_endpoint_over_http() {
    let relay = start_relay(Config::default());
    let query = dns_query("localhost", esp_emu_relay::dns::TYPE_A);
    let b64: String = {
        const URL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let bits: Vec<bool> = query.iter().flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1)).collect();
        bits.chunks(6).map(|c| URL[c.iter().fold(0, |n, &b| n << 1 | b as usize) << (6 - c.len())] as char).collect()
    };
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    write!(stream, "GET /dns?dns={b64} HTTP/1.1\r\nHost: x\r\nOrigin: https://page.example\r\n\r\n").unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    let split = reply.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&reply[..split]);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(head.contains("Content-Type: application/dns-message"), "{head}");
    assert!(head.contains("Access-Control-Allow-Origin: https://page.example"), "{head}");
    assert_eq!(dns_reply(&reply[split + 4..], "localhost"), (0, vec![]), "loopback answers are left out");
}

#[test]
fn version_endpoint_for_any_origin() {
    let relay = start_relay(Config::default());
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    write!(stream, "GET /version HTTP/1.1\r\nHost: x\r\nOrigin: https://page.example\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(head.contains("Access-Control-Allow-Origin: *"), "{head}");
    assert_eq!(body, format!("{{\"name\":\"esp-emu-relay\",\"version\":\"{}\",\"token\":true}}", esp_emu_relay::VERSION));
    let core = esp_emu_relay::VERSION.split('-').next().unwrap();
    assert!(core.split('.').count() == 3 && core.split('.').all(|n| n.parse::<u32>().is_ok()), "MAJOR.MINOR.PATCH[-pre]: {}", esp_emu_relay::VERSION);
}

fn version_status(relay: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    write!(stream, "GET /version HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    reply.lines().next().unwrap_or("").to_string()
}

// The relay closes a connection above its cap at once, and takes one again after the idle ones close
fn assert_connection_cap(config: Config, cap: usize) {
    let relay = start_relay(config);
    let idle: Vec<TcpStream> = (0..cap).map(|_| TcpStream::connect(("127.0.0.1", relay)).unwrap()).collect();
    thread::sleep(Duration::from_millis(200));
    let mut extra = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    extra.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let read = extra.read(&mut [0u8; 1]);
    let closed = matches!(read, Ok(0)) || read.as_ref().is_err_and(|e| e.kind() == ErrorKind::ConnectionReset);
    assert!(closed, "a connection above the cap stays open: {read:?}");
    drop(idle);
    thread::sleep(Duration::from_millis(300));
    assert!(version_status(relay).starts_with("HTTP/1.1 200"), "no slot after the idle connections closed");
}

#[test]
fn connection_cap_closes_extra_connections_until_one_ends() {
    assert_connection_cap(Config { max_connections: 2, ..Config::default() }, 2);
}

#[test]
fn per_client_connection_cap_closes_extra_connections() {
    assert_connection_cap(Config { max_connections_per_ip: 3, ..Config::default() }, 3);
}

#[test]
fn client_key_groups_ipv6_by_its_56_prefix() {
    let key = |ip: &str| client_key(ip.parse().unwrap());
    assert_eq!(key("203.0.113.7"), key("203.0.113.7"));
    assert_ne!(key("203.0.113.7"), key("203.0.113.8"));
    assert_eq!(key("2001:db8:1:2:aaaa::1"), key("2001:db8:1:2:bbbb::2"));
    assert_eq!(key("2001:db8:1:2:aaaa::1"), "2001:db8:1::".parse::<IpAddr>().unwrap());
    // The 256 /64s of one /56, such as a home delegation, are one client
    assert_eq!(key("2001:db8:1:2::1"), key("2001:db8:1:ff::1"));
    assert_ne!(key("2001:db8:1:ff::1"), key("2001:db8:1:100::1"));
    assert_eq!(key("::ffff:203.0.113.7"), key("203.0.113.7"));
}

#[test]
fn cidr_parses_and_matches() {
    let cidr = |s: &str| s.parse::<Cidr>().unwrap();
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    assert!(cidr("130.176.0.0/16").contains(ip("130.176.200.1")));
    assert!(!cidr("130.176.0.0/16").contains(ip("130.177.0.1")));
    assert!(cidr("130.176.0.0/16").contains(ip("::ffff:130.176.0.1")));
    assert!(cidr("2600:9000::/28").contains(ip("2600:900f::1")));
    assert!(!cidr("2600:9000::/28").contains(ip("130.176.0.1")));
    assert!(cidr("192.0.2.1").contains(ip("192.0.2.1")) && !cidr("192.0.2.1").contains(ip("192.0.2.2")));
    assert!(cidr("0.0.0.0/0").contains(ip("203.0.113.9")));
    assert!("10.0.0.0/33".parse::<Cidr>().is_err() && "example.com/8".parse::<Cidr>().is_err());
}

#[test]
fn client_of_takes_the_last_forwarded_entry_from_a_trusted_proxy() {
    let req = |xff: &str| read_request(&mut format!("GET / HTTP/1.1\r\n{xff}\r\n").as_bytes(), Duration::from_secs(1)).unwrap().0;
    let trusted = ["127.0.0.0/8".parse().unwrap()];
    let (proxy, other) = ("127.0.0.1".parse().unwrap(), "192.0.2.1".parse().unwrap());
    let fake_then_real = req("X-Forwarded-For: 1.2.3.4, 198.51.100.7\r\n");
    assert_eq!(client_of(proxy, &fake_then_real, &trusted), "198.51.100.7".parse::<IpAddr>().unwrap());
    assert_eq!(client_of(other, &fake_then_real, &trusted), other);
    assert_eq!(client_of(proxy, &req(""), &trusted), proxy);
    assert_eq!(client_of(proxy, &req("X-Forwarded-For: unknown\r\n"), &trusted), proxy);
}

fn ws_connect_as(relay: u16, path: &str, client: &str) -> Client {
    let mut req = format!("ws://127.0.0.1:{relay}{path}").into_client_request().unwrap();
    req.headers_mut().insert("Origin", "https://ok.example".parse().unwrap());
    req.headers_mut().insert("X-Forwarded-For", client.parse().unwrap());
    tungstenite::connect(req).unwrap().0
}

fn version_status_as(relay: u16, client: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    write!(stream, "GET /version HTTP/1.1\r\nHost: x\r\nX-Forwarded-For: {client}\r\n\r\n").unwrap();
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    reply.lines().next().unwrap_or("").to_string()
}

#[test]
fn trusted_proxy_limits_each_forwarded_client() {
    let echo = start_echo(b"x");
    let relay = start_relay(Config {
        resolver: loopback_ok(),
        max_flows_per_ip: 1,
        max_connections_per_ip: 1,
        trusted_proxies: vec!["127.0.0.0/8".parse().unwrap()],
        ..Config::default()
    });
    let path = format!("/tcp?host=127.0.0.1&port={echo}");
    let mut a = ws_connect_as(relay, &path, "198.51.100.1");
    assert_eq!(read_binary(&mut a), b"x");
    let mut b = ws_connect_as(relay, &path, "198.51.100.2");
    assert_eq!(read_binary(&mut b), b"x");
    assert_eq!(version_status_as(relay, "198.51.100.1"), "", "a second connection of a client above its cap");
    assert!(version_status_as(relay, "198.51.100.3").starts_with("HTTP/1.1 200"));
}

#[test]
fn log_time_is_utc() {
    assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(format_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(format_utc(4_102_444_799), "2099-12-31T23:59:59Z");
}

// The close code of the flow, read within `limit`
fn close_code(ws: &mut Client, limit: Duration) -> u16 {
    let tungstenite::stream::MaybeTlsStream::Plain(sock) = ws.get_ref() else { panic!("plain socket") };
    sock.set_read_timeout(Some(limit)).unwrap();
    loop {
        match ws.read() {
            Ok(Message::Close(Some(frame))) => return u16::from(frame.code),
            Ok(_) => {}
            Err(e) => panic!("expected a close frame, got {e}"),
        }
    }
}

#[test]
fn max_flow_time_closes_a_busy_flow() {
    let echo = start_echo(b"hi");
    let max = Duration::from_millis(600);
    let relay = start_relay(Config { resolver: loopback_ok(), max_flow_time: Some(max), ..Config::default() });
    let start = Instant::now();
    let mut ws = connect(relay, "127.0.0.1", echo, "https://any.example").unwrap();
    assert_eq!(read_binary(&mut ws), b"hi");
    ws.send(Message::Binary(b"busy".to_vec().into())).unwrap();
    assert_eq!(close_code(&mut ws, Duration::from_secs(3)), CLOSE_POLICY);
    assert!(start.elapsed() >= max, "closed before the time limit: {:?}", start.elapsed());
}

#[test]
fn byte_budget_closes_the_flow_and_refuses_new_ones() {
    let source = start_source(64 * 1024);
    let relay = start_relay(Config { resolver: loopback_ok(), max_bytes_per_ip: Some(10_000), ..Config::default() });
    let mut ws = connect(relay, "127.0.0.1", source, "https://any.example").unwrap();
    assert_eq!(close_code(&mut ws, Duration::from_secs(3)), CLOSE_POLICY);
    drop(ws);
    let reply = verdict(relay, &format!("host=127.0.0.1&port={source}"), "https://any.example");
    assert!(reply.starts_with("HTTP/1.1 429") && reply.ends_with("byte budget used"), "{reply}");
    assert_eq!(refused_status(connect(relay, "127.0.0.1", source, "https://any.example")), 429);
}

#[test]
fn slow_request_head_closes_at_the_head_timeout() {
    let relay = start_relay(Config { head_timeout: Duration::from_millis(600), ..Config::default() });
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    stream.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let start = Instant::now();
    // One byte at a time, never the end of the head
    loop {
        if stream.write_all(b"G").is_err() {
            break;
        }
        match stream.read(&mut [0u8; 1]) {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            _ => break,
        }
        assert!(start.elapsed() < Duration::from_secs(3), "a slow head keeps the connection open");
        thread::sleep(Duration::from_millis(100));
    }
    assert!(start.elapsed() >= Duration::from_millis(500), "closed early: {:?}", start.elapsed());
}

struct TestTls {
    server: std::sync::Arc<rustls::ServerConfig>,
    client: std::sync::Arc<rustls::ClientConfig>,
    roots: rustls::RootCertStore,
}

type ClientId = (rustls::pki_types::CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>);

impl TestTls {
    /// A client that trusts the relay and shows `id` as its client certificate.
    fn client_with(&self, id: ClientId) -> std::sync::Arc<rustls::ClientConfig> {
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(self.roots.clone())
            .with_client_auth_cert(vec![id.0], id.1)
            .unwrap();
        std::sync::Arc::new(client)
    }
}

/// A CA for client certificates, such as the one whose certificate a CDN shows the relay.
struct TestCa(rcgen::CertifiedIssuer<'static, rcgen::KeyPair>);

impl TestCa {
    fn new() -> Self {
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::DigitalSignature];
        TestCa(rcgen::CertifiedIssuer::self_signed(params, rcgen::KeyPair::generate().unwrap()).unwrap())
    }

    fn client_cert(&self) -> ClientId {
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, &self.0).unwrap();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der());
        (cert.der().clone(), key.into())
    }
}

fn test_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("esp-emu-relay-{name}-{}-{:?}", std::process::id(), thread::current().id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A self-signed certificate for `localhost`, written to PEM files and loaded as the relay does.
fn test_tls() -> TestTls {
    test_tls_with(None)
}

/// As `test_tls`; with `client_ca`, the relay verifies client certificates against that CA.
fn test_tls_with(client_ca: Option<&TestCa>) -> TestTls {
    let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let dir = test_dir("tls");
    let (cert_path, key_path, ca_path) = (dir.join("cert.pem"), dir.join("key.pem"), dir.join("ca.pem"));
    std::fs::write(&cert_path, cert.pem()).unwrap();
    std::fs::write(&key_path, signing_key.serialize_pem()).unwrap();
    if let Some(ca) = client_ca {
        std::fs::write(&ca_path, ca.0.pem()).unwrap();
    }
    let server = esp_emu_relay::conn::tls_config(&cert_path, &key_path, client_ca.map(|_| ca_path.as_path())).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.der().clone()).unwrap();
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots.clone())
        .with_no_client_auth();
    TestTls { server, client: std::sync::Arc::new(client), roots }
}

type TlsStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

fn tls_stream(relay: u16, client: &std::sync::Arc<rustls::ClientConfig>) -> TlsStream {
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let conn = rustls::ClientConnection::new(client.clone(), name).unwrap();
    rustls::StreamOwned::new(conn, TcpStream::connect(("127.0.0.1", relay)).unwrap())
}

#[test]
fn tls_relays_bytes_both_ways() {
    let tls = test_tls();
    let echo = start_echo(b"hi");
    let relay = start_relay(Config { resolver: loopback_ok(), tls: Some(Tls::new(tls.server.clone())), ..Config::default() });
    let mut req = format!("wss://localhost:{relay}/tcp?host=127.0.0.1&port={echo}").into_client_request().unwrap();
    req.headers_mut().insert("Origin", "https://page.example".parse().unwrap());
    let (mut ws, _) = tungstenite::client(req, tls_stream(relay, &tls.client)).unwrap();
    let mut read = || match ws.read().unwrap() {
        Message::Binary(data) => data.to_vec(),
        other => panic!("expected binary data, got {other:?}"),
    };
    assert_eq!(read(), b"hi");
    let big: Vec<u8> = (0..40_000u32).map(|i| i as u8).collect();
    ws.send(Message::Binary(big.clone().into())).unwrap();
    let mut got = Vec::new();
    while got.len() < big.len() {
        match ws.read().unwrap() {
            Message::Binary(data) => got.extend_from_slice(&data),
            other => panic!("expected binary data, got {other:?}"),
        }
    }
    assert_eq!(got, big, "40 kB crosses several TLS records each way");
}

#[test]
fn tls_verdict_over_https() {
    let tls = test_tls();
    let relay = start_relay(Config { tls: Some(Tls::new(tls.server.clone())), ..Config::default() });
    let mut stream = tls_stream(relay, &tls.client);
    write!(stream, "GET /tcp?host=127.0.0.1&port=80 HTTP/1.1\r\nHost: localhost\r\nOrigin: https://page.example\r\n\r\n").unwrap();
    let mut reply = Vec::new();
    let _ = stream.read_to_end(&mut reply);
    let reply = String::from_utf8_lossy(&reply);
    assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    assert!(reply.ends_with("no public address"), "{reply}");
}

#[test]
fn plain_client_on_a_tls_relay_gets_no_reply() {
    let tls = test_tls();
    let relay = start_relay(Config { tls: Some(Tls::new(tls.server.clone())), ..Config::default() });
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    write!(stream, "GET /tcp?host=example.com&port=443 HTTP/1.1\r\nHost: x\r\nOrigin: https://page.example\r\n\r\n").unwrap();
    let mut reply = Vec::new();
    // The relay closes with our bytes unread, so the close can come as a reset
    let _ = stream.read_to_end(&mut reply);
    assert!(!reply.starts_with(b"HTTP/1.1"), "{}", String::from_utf8_lossy(&reply));
}

#[test]
fn tls_bytes_after_close_notify_end_the_connection() {
    let tls = test_tls();
    let relay = start_relay(Config { tls: Some(Tls::new(tls.server.clone())), ..Config::default() });
    let mut stream = tls_stream(relay, &tls.client);
    stream.conn.complete_io(&mut stream.sock).unwrap();
    stream.conn.send_close_notify();
    let mut bytes = Vec::new();
    while stream.conn.wants_write() {
        stream.conn.write_tls(&mut bytes).unwrap();
    }
    // More than one read_tls call takes, so the old loop came back to a read that takes nothing
    bytes.extend_from_slice(&[0x17; 10_000]);
    stream.sock.write_all(&bytes).unwrap();
    stream.sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut buf = [0u8; 1024];
    loop {
        match stream.sock.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                panic!("the relay still holds the connection")
            }
            Err(_) => break,
        }
    }
}

#[test]
fn tls_config_reports_bad_files() {
    let missing = std::path::Path::new("/nonexistent/cert.pem");
    let err = esp_emu_relay::conn::tls_config(missing, missing, None).unwrap_err();
    assert!(err.contains("/nonexistent/cert.pem"), "{err}");
}

#[test]
fn tls_config_reports_a_bad_client_ca() {
    let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let dir = test_dir("ca");
    let (cert_path, key_path, empty) = (dir.join("cert.pem"), dir.join("key.pem"), dir.join("empty.pem"));
    std::fs::write(&cert_path, cert.pem()).unwrap();
    std::fs::write(&key_path, signing_key.serialize_pem()).unwrap();
    std::fs::write(&empty, "").unwrap();
    let missing = std::path::Path::new("/nonexistent/ca.pem");
    let err = esp_emu_relay::conn::tls_config(&cert_path, &key_path, Some(missing)).unwrap_err();
    assert!(err.contains("/nonexistent/ca.pem"), "{err}");
    let err = esp_emu_relay::conn::tls_config(&cert_path, &key_path, Some(&empty)).unwrap_err();
    assert!(err.ends_with("no certificate"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

// The status line of `GET /version` from `client`, as a proxy that names client 198.51.100.9
fn tls_version_status(relay: u16, client: &std::sync::Arc<rustls::ClientConfig>) -> String {
    let mut stream = tls_stream(relay, client);
    let _ = write!(stream, "GET /version HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 198.51.100.9\r\n\r\n");
    let mut reply = Vec::new();
    let _ = stream.read_to_end(&mut reply);
    String::from_utf8_lossy(&reply).lines().next().unwrap_or("").to_string()
}

fn start_proxied_tls_relay(tls: &TestTls, trusted: &str) -> u16 {
    start_relay(Config {
        tls: Some(Tls::new(tls.server.clone())),
        trusted_proxies: vec![trusted.parse().unwrap()],
        proxy_client_cert: true,
        ..Config::default()
    })
}

#[test]
fn proxy_client_cert_takes_only_a_proxy_with_a_certificate_from_the_ca() {
    let (ca, other) = (TestCa::new(), TestCa::new());
    let tls = test_tls_with(Some(&ca));
    let relay = start_proxied_tls_relay(&tls, "127.0.0.0/8");
    assert!(tls_version_status(relay, &tls.client_with(ca.client_cert())).starts_with("HTTP/1.1 200"));
    assert_eq!(tls_version_status(relay, &tls.client), "", "no client certificate");
    assert_eq!(tls_version_status(relay, &tls.client_with(other.client_cert())), "", "a certificate from another CA");
}

#[test]
fn proxy_client_cert_leaves_a_peer_outside_the_proxy_ranges_alone() {
    let ca = TestCa::new();
    let tls = test_tls_with(Some(&ca));
    let relay = start_proxied_tls_relay(&tls, "10.0.0.0/8");
    assert!(tls_version_status(relay, &tls.client).starts_with("HTTP/1.1 200"));
}

#[test]
fn proxy_client_cert_counts_the_forwarded_client() {
    let ca = TestCa::new();
    let tls = test_tls_with(Some(&ca));
    let echo = start_echo(b"x");
    let relay = start_relay(Config {
        resolver: loopback_ok(),
        tls: Some(Tls::new(tls.server.clone())),
        trusted_proxies: vec!["127.0.0.0/8".parse().unwrap()],
        proxy_client_cert: true,
        max_connections_per_ip: 1,
        ..Config::default()
    });
    let proxy = tls.client_with(ca.client_cert());
    let mut req = format!("wss://localhost:{relay}/tcp?host=127.0.0.1&port={echo}").into_client_request().unwrap();
    req.headers_mut().insert("Origin", "https://page.example".parse().unwrap());
    req.headers_mut().insert("X-Forwarded-For", "198.51.100.9".parse().unwrap());
    let (mut held, _) = tungstenite::client(req, tls_stream(relay, &proxy)).unwrap();
    assert!(matches!(held.read().unwrap(), Message::Binary(_)));
    assert_eq!(tls_version_status(relay, &proxy), "", "a second connection of client 198.51.100.9");
}

/// A UDP host that answers each datagram with `re: ` and the datagram.
fn start_udp_echo() -> u16 {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = sock.local_addr().unwrap().port();
    thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while let Ok((n, from)) = sock.recv_from(&mut buf) {
            let _ = sock.send_to(&[b"re: ", &buf[..n]].concat(), from);
        }
    });
    port
}

fn next_message(ws: &mut Client) -> Vec<u8> {
    loop {
        match ws.read().unwrap() {
            Message::Binary(data) => return data.to_vec(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("expected a binary message, got {other:?}"),
        }
    }
}

#[test]
fn udp_keeps_datagram_boundaries() {
    let echo = start_udp_echo();
    let relay = start_relay(Config { resolver: loopback_ok(), ..Config::default() });
    let mut ws = ws_connect(relay, &format!("/udp?host=127.0.0.1&port={echo}"), "https://any.example").unwrap();
    ws.send(Message::Binary(b"first".to_vec().into())).unwrap();
    ws.send(Message::Binary(b"second".to_vec().into())).unwrap();
    ws.send(Message::Binary(Vec::new().into())).unwrap();
    assert_eq!(next_message(&mut ws), b"re: first");
    assert_eq!(next_message(&mut ws), b"re: second");
    assert_eq!(next_message(&mut ws), b"re: ", "an empty message is an empty datagram, not a FIN");
    ws.close(None).unwrap();
}

#[test]
fn udp_flow_survives_a_closed_port_and_ends_when_idle() {
    let closed = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let relay = start_relay(Config { resolver: loopback_ok(), idle: Duration::from_secs(1), ..Config::default() });
    let mut ws = ws_connect(relay, &format!("/udp?host=127.0.0.1&port={port}"), "https://any.example").unwrap();
    ws.send(Message::Binary(b"nobody".to_vec().into())).unwrap();
    ws.send(Message::Binary(b"still nobody".to_vec().into())).unwrap();
    expect_normal_close(&mut ws);
}

#[test]
fn udp_obeys_the_address_policy_and_has_a_verdict() {
    let echo = start_udp_echo();
    let relay = start_relay(Config::default());
    let refused = ws_connect(relay, &format!("/udp?host=127.0.0.1&port={echo}"), "https://any.example");
    assert_eq!(refused_status(refused), 403);
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    write!(stream, "GET /udp?host=127.0.0.1&port={echo} HTTP/1.1\r\nHost: x\r\nOrigin: https://p.example\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 403") && reply.ends_with("no public address"), "{reply}");
}

fn forward_relay(origins: &[&str]) -> (u16, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = listener.local_addr().unwrap().port();
    let forward = TcpListener::bind("127.0.0.1:0").unwrap();
    let host_port = forward.local_addr().unwrap().port();
    let mut config = Config::default();
    config.policy.origins = origins.iter().map(|o| o.to_string()).collect();
    let forwards = vec![(forward, Forward { host_port, guest_port: 80 })];
    thread::spawn(move || serve_bound(listener, forwards, config));
    (relay, host_port)
}

/// The `/listen` WebSocket after its session and forward messages, and the session key in hex.
fn listen(relay: u16) -> (Client, String) {
    let mut control = ws_connect(relay, "/listen", "https://ok.example").unwrap();
    let session = next_message(&mut control);
    assert_eq!((session[0], session.len()), (MSG_SESSION, 17));
    let key = session[1..].iter().map(|b| format!("{b:02x}")).collect();
    let forward = next_message(&mut control);
    assert_eq!(forward[0], MSG_FORWARD);
    assert_eq!(u16::from_be_bytes([forward[3], forward[4]]), 80);
    (control, key)
}

/// The connection ID of the next `MSG_CONNECTION`, which must name firmware port 80.
fn next_connection(control: &mut Client) -> u32 {
    let msg = next_message(control);
    assert_eq!((msg[0], msg.len()), (MSG_CONNECTION, 7));
    assert_eq!(u16::from_be_bytes([msg[5], msg[6]]), 80);
    u32::from_be_bytes(msg[1..5].try_into().unwrap())
}

#[test]
fn forward_gives_a_connection_to_the_listening_page() {
    let (relay, host_port) = forward_relay(&["https://ok.example"]);
    assert_eq!(refused_status(ws_connect(relay, "/listen", "https://bad.example")), 403);
    let (mut control, key) = listen(relay);
    let mut client = TcpStream::connect(("127.0.0.1", host_port)).unwrap();
    client.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
    let id = next_connection(&mut control);

    let accept = format!("/accept?id={id}&session={key}");
    assert_eq!(refused_status(ws_connect(relay, &accept, "https://bad.example")), 403);
    let mut flow = ws_connect(relay, &accept, "https://ok.example").unwrap();
    assert_eq!(read_binary(&mut flow), b"GET / HTTP/1.0\r\n\r\n");
    flow.send(Message::Binary(b"HTTP/1.0 200 OK\r\n\r\nhello".to_vec().into())).unwrap();
    send_fin(&mut flow);
    let mut answer = Vec::new();
    client.read_to_end(&mut answer).unwrap();
    assert_eq!(answer, b"HTTP/1.0 200 OK\r\n\r\nhello", "the page's FIN reaches the client");
    drop(client);
    expect_fin(&mut flow);
    expect_normal_close(&mut flow);
    assert_eq!(refused_status(ws_connect(relay, &accept, "https://ok.example")), 404, "a claimed connection is gone");
}

#[test]
fn only_the_listening_page_claims_a_connection() {
    let (relay, host_port) = forward_relay(&["https://ok.example"]);
    let (mut control, key) = listen(relay);
    let _client = TcpStream::connect(("127.0.0.1", host_port)).unwrap();
    let id = next_connection(&mut control);
    for bad in [format!("/accept?id={id}"), format!("/accept?id={id}&session={}", "0".repeat(32))] {
        assert_eq!(refused_status(ws_connect(relay, &bad, "https://ok.example")), 404, "{bad}");
    }
    let _flow = ws_connect(relay, &format!("/accept?id={id}&session={key}"), "https://ok.example").expect("a wrong key leaves the connection");

    let _second = TcpStream::connect(("127.0.0.1", host_port)).unwrap();
    let id = next_connection(&mut control);
    let (_new, new_key) = listen(relay);
    assert_ne!(new_key, key);
    for k in [&key, &new_key] {
        let refused = ws_connect(relay, &format!("/accept?id={id}&session={k}"), "https://ok.example");
        assert_eq!(refused_status(refused), 404, "a connection offered to a replaced page");
    }
}

#[test]
fn forward_without_a_page_closes_the_connection() {
    let (_, host_port) = forward_relay(&[]);
    let mut client = TcpStream::connect(("127.0.0.1", host_port)).unwrap();
    client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut buf = [0u8; 1];
    assert!(matches!(client.read(&mut buf), Ok(0) | Err(_)), "the client sees the connection end");
}

#[test]
fn newer_listen_replaces_the_older() {
    let (relay, host_port) = forward_relay(&["https://ok.example"]);
    let (mut old, _) = listen(relay);
    let (mut new, _) = listen(relay);
    match old.read().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), CLOSE_REPLACED),
        other => panic!("expected a close frame, got {other:?}"),
    }
    let _client = TcpStream::connect(("127.0.0.1", host_port)).unwrap();
    next_connection(&mut new);
}

#[test]
fn allow_private_needs_a_loopback_bind() {
    let relay = env!("CARGO_BIN_EXE_esp-emu-relay");
    let run = |args: &[&str]| std::process::Command::new(relay).args(args).output().unwrap();
    for args in [&["--allow-private", "--bind", "0.0.0.0"][..], &["--allow-private", "--allow-origin", "https://ok.example", "--bind", "0.0.0.0"]] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("needs a loopback --bind"));
    }
}

// The URL line that the relay binary prints when it starts with `args`
fn printed_url(args: &[&str]) -> String {
    use std::io::BufRead;
    let relay = env!("CARGO_BIN_EXE_esp-emu-relay");
    let mut child = std::process::Command::new(relay)
        .args(["--port", "0"])
        .args(args)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let line = lines.map_while(Result::ok).find(|l| l.starts_with("Paste this URL")).unwrap_or_default();
    let _ = child.kill();
    let _ = child.wait();
    line
}

#[test]
fn a_relay_with_no_token_and_no_origin_prints_a_random_token() {
    let line = printed_url(&[]);
    let token = line.rsplit_once("/?token=").map(|(_, t)| t).unwrap_or_default();
    assert!(token_valid(token), "{line}");
    assert_ne!(printed_url(&[]), line, "a new token for each start");
    assert!(printed_url(&["--token", TOKEN]).ends_with(&format!("/?token={TOKEN}")));
    assert!(!printed_url(&["--allow-origin", "https://ok.example"]).contains("token"));
}

#[test]
fn token_option_refuses_a_bad_token() {
    let relay = env!("CARGO_BIN_EXE_esp-emu-relay");
    let out = std::process::Command::new(relay).args(["--token", "short"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--token takes 16 to 128"));
}

// The first flight of a TLS client for `name`: one ClientHello record
fn client_hello(name: &str) -> Vec<u8> {
    let config = test_tls().client;
    let server = rustls::pki_types::ServerName::try_from(name.to_string()).unwrap();
    let mut conn = rustls::ClientConnection::new(config, server).unwrap();
    let mut out = Vec::new();
    conn.write_tls(&mut out).unwrap();
    out
}

#[test]
fn client_hello_sni_reads_the_server_name() {
    use esp_emu_relay::tls::{client_hello_sni, Sni};
    let hello = client_hello("mqtt.example.com");
    assert_eq!(client_hello_sni(&hello), Sni::Name("mqtt.example.com".into()));
    assert_eq!(client_hello_sni(&hello[..hello.len() - 1]), Sni::Incomplete);
    assert_eq!(client_hello_sni(&hello[..3]), Sni::Incomplete);
    assert_eq!(client_hello_sni(&client_hello("192.0.2.1")), Sni::NoName);
    assert_eq!(client_hello_sni(b"GET / HTTP/1.1\r\n"), Sni::NotTls);
    assert_eq!(client_hello_sni(b"G"), Sni::NotTls);
    // The same handshake message in two records
    let body = &hello[5..];
    let record = |part: &[u8]| [&[0x16, 3, 1][..], &(part.len() as u16).to_be_bytes(), part].concat();
    let split = [record(&body[..40]), record(&body[40..])].concat();
    assert_eq!(client_hello_sni(&split[..50]), Sni::Incomplete);
    assert_eq!(client_hello_sni(&split), Sni::Name("mqtt.example.com".into()));
}

fn loopback_lookup(_: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))])
}

/// A host that echoes until EOF and counts the connections it accepts.
fn start_counted_echo() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let counted = count.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 || stream.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    (port, count)
}

fn sni_relay(head_timeout: Duration) -> u16 {
    let mut config = Config {
        resolver: Resolver { lookup: loopback_lookup, address_ok: any_address },
        require_sni: true,
        head_timeout,
        ..Config::default()
    };
    config.policy.hosts = vec!["ok.example".into(), "other.example".into()];
    start_relay(config)
}

#[test]
fn require_sni_holds_the_flow_to_allowed_server_names() {
    let (echo, connections) = start_counted_echo();
    let relay = sni_relay(Duration::from_secs(10));
    let open = || connect(relay, "ok.example", echo, "https://any.example").unwrap();
    for first in [client_hello("evil.example"), client_hello("192.0.2.1"), b"GET / HTTP/1.1\r\n\r\n".to_vec()] {
        let mut ws = open();
        ws.send(Message::Binary(first.into())).unwrap();
        assert_eq!(close_code(&mut ws, Duration::from_secs(2)), CLOSE_POLICY);
    }
    assert_eq!(connections.load(Ordering::SeqCst), 0, "a refused flow connected to the host");
    // An allowed name passes, also from another allowed host on the same address and in two messages
    for name in ["ok.example", "other.example"] {
        let hello = client_hello(name);
        let mut ws = open();
        ws.send(Message::Binary(hello[..20].to_vec().into())).unwrap();
        ws.send(Message::Binary(hello[20..].to_vec().into())).unwrap();
        let mut echoed = Vec::new();
        while echoed.len() < hello.len() {
            echoed.extend(read_binary(&mut ws));
        }
        assert_eq!(echoed, hello);
    }
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    let udp = ws_connect(relay, &format!("/udp?host=ok.example&port={echo}"), "https://any.example");
    assert_eq!(refused_status(udp), 403);
}

#[test]
fn require_sni_closes_a_flow_with_no_client_hello_in_time() {
    let (echo, connections) = start_counted_echo();
    let timeout = Duration::from_millis(600);
    let relay = sni_relay(timeout);
    let start = Instant::now();
    let mut ws = ws_connect(relay, &format!("/tcp?host=ok.example&port={echo}&credit=1"), "https://any.example").unwrap();
    let hello = client_hello("ok.example");
    ws.send(Message::Binary(hello[..10].to_vec().into())).unwrap();
    let tungstenite::stream::MaybeTlsStream::Plain(sock) = ws.get_ref() else { panic!("plain socket") };
    sock.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    // Credit messages do not extend the time for the ClientHello
    let code = loop {
        assert!(start.elapsed() < Duration::from_secs(3), "the flow stays open without a ClientHello");
        match ws.read() {
            Ok(Message::Close(Some(frame))) => break u16::from(frame.code),
            Ok(_) => {}
            Err(Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                ws.send(Message::Text("0".into())).unwrap();
            }
            Err(e) => panic!("expected a close frame, got {e}"),
        }
    };
    assert_eq!(code, CLOSE_POLICY);
    assert!(start.elapsed() >= timeout, "closed before the timeout: {:?}", start.elapsed());
    assert_eq!(connections.load(Ordering::SeqCst), 0);
}

#[test]
fn require_sni_connect_failure_after_the_client_hello_closes_the_flow() {
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let relay = sni_relay(Duration::from_secs(10));
    let mut ws = connect(relay, "ok.example", closed, "https://any.example").unwrap();
    ws.send(Message::Binary(client_hello("ok.example").into())).unwrap();
    assert_eq!(close_code(&mut ws, Duration::from_secs(3)), CLOSE_ERROR);
}

const TOKEN: &str = "page-token_0123456789";

// The whole reply to `GET {path}` with an Origin
fn get(relay: u16, path: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: x\r\nOrigin: https://page.example\r\n\r\n").unwrap();
    let mut reply = Vec::new();
    let _ = stream.read_to_end(&mut reply);
    String::from_utf8_lossy(&reply).into_owned()
}

#[test]
fn token_is_needed_for_every_request_but_the_version() {
    let echo = start_echo(b"hi");
    let relay = start_relay(Config { resolver: loopback_ok(), token: Some(TOKEN.into()), ..Config::default() });
    let flow = format!("host=127.0.0.1&port={echo}");
    for path in [format!("/tcp?{flow}"), format!("/tcp?{flow}&token=wrong-token_0123456789"), "/dns?dns=AAAA".into()] {
        let reply = get(relay, &path);
        assert!(reply.starts_with("HTTP/1.1 401"), "{path}: {reply}");
        assert!(reply.contains("Access-Control-Allow-Origin: https://page.example"), "{reply}");
        assert!(reply.ends_with("token required"), "{reply}");
    }
    assert!(get(relay, &format!("/tcp?{flow}&token={TOKEN}")).starts_with("HTTP/1.1 204"));
    assert_eq!(refused_status(ws_connect(relay, &format!("/tcp?{flow}"), "https://page.example")), 401);
    assert_eq!(refused_status(ws_connect(relay, "/listen", "https://page.example")), 401);
    let mut ws = ws_connect(relay, &format!("/tcp?{flow}&token={TOKEN}"), "https://page.example").unwrap();
    assert_eq!(read_binary(&mut ws), b"hi");
}

#[test]
fn version_says_whether_the_token_is_right() {
    let relay = start_relay(Config { token: Some(TOKEN.into()), ..Config::default() });
    let reply = get(relay, "/version");
    assert!(reply.starts_with("HTTP/1.1 200") && reply.ends_with(",\"token\":false}"), "{reply}");
    assert!(get(relay, &format!("/version?token={TOKEN}")).ends_with(",\"token\":true}"));
    let open = start_relay(Config::default());
    assert!(get(open, "/version").ends_with(",\"token\":true}"), "a relay with no token");
}

#[test]
fn token_forms() {
    let a = random_token();
    assert!(a.len() == 32 && token_valid(&a), "{a}");
    assert_ne!(a, random_token());
    assert!(token_valid(TOKEN));
    for bad in ["short", "has space 0123456789", "has&amp_0123456789", &"x".repeat(129)] {
        assert!(!token_valid(bad), "{bad}");
    }
}

#[test]
fn networks_of_this_computer_are_not_public() {
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    let lan = local_net(ip("2a01:4f8:1:2::10"), 64);
    assert!(on_net(ip("2a01:4f8:1:2:abcd::1"), lan), "a device on the same LAN");
    assert!(!on_net(ip("2a01:4f8:1:3::1"), lan));
    assert!(!on_net(ip("203.0.113.1"), lan));
    let office = local_net(ip("198.51.100.7"), 24);
    assert!(on_net(ip("198.51.100.200"), office) && !on_net(ip("198.51.101.1"), office));
    assert_eq!(local_net(ip("2a01:4f8:1:2::10"), 0).1, 32, "a broken mask is narrowed");
    assert_eq!(local_net(ip("198.51.100.7"), 2).1, 8);
    for i in if_addrs::get_if_addrs().unwrap() {
        if is_public(i.ip()) {
            assert!(!is_public_here(i.ip()), "{} is this computer's", i.ip());
            assert_eq!(Policy::default().check(&i.ip().to_string(), 22, &Resolver::default()), Err(Refusal::NOT_PUBLIC));
        }
    }
    assert!(is_public_here(ip("93.184.215.14")));
}

#[test]
fn config_file_lines_are_the_options() {
    let text = "# public relay\npublic = true\nbind = 0.0.0.0\nallow-host = a.example.com, b.example.com  # MQTT\n\nallow-private = false\nport=8443\n";
    let args = file_args(text).unwrap();
    let expected = ["--public", "--bind", "0.0.0.0", "--allow-host", "a.example.com, b.example.com", "--port", "8443"];
    assert_eq!(args, expected);
}

#[test]
fn config_file_errors_name_the_line() {
    assert_eq!(file_args("\npublic = maybe\n").unwrap_err(), "line 2: public takes true or false, not 'maybe'");
    assert_eq!(file_args("allow-host =\n").unwrap_err(), "line 1: allow-host needs a value");
    assert_eq!(file_args("port\n").unwrap_err(), "line 1: port needs a value");
    assert_eq!(file_args("config = other.conf\n").unwrap_err(), "line 1: a configuration file cannot name another");
    assert!(file_args("--port = 1\n").unwrap_err().starts_with("line 1:"));
    assert!(file_args("allow host = x\n").unwrap_err().starts_with("line 1:"));
    assert_eq!(file_args("require-sni\n").unwrap_err(), "line 1: unknown option require-sni");
    assert_eq!(file_args("max-flows = 4\n").unwrap_err(), "line 1: unknown option max-flows");
}

fn public_config() -> Config {
    let mut config = Config {
        tls: Some(Tls::new(test_tls().server)),
        trusted_proxies: vec!["130.176.0.0/17".parse().unwrap()],
        proxy_client_cert: true,
        max_flow_time: Some(Duration::from_secs(3600)),
        max_bytes_per_ip: Some(50 << 20),
        ..Config::default()
    };
    config.policy.origins = vec!["https://evaluation.example.com".into()];
    config.policy.hosts = vec!["mqtt.example.com".into()];
    config.policy.ports = vec![8883];
    config
}

#[test]
fn public_relay_needs_its_settings() {
    assert!(public_problems(&public_config(), false).is_empty());
    let unset = public_problems(&Config::default(), false);
    for option in ["--allow-origin", "--allow-host", "--allow-port", "--tls-cert"] {
        assert!(unset.iter().any(|p| p.starts_with(option)), "{option} not reported in {unset:?}");
    }
}

#[test]
fn public_relay_refuses_unsafe_settings() {
    let reported = |config: &Config, allow_private: bool, option: &str| {
        public_problems(config, allow_private).iter().any(|p| p.contains(option))
    };
    let mut wildcard = public_config();
    wildcard.policy.hosts = vec!["*.iot.example.com".into()];
    assert!(reported(&wildcard, false, "exact names"));
    let no_cert = Config { proxy_client_cert: false, ..public_config() };
    assert!(reported(&no_cert, false, "--proxy-client-ca"));
    let forward = Config { forwards: vec!["8080:80".parse().unwrap()], ..public_config() };
    assert!(reported(&forward, false, "--forward"));
    assert!(reported(&public_config(), true, "--allow-private"));
}

fn version_reply(relay: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let _ = write!(stream, "GET /version HTTP/1.1\r\nHost: x\r\n\r\n");
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    reply
}

#[test]
fn proxy_only_serves_only_the_trusted_proxies() {
    let elsewhere = start_relay(Config { proxy_only: true, trusted_proxies: vec!["203.0.113.0/24".parse().unwrap()], ..Config::default() });
    assert_eq!(version_reply(elsewhere), "", "a peer outside the trusted ranges was served");
    let here = start_relay(Config { proxy_only: true, trusted_proxies: vec!["127.0.0.0/8".parse().unwrap()], ..Config::default() });
    assert!(version_reply(here).starts_with("HTTP/1.1 200"));
    let open = start_relay(Config { trusted_proxies: vec!["203.0.113.0/24".parse().unwrap()], ..Config::default() });
    assert!(version_reply(open).starts_with("HTTP/1.1 200"), "without proxy_only, other peers are still served");
}

#[test]
fn only_a_loopback_range_is_loopback() {
    let range = |c: &str| c.parse::<Cidr>().unwrap();
    assert!(range("127.0.0.0/8").is_loopback());
    assert!(range("127.0.0.1/32").is_loopback());
    assert!(range("::1/128").is_loopback());
    assert!(!range("0.0.0.0/0").is_loopback());
    assert!(!range("127.0.0.0/7").is_loopback());
    assert!(!range("130.176.0.0/17").is_loopback());
}

#[test]
fn a_public_relay_behind_a_firewall_needs_no_tls_or_client_ca() {
    let no_cert = Config { tls: None, proxy_client_cert: false, ..public_config() };
    assert_eq!(public_problems(&Config { proxy_by_network: true, ..no_cert.clone() }, false), Vec::<&str>::new());
    let problems = public_problems(&no_cert, false);
    assert!(problems.iter().any(|p| p.starts_with("--tls-cert")), "{problems:?}");
    assert!(problems.iter().any(|p| p.starts_with("--proxy-client-ca")), "{problems:?}");
}

#[test]
fn proxy_client_ca_none_trusts_the_proxy_without_a_certificate() {
    let relay = env!("CARGO_BIN_EXE_esp-emu-relay");
    let check = |args: &[&str]| std::process::Command::new(relay).args(args).arg("--check-config").output().unwrap();
    let stderr = |out: &std::process::Output| String::from_utf8_lossy(&out.stderr).into_owned();
    let out = check(&["--trusted-proxy", "130.176.0.0/17", "--proxy-client-ca", "none"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("without a certificate (a firewall restricts them)"));
    let out = check(&["--trusted-proxy", "130.176.0.0/17"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("--trusted-proxy needs --proxy-client-ca"), "{}", stderr(&out));
    let out = check(&["--proxy-client-ca", "none"]);
    assert!(out.status.code() == Some(2) && stderr(&out).contains("needs --trusted-proxy"), "{}", stderr(&out));
    let out = check(&["--trusted-proxy", "130.176.0.0/17", "--proxy-client-ca", "ca.pem", "--proxy-client-ca", "none"]);
    assert!(out.status.code() == Some(2) && stderr(&out).contains("not both"), "{}", stderr(&out));

    // A public relay over plain HTTP behind a firewalled proxy, from a configuration file
    let file = std::env::temp_dir().join(format!("relay-proxy-none-{}.conf", std::process::id()));
    let public = "public\nbind = 0.0.0.0\ntrusted-proxy = 130.176.0.0/17\nallow-origin = https://evaluation.example.com\n\
                  allow-host = mqtt.example.com\nallow-port = 8883\n";
    std::fs::write(&file, format!("{public}proxy-client-ca = none\n")).unwrap();
    let out = check(&["--config", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("without a certificate (a firewall restricts them); no other connections"));
    std::fs::write(&file, public).unwrap();
    let out = check(&["--config", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2), "without none, it still needs a CA");
    std::fs::remove_file(&file).unwrap();
}

// A certificate for `localhost` as PEM files in `dir`, overwriting the previous ones
fn write_cert(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let (cert_path, key_path) = (dir.join("cert.pem"), dir.join("key.pem"));
    std::fs::write(&cert_path, cert.pem()).unwrap();
    std::fs::write(&key_path, signing_key.serialize_pem()).unwrap();
    (cert_path, key_path)
}

fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn a_renewed_certificate_is_loaded_without_a_restart() {
    let dir = test_dir("reload");
    let (cert, key) = write_cert(&dir);
    let tls = Tls::new(tls_config(&cert, &key, None).unwrap());
    let first = tls.current();
    reload_on_change(tls.clone(), cert.clone(), key.clone(), None, Duration::from_millis(50));

    // A key that does not load keeps the old setup
    thread::sleep(Duration::from_millis(100));
    std::fs::write(&key, "not a key").unwrap();
    thread::sleep(Duration::from_millis(300));
    assert!(Arc::ptr_eq(&first, &tls.current()), "a broken key replaced the working setup");

    // A whole new pair is loaded for new connections
    write_cert(&dir);
    assert!(wait_for(|| !Arc::ptr_eq(&first, &tls.current())), "the renewed certificate was not loaded");
    std::fs::remove_dir_all(&dir).unwrap();
}


// A raw WebSocket upgrade for `path`; the 101 is left unread
fn raw_upgrade(relay: u16, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: https://ok.example\r\n\r\n").unwrap();
    stream
}

#[test]
fn listen_and_accept_need_a_forward() {
    let relay = start_relay(Config { resolver: loopback_ok(), ..Config::default() });
    assert_eq!(refused_status(ws_connect(relay, "/listen", "https://ok.example")), 404);
    assert_eq!(refused_status(ws_connect(relay, "/accept?id=1&session=00", "https://ok.example")), 404);
}

#[test]
fn a_replaced_listen_releases_its_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = listener.local_addr().unwrap().port();
    let forward = TcpListener::bind("127.0.0.1:0").unwrap();
    let host_port = forward.local_addr().unwrap().port();
    let config = Config { max_connections_per_ip: 2, ..Config::default() };
    let forwards = vec![(forward, Forward { host_port, guest_port: 80 })];
    thread::spawn(move || serve_bound(listener, forwards, config));
    // The first page never closes its socket; the second replaces it
    let (_first, _) = listen(relay);
    let (_second, _) = listen(relay);
    thread::sleep(Duration::from_millis(700));
    assert!(version_status(relay).starts_with("HTTP/1.1 200"), "the replaced /listen still holds its slot");
}

// A host that sends without end
fn start_flood() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || while stream.write_all(&[0x5a; 64 * 1024]).is_ok() {});
        }
    });
    port
}

#[test]
fn a_page_that_stops_reading_releases_its_flow() {
    let flood = start_flood();
    let relay = start_relay(Config {
        resolver: loopback_ok(),
        max_connections_per_ip: 1,
        write_timeout: Duration::from_secs(1),
        ..Config::default()
    });
    let _page = raw_upgrade(relay, &format!("/tcp?host=127.0.0.1&port={flood}"));
    // The page reads nothing, so the relay's writes to it stall once the socket buffers fill
    thread::sleep(Duration::from_secs(5));
    assert!(version_status(relay).starts_with("HTTP/1.1 200"), "the stalled flow still holds its slot");
}

// A masked binary frame of any size, with FIN and opcode in `b0`
fn big_frame(b0: u8, payload: &[u8]) -> Vec<u8> {
    let mask = [0x11, 0x22, 0x33, 0x44];
    let mut out = vec![b0, 0x80 | 127];
    out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
    out
}

// Bytes from `stream` until it ends; None when it is still open after `limit`
fn read_to_end_within(stream: &mut TcpStream, limit: Duration) -> Option<Vec<u8>> {
    stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let (until, mut out, mut buf) = (Instant::now() + limit, Vec::new(), [0u8; 4096]);
    while Instant::now() < until {
        match stream.read(&mut buf) {
            Ok(0) => return Some(out),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return Some(out),
        }
    }
    None
}

#[test]
fn messages_over_64_kib_close_the_flow() {
    let echo = start_echo(b"");
    let relay = start_relay(Config { resolver: loopback_ok(), ..Config::default() });
    let cases: [Vec<u8>; 2] = [
        big_frame(0x82, &[1u8; 70_000]),
        [big_frame(0x02, &[1u8; 40_000]), big_frame(0x80, &[1u8; 40_000])].concat(),
    ];
    for frames in cases {
        let mut page = raw_upgrade(relay, &format!("/tcp?host=127.0.0.1&port={echo}"));
        let _ = page.write_all(&frames);
        let got = read_to_end_within(&mut page, Duration::from_secs(3)).expect("the relay kept the flow open");
        let close = got.windows(4).any(|w| w == [0x88, 0x02, 0x03, 0xea]);
        assert!(close, "no close with code 1002 after an oversized message");
    }
}

#[test]
fn client_is_the_last_entry_of_every_forwarded_line() {
    let head = b"GET / HTTP/1.1\r\nHost: x\r\nX-Forwarded-For: 9.9.9.9\r\nX-Forwarded-For: 8.8.8.8, 1.1.1.1\r\n\r\n";
    let (req, _) = read_request(&mut &head[..], Duration::from_secs(1)).unwrap();
    let proxy: Cidr = "127.0.0.1/32".parse().unwrap();
    assert_eq!(client_of("127.0.0.1".parse().unwrap(), &req, &[proxy]), "1.1.1.1".parse::<IpAddr>().unwrap());
}

#[test]
fn a_tls_trickle_does_not_outlive_the_head_time() {
    let relay = start_relay(Config { tls: Some(Tls::new(test_tls().server)), head_timeout: Duration::from_secs(1), ..Config::default() });
    let mut stream = TcpStream::connect(("127.0.0.1", relay)).unwrap();
    let mut writer = stream.try_clone().unwrap();
    // A handshake record and a ClientHello header that announce more bytes, then one byte every 200 ms
    thread::spawn(move || {
        let _ = writer.write_all(&[0x16, 0x03, 0x01, 0x3e, 0x80, 0x01, 0x00, 0x3e, 0x7b]);
        for _ in 0..30 {
            thread::sleep(Duration::from_millis(200));
            if writer.write_all(&[0]).is_err() {
                break;
            }
        }
    });
    let start = Instant::now();
    assert!(read_to_end_within(&mut stream, Duration::from_secs(4)).is_some(), "the trickling connection outlived the head time");
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn public_origins_are_https_and_narrow() {
    for ok in ["https://evaluation.example.com", "https://a.example.com:8443", "https://*.previews.rainmaker.example.com"] {
        assert!(public_origin(ok), "{ok}");
    }
    for bad in ["http://evaluation.example.com", "https://*.com", "https://*.example.com", "https://*", "*", "https://a.example.com/path", "https://1.2.3.4", "https://a b.example.com", "https://a.example.com:0"] {
        assert!(!public_origin(bad), "{bad}");
    }
}
