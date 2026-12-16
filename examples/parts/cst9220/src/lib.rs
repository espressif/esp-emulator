//! A CST9220 capacitive touch controller on I2C, written as a virtual part
//! somebody touches.
//!
//! The firmware reads it as `esp_lcd_touch_cst9220` does: a 16-bit register
//! address, then the bytes of that register. The touch report is at 0xD000;
//! the controller pulls its INT pin low for each new report and the driver
//! acknowledges one by writing 0xAB after the address. A page or a script
//! puts a finger down, moves it and lifts it with `on_input`. README.md
//! lists what it leaves out.

use esp_part::prelude::*;

const SCL: &str = "SCL";
const SDA: &str = "SDA";
/// The interrupt output, active low. Left out on a board that polls.
const INT: &str = "INT";

const DEFAULT_ADDR: u32 = 0x5A;

/// The registers the driver reads.
const REG_REPORT: u16 = 0xD000;
const REG_RESOLUTION: u16 = 0xD1F8;
const REG_CHECKCODE: u16 = 0xD1FC;
const REG_PROJECT: u16 = 0xD204;
/// What ends a report, and what the driver writes back to acknowledge it.
const ACK: u8 = 0xAB;

/// The panel the controller is bonded to, and its ids as the driver checks
/// them.
const WIDTH: u16 = 480;
const HEIGHT: u16 = 480;
const PROJECT_ID: u16 = 0x6854;
const CHIP_ID: u16 = 0x9220;

/// INT is low for this long for a report, and a finger held down is
/// reported again this often.
const INT_LOW_NS: u32 = 2_000_000;
const REPORT_NS: u64 = 16_000_000;
/// How long a `tap` holds the finger down.
const TAP_NS: u64 = 120_000_000;
/// The shortest press: a finger lifted sooner stays down this long, so the
/// driver reads the press before the release.
const MIN_PRESS_NS: u64 = 50_000_000;

#[derive(Default)]
struct Cst9220 {
    scl: Option<u32>,
    sda: Option<u32>,
    int: Option<u32>,
    addr: u32,
    /// The register the last write addressed.
    reg: u16,
    /// Where the finger is, while one is down.
    point: Option<(u16, u16)>,
    /// A finger was lifted and the driver has not read that yet.
    released: bool,
    /// The release report was read: the next acknowledge is for it.
    release_read: bool,
    /// A report is new: INT is owed a pulse.
    notify: bool,
    /// When INT was last pulsed.
    last_int: u64,
    /// When the finger went down: the time of the first `poll` after it.
    down_at: Option<u64>,
    /// The finger lifts once it has been down this long: a tap, or a finger
    /// lifted that `poll` has not let go yet.
    hold: Option<u64>,
}

