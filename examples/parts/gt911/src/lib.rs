//! A GT911 capacitive touch controller on I2C, written as a virtual part
//! somebody touches.
//!
//! The firmware reads it as `muse/src/touch.rs` does: a 16-bit register
//! address, then the bytes of that register. Status is at 0x814E (bit 7 =
//! data ready, low nibble = touch count); point 1 is at 0x814F (id, X lo/hi,
//! Y lo/hi, size lo/hi); writing 0 to 0x814E clears the buffer. The
//! controller pulls its INT pin low for each new report and the driver
//! clears one by writing 0 to the status register — the point bytes stay
//! readable after the clear, because the firmware reads the point right
//! after clearing. A page or a script puts a finger down, moves it and
//! lifts it with `on_input`. README.md lists what it leaves out.
//!
//! Modelled on `cst9220` (same shape: I2C claim + INT pin driven low per
//! new report + `on_input` tap/drag/lift + 16-bit register addressing),
//! with the GT911 register map instead of CST9220's 0xD000 report.

use esp_part::prelude::*;

const SCL: &str = "SCL";
const SDA: &str = "SDA";
/// The interrupt output, active low. Left out on a board that polls.
const INT: &str = "INT";
/// The panel the controller is bonded to, in its own coordinate units.
/// Defaults to the display size; the firmware scales from these.
const W: &str = "W";
const H: &str = "H";

/// GT911 I2C address: 0x5D default, 0x14 alternate (board `addr`).
const DEFAULT_ADDR: u32 = 0x5D;

/// The registers the driver reads.
const REG_STATUS: u16 = 0x814E;
const REG_POINT1: u16 = 0x814F;

/// Status byte: bit 7 = data ready, low nibble = touch count.
const STATUS_READY: u8 = 0x80;

/// Point size, in the controller's units, as the driver sees it.
const POINT_SIZE: u16 = 0x10;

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
struct Gt911 {
    scl: Option<u32>,
    sda: Option<u32>,
    int: Option<u32>,
    addr: u32,
    width: u16,
    height: u16,
    /// The register the last write addressed.
    reg: u16,
    /// Where the finger is, while one is down.
    point: Option<(u16, u16)>,
    /// A finger was lifted and the driver has not read that yet.
    released: bool,
    /// The release report was read: the next clear is for it.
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

impl Device for Gt911 {
    const NAME: &'static str = "gt911";
    const ON_BUS: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        self.scl = config.pins.get(SCL).copied();
        self.sda = config.pins.get(SDA).copied();
        self.int = config.pins.get(INT).copied();
        self.addr = if config.addr == 0 { DEFAULT_ADDR } else { config.addr };
        self.width = config.pins.get(W).map(|w| *w as u16).unwrap_or(1280);
        self.height = config.pins.get(H).map(|h| *h as u16).unwrap_or(800);
    }