impl Device for Cst9220 {
    const NAME: &'static str = "cst9220";
    const ON_BUS: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        self.scl = config.pins.get(SCL).copied();
        self.sda = config.pins.get(SDA).copied();
        self.int = config.pins.get(INT).copied();
        self.addr = if config.addr == 0 { DEFAULT_ADDR } else { config.addr };
    }

    fn claims(&self) -> Vec<Claim> {
        let i2c = I2cClaim { addr: self.addr, scl_pin: self.scl, sda_pin: self.sda };
        let mut claims = vec![Claim { what: Some(claim::What::I2c(i2c)) }];
        claims.extend(self.int.and_then(drives_pin));
        claims
    }

    fn on_bus(&mut self, request: &BusRequest) -> Option<BusReply> {
        let (correlation_id, op) = (request.correlation_id, BusOp::I2c as i32);
        let mut reply = BusReply { correlation_id, op, ..Default::default() };
        let Some(bus_request::Op::I2c(i2c)) = &request.op else { return Some(reply) };
        if i2c.addr != self.addr {
            return Some(reply);
        }
        if let [hi, lo, rest @ ..] = &i2c.write[..] {
            self.reg = u16::from(*hi) << 8 | u16::from(*lo);
            // The driver has the report: a release is told once.
            // An acknowledge that crossed the lift is for the report before.
            if self.reg == REG_REPORT && rest.first() == Some(&ACK) && std::mem::take(&mut self.release_read) {
                self.released = false;
            }
        }
        reply.ack = true;
        reply.data = self.read(i2c.read_len as usize);
        self.release_read |= i2c.read_len > 0 && self.reg == REG_REPORT && self.released && self.point.is_none();
        Some(reply)
    }

    /// Lifts a finger whose time is up. INT: a pulse for each new report,
    /// and again while a finger stays down. A level held low would storm a driver that takes it as one.
    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        // A chip reset starts emulated time over.
        if self.last_int > now_ns {
            self.last_int = 0;
        }
        if self.point.is_some() {
            // A chip reset starts time over, and the press with it.
            let down = self.down_at.filter(|&at| at <= now_ns).unwrap_or(now_ns);
            self.down_at = Some(down);
            if self.hold.is_some_and(|hold| now_ns >= down + hold) {
                self.lift();
            }
        }
        let held = self.point.is_some() && now_ns >= self.last_int + REPORT_NS;
        if !std::mem::take(&mut self.notify) && !held {
            return None;
        }
        self.last_int = now_ns;
        Some(play(self.int?, false, &[INT_LOW_NS], now_ns))
    }

    /// `down:X,Y` puts a finger on the panel, `move:X,Y` moves it, `up`
    /// lifts it, and `tap:X,Y` is a finger down and up again.
    fn on_input(&mut self, name: &str) {
        let (kind, at) = name.split_once(':').unwrap_or((name, ""));
        let point = at.split_once(',').and_then(|(x, y)| {
            let (x, y) = (x.trim().parse::<u16>().ok()?, y.trim().parse::<u16>().ok()?);
            Some((x.min(WIDTH - 1), y.min(HEIGHT - 1)))
        });
        match (kind, point) {
            ("down" | "tap", Some(p)) => {
                self.point = Some(p);
                self.down_at = None;
                self.hold = (kind == "tap").then_some(TAP_NS);
                self.notify = true;
            }
            // A move with no finger down is not a touch.
            ("move", Some(p)) if self.point.is_some() && self.point != Some(p) => {
                self.point = Some(p);
                self.notify = true;
            }
            // `poll` lets go, no sooner than the shortest press.
            ("up", _) if self.point.is_some() => self.hold = Some(MIN_PRESS_NS),
            _ => {}
        }
    }

    fn state(&self) -> Option<State> {
        let state = State::new().set("touched", self.point.is_some());
        Some(match self.point {
            Some((x, y)) => state.set("x", x).set("y", y),
            None => state,
        })
    }
}

impl Cst9220 {
    fn lift(&mut self) {
        self.point = None;
        self.hold = None;
        self.released = true;
        self.notify = true;
    }

    /// `len` bytes of the register addressed, zeros past what it holds.
    fn read(&self, len: usize) -> Vec<u8> {
        let mut data: Vec<u8> = match self.reg {
            REG_REPORT => match self.point {
                // One finger, id 0, pressed (0x06), 12-bit coordinates.
                Some((x, y)) => vec![0x06, (x >> 4) as u8, (y >> 4) as u8, ((x & 0xF) << 4 | y & 0xF) as u8, 0x10, 1, ACK],
                None if self.released => vec![0, 0, 0, 0, 0, 1, ACK],
                None => Vec::new(),
            },
            REG_RESOLUTION => [WIDTH.to_le_bytes(), HEIGHT.to_le_bytes()].concat(),
            REG_PROJECT => [PROJECT_ID.to_le_bytes(), CHIP_ID.to_le_bytes(), [1, 0], [0, 0]].concat(),
            REG_CHECKCODE => vec![0x12, 0x34, 0x56, 0x78],
            _ => Vec::new(),
        };
        data.resize(len, 0);
        data
    }
}

// The driver's longest transfer is a few tens of bytes.
esp_part::export_part!(Cst9220, buffer = 512);

#[cfg(test)]
mod tests {
    use super::*;

    fn touch() -> Cst9220 {
        let mut t = Cst9220::default();
        let pins = [(SCL, 3), (SDA, 56), (INT, 6)].iter().map(|(n, p)| (n.to_string(), *p)).collect();
        t.configure(&PartConfig { pins, ..Default::default() });
        t
    }

    fn xfer(t: &mut Cst9220, write: &[u8], read_len: u32) -> Vec<u8> {
        let i2c = I2cTransaction { addr: DEFAULT_ADDR, write: write.to_vec(), read_len, ..Default::default() };
        let reply = t.on_bus(&BusRequest { op: Some(bus_request::Op::I2c(i2c)), ..Default::default() }).unwrap();
        assert!(reply.ack);
        reply.data
    }

    fn report(t: &mut Cst9220) -> Vec<u8> {
        let data = xfer(t, &[0xD0, 0x00], 7);
        xfer(t, &[0xD0, 0x00, ACK], 0);
        data
    }

    #[test]
    fn the_driver_finds_the_controller_it_expects() {
        let mut t = touch();
        assert_eq!(xfer(&mut t, &[0xD2, 0x04], 4), [0x54, 0x68, 0x20, 0x92]);
        assert_eq!(xfer(&mut t, &[0xD1, 0xF8], 4), [0xE0, 0x01, 0xE0, 0x01]);
        assert_eq!(t.claims()[1], drives(1 << 6));
    }

    #[test]
    fn a_finger_is_reported_with_a_pulse_and_again_while_it_stays() {
        let mut t = touch();
        assert!(t.poll(1_000).is_none() && report(&mut t)[6] == 0, "untouched: no pulse, no report");
        t.on_input("down:300,45");
        let pulse = t.poll(2_000).expect("INT for the new report");
        assert_eq!(pulse, play(6, false, &[INT_LOW_NS], 2_000));
        assert!(t.poll(3_000).is_none(), "one pulse a report");
        assert_eq!(report(&mut t), [0x06, 0x12, 0x02, 0xCD, 0x10, 1, ACK]);
        assert!(t.poll(2_000 + REPORT_NS).is_some(), "held: reported again");
    }

    #[test]
    fn a_lifted_finger_is_reported_once() {
        let mut t = touch();
        t.on_input("down:1,2");
        t.poll(0);
        t.on_input("up");
        assert!(t.poll(MIN_PRESS_NS).is_some());
        assert_eq!(report(&mut t), [0, 0, 0, 0, 0, 1, ACK]);
        assert_eq!(report(&mut t), [0; 7], "acknowledged: nothing more to tell");
        assert!(t.poll(MIN_PRESS_NS + 10 * REPORT_NS).is_none());
    }

    #[test]
    fn a_tap_lifts_by_itself_and_a_move_needs_a_finger() {
        let mut t = touch();
        t.on_input("move:5,5");
        assert!(t.poll(0).is_none() && t.point.is_none());
        t.on_input("tap:479,900");
        assert!(t.poll(1_000).is_some());
        assert_eq!(t.point, Some((479, 479)), "kept on the panel");
        t.poll(1_000 + TAP_NS - 1);
        assert!(t.point.is_some());
        assert!(t.poll(1_000 + TAP_NS).is_some() && t.point.is_none(), "lifted, with its report");
    }

    #[test]
    fn a_finger_lifted_at_once_is_still_a_press() {
        let mut t = touch();
        t.poll(1_000);
        // Down and up with no time between them, as from a page that fell behind.
        t.on_input("down:10,20");
        t.on_input("up");
        assert!(t.poll(2_000).is_some() && t.point.is_some(), "the press is reported first");
        assert_eq!(report(&mut t)[0], 0x06);
        t.poll(2_000 + MIN_PRESS_NS - 1);
        assert!(t.point.is_some(), "down for the shortest press");
        assert!(t.poll(2_000 + MIN_PRESS_NS).is_some() && t.point.is_none(), "then it lifts");
        // A press longer than that lifts when the finger does.
        t.on_input("down:10,20");
        t.poll(1_000_000_000);
        t.poll(1_100_000_000);
        t.on_input("up");
        assert!(t.poll(1_100_000_001).is_some() && t.point.is_none());
    }

    #[test]
    fn a_chip_reset_starts_the_press_over() {
        let mut t = touch();
        t.on_input("down:10,20");
        t.poll(5_000_000_000);
        // Emulated time starts over at a chip reset.
        t.poll(1_000);
        t.on_input("up");
        t.poll(1_000 + MIN_PRESS_NS - 1);
        assert!(t.point.is_some());
        t.poll(1_000 + MIN_PRESS_NS);
        assert!(t.point.is_none());
    }

    #[test]
    fn a_lift_between_a_read_and_its_acknowledge_is_still_reported() {
        let mut t = touch();
        t.on_input("down:1,2");
        t.poll(0);
        assert_eq!(xfer(&mut t, &[0xD0, 0x00], 7)[0], 0x06);
        t.on_input("up");
        t.poll(MIN_PRESS_NS);
        xfer(&mut t, &[0xD0, 0x00, ACK], 0);
        assert_eq!(report(&mut t), [0, 0, 0, 0, 0, 1, ACK], "the acknowledge was for the press");
        assert_eq!(report(&mut t), [0; 7]);
    }

    #[test]
    fn its_int_on_a_net_claims_no_pad() {
        let mut t = Cst9220::default();
        let pins = [(SCL, 3), (SDA, 56), (INT, 64)].iter().map(|(n, p)| (n.to_string(), *p)).collect();
        t.configure(&PartConfig { pins, ..Default::default() });
        assert!(t.claims().iter().all(|c| !matches!(c.what, Some(claim::What::Gpio(_)))));
    }
}