    fn claims(&self) -> Vec<Claim> {
        let i2c = I2cClaim { addr: self.addr, scl_pin: self.scl, sda_pin: self.sda };
        let mut claims = vec![Claim { what: Some(claim::What::I2c(i2c)) }];
        claims.extend(self.int.map(|int| drives(1 << int)));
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
            // Writing 0 to the status register clears the buffer — but only
            // for a report the driver has already read. A clear that crossed
            // the lift is for the press report, and the release survives it.
            // Clearing while a finger is down changes nothing: the point
            // bytes stay readable, because the driver reads the point right
            // after clearing.
            if self.reg == REG_STATUS
                && rest.first() == Some(&0)
                && std::mem::take(&mut self.release_read)
            {
                self.released = false;
            }
        }
        reply.ack = true;
        reply.data = self.read(i2c.read_len as usize);
        self.release_read |= i2c.read_len > 0 && self.reg == REG_STATUS && self.released;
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
    /// lifts it, and `tap:X,Y` is a finger down and up again. Coordinates
    /// are clamped to the panel the part was configured for.
    fn on_input(&mut self, name: &str) {
        let (kind, at) = name.split_once(':').unwrap_or((name, ""));
        let point = at.split_once(',').and_then(|(x, y)| {
            let (x, y) = (x.trim().parse::<u16>().ok()?, y.trim().parse::<u16>().ok()?);
            Some((x.min(self.width - 1), y.min(self.height - 1)))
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

impl Gt911 {
    fn lift(&mut self) {
        self.point = None;
        self.hold = None;
        self.released = true;
        self.notify = true;
    }

    /// `len` bytes of the register addressed, zeros past what it holds.
    fn read(&self, len: usize) -> Vec<u8> {
        let mut data: Vec<u8> = match self.reg {
            REG_STATUS => {
                // Ready + count while touched, ready + zero on release, else idle.
                vec![match (self.point.is_some(), self.released) {
                    (true, _) => STATUS_READY | 1,
                    (false, true) => STATUS_READY,
                    (false, false) => 0,
                }]
            }
            REG_POINT1 => match self.point {
                // One finger, id 0, X lo/hi, Y lo/hi, size lo/hi.
                Some((x, y)) => vec![
                    0,
                    (x & 0xFF) as u8,
                    (x >> 8) as u8,
                    (y & 0xFF) as u8,
                    (y >> 8) as u8,
                    (POINT_SIZE & 0xFF) as u8,
                    (POINT_SIZE >> 8) as u8,
                ],
                None => Vec::new(),
            },
            _ => Vec::new(),
        };
        data.resize(len, 0);
        data
    }
}

// The driver's longest transfer is a few tens of bytes.
esp_part::export_part!(Gt911, buffer = 512);

#[cfg(test)]
mod tests {
    use super::*;

    fn touch() -> Gt911 {
        let mut t = Gt911::default();
        let pins = [(SCL, 3), (SDA, 56), (INT, 6)]
            .iter()
            .map(|(n, p)| (n.to_string(), *p))
            .collect();
        t.configure(&PartConfig { pins, ..Default::default() });
        t
    }

    fn xfer(t: &mut Gt911, write: &[u8], read_len: u32) -> Vec<u8> {
        let i2c = I2cTransaction { addr: DEFAULT_ADDR, write: write.to_vec(), read_len, ..Default::default() };
        let reply = t
            .on_bus(&BusRequest { op: Some(bus_request::Op::I2c(i2c)), ..Default::default() })
            .unwrap();
        assert!(reply.ack);
        reply.data
    }

    /// The firmware's read pattern: status, clear, then the point.
    fn status(t: &mut Gt911) -> u8 {
        xfer(t, &[0x81, 0x4E], 1)[0]
    }

    fn clear(t: &mut Gt911) {
        xfer(t, &[0x81, 0x4E, 0x00], 0);
    }

    fn point(t: &mut Gt911) -> Vec<u8> {
        xfer(t, &[0x81, 0x4F], 7)
    }

    #[test]
    fn untouched_it_answers_nothing() {
        let mut t = touch();
        assert_eq!(status(&mut t), 0);
        assert_eq!(point(&mut t), [0; 7]);
        assert_eq!(xfer(&mut t, &[0x81, 0x50], 4), [0; 4], "unmodelled registers read zeros");
        assert_eq!(t.claims()[0].what, Some(claim::What::I2c(I2cClaim { addr: 0x5D, scl_pin: Some(3), sda_pin: Some(56) })));
        assert_eq!(t.claims()[1], drives(1 << 6));
    }

    #[test]
    fn a_finger_is_reported_with_a_pulse_and_again_while_it_stays() {
        let mut t = touch();
        assert!(t.poll(1_000).is_none() && status(&mut t) == 0, "untouched: no pulse, no report");
        t.on_input("down:300,45");
        let pulse = t.poll(2_000).expect("INT for the new report");
        assert_eq!(pulse, play(6, false, &[INT_LOW_NS], 2_000));
        assert!(t.poll(3_000).is_none(), "one pulse a report");
        // The firmware's pattern: status, clear, then the point.
        assert_eq!(status(&mut t), 0x81);
        clear(&mut t);
        assert_eq!(point(&mut t), [0x00, 0x2C, 0x01, 0x2D, 0x00, 0x10, 0x00]);
        assert!(t.poll(2_000 + REPORT_NS).is_some(), "held: reported again");
    }

    #[test]
    fn a_lifted_finger_is_reported_once() {
        let mut t = touch();
        t.on_input("down:1,2");
        t.poll(0);
        t.on_input("up");
        assert!(t.poll(MIN_PRESS_NS).is_some());
        assert_eq!(status(&mut t), 0x80, "ready, zero touches");
        clear(&mut t);
        assert_eq!(status(&mut t), 0, "cleared: nothing more to tell");
        assert!(t.poll(MIN_PRESS_NS + 10 * REPORT_NS).is_none());
    }

    #[test]
    fn a_tap_lifts_by_itself_and_a_move_needs_a_finger() {
        let mut t = touch();
        t.on_input("move:5,5");
        assert!(t.poll(0).is_none() && t.point.is_none());
        t.on_input("tap:2000,900");
        assert!(t.poll(1_000).is_some());
        assert_eq!(t.point, Some((1279, 799)), "kept on the panel");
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
        assert_eq!(status(&mut t), 0x81);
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
    fn a_lift_between_a_read_and_its_clear_is_still_reported() {
        let mut t = touch();
        t.on_input("down:1,2");
        t.poll(0);
        assert_eq!(status(&mut t), 0x81);
        t.on_input("up");
        t.poll(MIN_PRESS_NS);
        // The clear was for the press report, not the release.
        clear(&mut t);
        assert_eq!(status(&mut t), 0x80, "the release survives the clear");
        clear(&mut t);
        assert_eq!(status(&mut t), 0);
    }

    #[test]
    fn size_and_address_come_from_the_board() {
        let mut t = Gt911::default();
        let pins = [(SCL, 3), (SDA, 56), (W, 640), (H, 480)]
            .iter()
            .map(|(n, p)| (n.to_string(), *p))
            .collect();
        t.configure(&PartConfig { pins, addr: 0x14, ..Default::default() });
        assert_eq!(t.claims()[0].what, Some(claim::What::I2c(I2cClaim { addr: 0x14, scl_pin: Some(3), sda_pin: Some(56) })));
        assert_eq!(t.claims().len(), 1, "no INT pin wired: no drive claim");
        t.on_input("tap:700,500");
        assert_eq!(t.point, Some((639, 479)), "clamped to the configured panel");
    }
}
