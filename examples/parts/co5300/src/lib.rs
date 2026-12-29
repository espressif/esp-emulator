//! A CO5300 480 x 480 AMOLED panel on QSPI, written as a virtual part that
//! draws.
//!
//! The firmware drives it as `esp_lcd`'s QSPI panel IO does: each frame
//! opens with a four-byte opcode word on one line (0x02 for a command with
//! parameters, 0x32 for one whose data follows on four lines, then a zero,
//! the command, a zero), and the bytes after it are the command's
//! parameters or pixels, in as many transfers as the driver cuts them
//! while it holds chip select. The window commands and the memory write
//! land pixels in the frame buffer, which `part_render` hands out as RGBA
//! rows. With tearing effect on, the part pulses its TE pin once a frame.
//! README.md lists what it leaves out.

use esp_part::prelude::*;

/// The part's own pin names. `CS` is what the emulator finds the device by;
/// the others are checked against that bus. `TE` is the tearing effect
/// output, left out on a board that does not wire it.
const CS: &str = "CS";
const SCK: &str = "SCK";
const D0: &str = "D0";
const D1: &str = "D1";
const D2: &str = "D2";
const D3: &str = "D3";
const TE: &str = "TE";

const WIDTH: usize = 480;
const HEIGHT: usize = 480;
/// What `render` hands out before the rows: the first row, how many rows,
/// and the panel's width and height, each 16 bits, little-endian.
const HEADER: usize = 8;

/// The frame's opcode word: a command whose parameters follow on one line,
/// a command whose data follows on four, and a read.
const OP_WRITE: u8 = 0x02;
const OP_WRITE_QUAD: u8 = 0x32;
const OP_READ: u8 = 0x03;

const SWRESET: u8 = 0x01;
const SLPIN: u8 = 0x10;
const SLPOUT: u8 = 0x11;
const INVOFF: u8 = 0x20;
const INVON: u8 = 0x21;
const DISPOFF: u8 = 0x28;
const DISPON: u8 = 0x29;
const CASET: u8 = 0x2A;
const RASET: u8 = 0x2B;
const RAMWR: u8 = 0x2C;
const TEOFF: u8 = 0x34;
const TEON: u8 = 0x35;
const MADCTL: u8 = 0x36;
const MY: u8 = 0x80;
const MX: u8 = 0x40;
const MV: u8 = 0x20;
const BGR: u8 = 0x08;
const COLMOD: u8 = 0x3A;
const RAMWRC: u8 = 0x3C;
const WRDISBV: u8 = 0x51;
const WRCTRLD: u8 = 0x53;
const BCTRL: u8 = 0x20;

/// The panel refreshes 60 times a second; TE is high for the first
/// millisecond of each refresh.
const FRAME_NS: u32 = 16_666_667;
const TE_HIGH_NS: u32 = 1_000_000;
/// Refreshes put on the TE pin at a time, and how long before the last of
/// them ends the next run is sent.
const TE_RUN: usize = 8;
const TE_LEAD_NS: u64 = 20_000_000;

struct Co5300 {
    cs: Option<u32>,
    sck: Option<u32>,
    data: [Option<u32>; 4],
    te: Option<u32>,
    /// The frame buffer: RGBA, rows top to bottom.
    fb: Vec<u8>,
    /// The opcode word of the frame under way, as far as it has come.
    head: Vec<u8>,
    /// The command of the frame under way, and its parameters so far.
    cmd: Option<u8>,
    args: Vec<u8>,
    /// The window (CASET, RASET), first and last, inclusive.
    cols: (usize, usize),
    rows: (usize, usize),
    /// Where the next pixel goes.
    x: usize,
    y: usize,
    /// Bytes a pixel (COLMOD): 2 for RGB565, 3 for RGB666 and RGB888.
    bpp: usize,
    madctl: u8,
    /// A pixel's first bytes, when a transfer ended inside it.
    part: Vec<u8>,
    on: bool,
    asleep: bool,
    inverted: bool,
    brightness: u8,
    bctrl: bool,
    te_on: bool,
    /// When the TE run last sent ends.
    te_until: u64,
    /// The time of the last `poll`, to tell a chip reset by.
    last_poll: u64,
    /// The rows changed since `render` last answered, first and last.
    dirty: Option<(usize, usize)>,
    /// Output settings at the last render (BGR, inversion, brightness).
    shown: (bool, bool, u8),
    out: Vec<u8>,
}

impl Default for Co5300 {
    fn default() -> Self {
        let mut fb = vec![0; WIDTH * HEIGHT * 4];
        fb.chunks_exact_mut(4).for_each(|p| p[3] = 0xFF);
        Self {
            cs: None,
            sck: None,
            data: [None; 4],
            te: None,
            fb,
            head: Vec::new(),
            cmd: None,
            args: Vec::new(),
            cols: (0, WIDTH - 1),
            rows: (0, HEIGHT - 1),
            x: 0,
            y: 0,
            bpp: 2,
            madctl: 0,
            part: Vec::new(),
            on: false,
            asleep: true,
            inverted: false,
            brightness: 0xFF,
            bctrl: true,
            te_on: false,
            te_until: 0,
            last_poll: 0,
            // The first `render` draws the dark panel.
            dirty: Some((0, HEIGHT - 1)),
            shown: (false, false, 0),
            out: Vec::new(),
        }
    }
}

impl Device for Co5300 {
    const NAME: &'static str = "co5300";
    const ON_BUS: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        let pin = |name: &str| config.pins.get(name).copied();
        self.cs = pin(CS);
        self.sck = pin(SCK);
        self.data = [pin(D0), pin(D1), pin(D2), pin(D3)];
        self.te = pin(TE);
    }

    /// The chip select the panel is selected by, with its clock and data
    /// pads for the emulator to check, and the TE pin it drives.
    fn claims(&self) -> Vec<Claim> {
        let [d0, d1, d2, d3] = self.data;
        let spi = SpiClaim { cs_pin: self.cs, clk_pin: self.sck, mosi_pin: d0, miso_pin: d1, wp_pin: d2, hd_pin: d3, ..Default::default() };
        let mut claims = vec![Claim { what: Some(claim::What::Spi(spi)) }];
        claims.extend(self.te.and_then(drives_pin));
        claims
    }

    /// One transfer on the panel's chip select. A read is answered with
    /// zeros: the driver reads nothing it acts on.
    fn on_bus(&mut self, request: &BusRequest) -> Option<BusReply> {
        let Some(bus_request::Op::Spi(spi)) = &request.op else { return None };
        let mut tx = &spi.tx[..];
        if self.head.len() < 4 {
            let take = (4 - self.head.len()).min(tx.len());
            self.head.extend_from_slice(&tx[..take]);
            tx = &tx[take..];
            if self.head.len() == 4 && matches!(self.head[0], OP_WRITE | OP_WRITE_QUAD | OP_READ) {
                self.command(self.head[2]);
            }
        }
        if self.head.len() == 4 {
            self.data(tx);
        }
        if !spi.cs_keep_active {
            // Chip select rises: the frame ends, and with it its command.
            self.end_frame();
        }
        (spi.rx_len > 0).then(|| BusReply {
            correlation_id: request.correlation_id,
            ack: true,
            data: vec![0; spi.rx_len as usize],
            op: BusOp::Spi as i32,
        })
    }

    /// The TE pin: high for a millisecond at the start of each refresh,
    /// sent a run of refreshes ahead while tearing effect is on.
    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        // A chip reset starts emulated time over, lets go of chip select
        // and drops what was scheduled: the frame under way is over, and
        // the TE run sent belongs to the old timeline.
        if now_ns < std::mem::replace(&mut self.last_poll, now_ns) {
            self.end_frame();
            self.te_until = 0;
        }
        let te = self.te.filter(|_| self.te_on && !self.asleep)?;
        let run = TE_RUN as u64 * u64::from(FRAME_NS);
        if now_ns + TE_LEAD_NS < self.te_until {
            return None;
        }
        // A run that would start in the past starts now.
        let start = self.te_until.max(now_ns);
        let mut widths = [0u32; 2 * TE_RUN];
        for pair in widths.chunks_exact_mut(2) {
            pair.copy_from_slice(&[TE_HIGH_NS, FRAME_NS - TE_HIGH_NS]);
        }
        self.te_until = start + run;
        // The last low time is left off: the pin rests low until the next
        // run, or for good when tearing effect goes off.
        Some(play(te, true, &widths[..2 * TE_RUN - 1], start))
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("on", self.lit())
                .set("brightness", self.brightness)
                .set("rendered_brightness", self.level())
                .set("te", self.te_on)
                .set("width", WIDTH)
                .set("height", HEIGHT)
                .set("format", "rgba-rows"),
        )
    }

    /// The rows that changed since the last call, after the header: RGBA,
    /// rows top to bottom. A panel that is off or asleep is dark, whatever
    /// its memory holds.
    fn render(&mut self) -> Option<&[u8]> {
        let level = if self.lit() { self.level() } else { 0 };
        let bgr = self.madctl & BGR != 0;
        let output = (bgr, self.inverted, level);
        if output != self.shown {
            self.shown = output;
            self.dirty = Some((0, HEIGHT - 1));
        }
        let (first, last) = self.dirty.take()?;
        let count = last - first + 1;
        self.out.clear();
        self.out.reserve(HEADER + count * WIDTH * 4);
        for v in [first, count, WIDTH, HEIGHT] {
            self.out.extend_from_slice(&(v as u16).to_le_bytes());
        }
        let rows = &self.fb[first * WIDTH * 4..(last + 1) * WIDTH * 4];
        if level == 0 {
            self.out.extend(rows.chunks_exact(4).flat_map(|_| [0, 0, 0, 0xFF]));
        } else {
            self.out.extend_from_slice(rows);
            if bgr || self.inverted || level != 255 {
                // WRDISBV §7.5.38: nonzero DBV gives (DBV + 1) / 256.
                let gain = u16::from(level) + 1;
                let mask = if self.inverted { 255 } else { 0 };
                for p in self.out[HEADER..].chunks_exact_mut(4) {
                    if bgr {
                        p.swap(0, 2);
                    }
                    for c in &mut p[..3] {
                        *c = ((u16::from(*c ^ mask) * gain + 128) >> 8) as u8;
                    }
                }
            }
        }
        Some(&self.out)
    }
}

impl Co5300 {
    fn level(&self) -> u8 {
        if self.bctrl { self.brightness } else { 255 }
    }

    fn lit(&self) -> bool {
        self.on && !self.asleep
    }

    /// Chip select is high: the frame's command takes its parameters and
    /// is over, and a pixel cut in two is dropped.
    fn end_frame(&mut self) {
        self.head.clear();
        self.finish();
        self.cmd = None;
        self.part.clear();
    }

    /// A command opens: the one before it takes its parameters.
    fn command(&mut self, c: u8) {
        self.finish();
        self.cmd = Some(c);
        match c {
            SWRESET => {
                let pins = (self.cs, self.sck, self.data, self.te);
                *self = Self::default();
                (self.cs, self.sck, self.data, self.te) = pins;
            }
            SLPIN => self.asleep = true,
            SLPOUT => self.asleep = false,
            INVOFF => self.inverted = false,
            INVON => self.inverted = true,
            DISPOFF => self.on = false,
            DISPON => self.on = true,
            TEOFF => self.te_on = false,
            TEON => self.te_on = true,
            RAMWR => {
                (self.x, self.y) = (self.cols.0, self.rows.0);
                self.part.clear();
            }
            _ => {}
        }
    }

    /// Bytes after the opcode word: pixels of a memory write, else the
    /// command's parameters.
    fn data(&mut self, tx: &[u8]) {
        match self.cmd {
            Some(RAMWR | RAMWRC) => self.pixels(tx),
            // No command here takes more than four parameter bytes.
            Some(_) => self.args.extend(tx.iter().take(4usize.saturating_sub(self.args.len()))),
            None => {}
        }
    }

    /// The command under way is over: apply its parameters.
    fn finish(&mut self) {
        let a = std::mem::take(&mut self.args);
        let span = |a: &[u8]| (usize::from(a[0]) << 8 | usize::from(a[1]), usize::from(a[2]) << 8 | usize::from(a[3]));
        match (self.cmd, a.len()) {
            (Some(CASET), 4) => self.cols = span(&a),
            (Some(RASET), 4) => self.rows = span(&a),
            (Some(MADCTL), 1..) => self.madctl = a[0],
            (Some(WRCTRLD), 1..) => self.bctrl = a[0] & BCTRL != 0,
            (Some(COLMOD), 1..) => self.bpp = if a[0] & 7 == 5 { 2 } else { 3 },
            (Some(WRDISBV), 1..) => self.brightness = a[0],
            _ => {}
        }
    }

    fn pixels(&mut self, tx: &[u8]) {
        let bpp = self.bpp;
        let mut tx = tx;
        // A pixel a transfer cut in two.
        if !self.part.is_empty() {
            let take = (bpp - self.part.len()).min(tx.len());
            self.part.extend_from_slice(&tx[..take]);
            tx = &tx[take..];
            if self.part.len() < bpp {
                return;
            }
            let p = std::mem::take(&mut self.part);
            self.pixel(&p);
        }
        let whole = tx.len() / bpp * bpp;
        for p in tx[..whole].chunks_exact(bpp) {
            self.pixel(p);
        }
        self.part.extend_from_slice(&tx[whole..]);
    }

    /// One pixel into the window, which wraps to its first row when full.
    fn pixel(&mut self, p: &[u8]) {
        let rgb = match *p {
            [hi, lo] => {
                let v = u16::from(hi) << 8 | u16::from(lo);
                let (r, g, b) = ((v >> 11) as u8, (v >> 5 & 0x3F) as u8, (v & 0x1F) as u8);
                [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
            }
            [r, g, b] => [r, g, b],
            _ => return,
        };
        // MADCTL D5 is unnamed in §7.5.29. On ESP-Mosaico it exchanges
        // axes before MX/MY. Keep the window cursor in the caller's coordinates.
        let (mut x, mut y) = if self.madctl & MV != 0 { (self.y, self.x) } else { (self.x, self.y) };
        if x < WIDTH && y < HEIGHT {
            if self.madctl & MX != 0 {
                x = WIDTH - 1 - x;
            }
            if self.madctl & MY != 0 {
                y = HEIGHT - 1 - y;
            }
            let at = (y * WIDTH + x) * 4;
            if self.fb[at..at + 3] != rgb {
                self.fb[at..at + 3].copy_from_slice(&rgb);
                let (first, last) = self.dirty.unwrap_or((y, y));
                self.dirty = Some((first.min(y), last.max(y)));
            }
        }
        self.x += 1;
        if self.x > self.cols.1 {
            self.x = self.cols.0;
            self.y = if self.y >= self.rows.1 { self.rows.0 } else { self.y + 1 };
        }
    }
}

// A whole picture with its header, which is also more than any one transfer
// of pixels the driver sends.
esp_part::export_part!(Co5300, buffer = 1048576);

// The device runs on the host too, so `cargo test` checks it without an
// emulator.
#[cfg(test)]
mod tests {
    use super::*;

    fn panel() -> Co5300 {
        let mut p = Co5300::default();
        let pins = [(CS, 50), (SCK, 42), (D0, 36), (D1, 51), (D2, 35), (D3, 9), (TE, 43)];
        let pins = pins.iter().map(|(n, p)| (n.to_string(), *p)).collect();
        p.configure(&PartConfig { pins, ..Default::default() });
        p
    }

    fn transfer(p: &mut Co5300, tx: &[u8], keep: bool) {
        let spi = SpiTransfer { tx: tx.to_vec(), cs_keep_active: keep, ..Default::default() };
        let request = BusRequest { op: Some(bus_request::Op::Spi(spi)), ..Default::default() };
        assert!(p.on_bus(&request).is_none(), "a write needs no answer");
    }

    /// A command with its parameters, as the driver sends one.
    fn command(p: &mut Co5300, c: u8, args: &[u8]) {
        let mut tx = vec![OP_WRITE, 0, c, 0];
        tx.extend_from_slice(args);
        transfer(p, &tx, false);
    }

    /// A window and its pixels: the opcode word alone, then the pixels in
    /// two transfers, the first cut inside a pixel.
    fn fill(p: &mut Co5300, (x0, x1): (u16, u16), (y0, y1): (u16, u16), pixel: [u8; 2]) {
        let span = |a: u16, b: u16| [a.to_be_bytes(), b.to_be_bytes()].concat();
        command(p, CASET, &span(x0, x1));
        command(p, RASET, &span(y0, y1));
        let n = usize::from(x1 - x0 + 1) * usize::from(y1 - y0 + 1);
        let pixels = pixel.repeat(n);
        transfer(p, &[OP_WRITE_QUAD, 0, RAMWR, 0], true);
        let cut = pixels.len().min(3);
        transfer(p, &pixels[..cut], true);
        transfer(p, &pixels[cut..], false);
    }

    fn rendered(p: &mut Co5300) -> (usize, usize, Vec<u8>) {
        let out = p.render().expect("something changed").to_vec();
        let word = |i: usize| usize::from(u16::from_le_bytes([out[i], out[i + 1]]));
        assert_eq!((word(4), word(6)), (WIDTH, HEIGHT));
        (word(0), word(2), out[HEADER..].to_vec())
    }

    #[test]
    fn it_claims_its_chip_select_and_drives_te() {
        let claims = panel().claims();
        assert!(matches!(&claims[0].what, Some(claim::What::Spi(s)) if s.cs_pin == Some(50) && s.hd_pin == Some(9)));
        assert_eq!(claims[1], drives(1 << 43));
    }

    #[test]
    fn a_window_of_pixels_lands_and_only_its_rows_are_handed_out() {
        let mut p = panel();
        command(&mut p, SLPOUT, &[]);
        command(&mut p, DISPON, &[]);
        let (first, rows, _) = rendered(&mut p);
        assert_eq!((first, rows), (0, HEIGHT), "the first picture is the whole dark panel");

        fill(&mut p, (10, 11), (100, 101), [0xF8, 0x00]);
        let (first, rows, px) = rendered(&mut p);
        assert_eq!((first, rows), (100, 2));
        assert_eq!(px[10 * 4..12 * 4], [0xFF, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF], "red, both pixels of the row");
        assert_eq!(px[9 * 4..10 * 4], [0, 0, 0, 0xFF], "and nothing beside the window");
        assert!(p.render().is_none(), "nothing new, nothing handed out");
    }

    #[test]
    fn madctl_maps_a_split_window_and_its_continuation_to_physical_rows() {
        // Physical positions of red, green, blue in a 2 x 3 window at (140, 80).
        for (mode, red, green, blue) in [
            (0x00, (140, 80), (141, 80), (140, 81)),
            (0x20, (80, 140), (80, 141), (81, 140)),
            (0x40, (339, 80), (338, 80), (339, 81)),
            (0x60, (399, 140), (399, 141), (398, 140)),
            (0x80, (140, 399), (141, 399), (140, 398)),
            (0xA0, (80, 339), (80, 338), (81, 339)),
            (0xC0, (339, 399), (338, 399), (339, 398)),
            (0xE0, (399, 339), (399, 338), (398, 339)),
        ] {
            let mut p = panel();
            command(&mut p, SLPOUT, &[]);
            command(&mut p, DISPON, &[]);
            p.render();
            command(&mut p, MADCTL, &[mode]);
            assert!(p.render().is_none());
            command(&mut p, CASET, &[0, 140, 0, 141]);
            command(&mut p, RASET, &[0, 80, 0, 82]);
            transfer(&mut p, &[OP_WRITE_QUAD, 0, RAMWR, 0, 0xF8], true);
            transfer(&mut p, &[0, 7, 0xE0], false);
            transfer(&mut p, &[OP_WRITE_QUAD, 0, RAMWRC, 0, 0, 31], false);
            let (first, rows, px) = rendered(&mut p);
            assert_eq!((first, rows), (red.1.min(green.1).min(blue.1), 2));
            for (channel, (x, y)) in [red, green, blue].into_iter().enumerate() {
                let at = ((y - first) * WIDTH + x) * 4;
                let mut expected = [0, 0, 0, 255];
                expected[channel] = 255;
                assert_eq!(px[at..at + 4], expected, "MADCTL {mode:02x}");
            }
        }
    }

    #[test]
    fn changing_direction_preserves_ram_but_bgr_recolours_old_and_new_pixels() {
        let mut p = panel();
        command(&mut p, SLPOUT, &[]);
        command(&mut p, DISPON, &[]);
        fill(&mut p, (0, 0), (0, 0), [0xF8, 0]);
        p.render();
        command(&mut p, MADCTL, &[0xE0]);
        assert!(p.render().is_none());
        fill(&mut p, (480, 480), (0, 0), [0, 31]);
        assert!(p.render().is_none());
        command(&mut p, MADCTL, &[0xE8]);
        let (first, count, px) = rendered(&mut p);
        assert_eq!((first, count), (0, HEIGHT));
        assert_eq!(px[..4], [0, 0, 255, 255]);
        fill(&mut p, (0, 0), (0, 0), [0, 31]);
        let (first, count, px) = rendered(&mut p);
        assert_eq!((first, count), (479, 1));
        assert_eq!(px[479 * 4..], [255, 0, 0, 255]);
        command(&mut p, MADCTL, &[0]);
        let (_, _, px) = rendered(&mut p);
        assert_eq!(px[..4], [255, 0, 0, 255]);
        assert_eq!(px[px.len() - 4..], [0, 0, 255, 255]);
    }

    #[test]
    fn a_panel_that_is_off_is_dark_and_lights_with_what_it_holds() {
        let mut p = panel();
        fill(&mut p, (0, 0), (0, 0), [0xFF, 0xFF]);
        let (_, _, px) = rendered(&mut p);
        assert_eq!(px[..4], [0, 0, 0, 0xFF], "asleep: dark");
        command(&mut p, SLPOUT, &[]);
        command(&mut p, DISPON, &[]);
        let (first, rows, px) = rendered(&mut p);
        assert_eq!((first, rows, &px[..4]), (0, HEIGHT, &[0xFF, 0xFF, 0xFF, 0xFF][..]));
    }

    #[test]
    fn rgb888_pixels_take_three_bytes_after_colmod() {
        let mut p = panel();
        command(&mut p, SLPOUT, &[]);
        command(&mut p, DISPON, &[]);
        command(&mut p, COLMOD, &[0x77]);
        command(&mut p, CASET, &[0, 0, 0, 0]);
        command(&mut p, RASET, &[0, 5, 0, 5]);
        transfer(&mut p, &[OP_WRITE_QUAD, 0, RAMWR, 0, 1, 2, 3], false);
        let (first, _, px) = rendered(&mut p);
        // The first picture is the whole panel; row 5 is where the pixel is.
        assert_eq!((first, &px[5 * WIDTH * 4..5 * WIDTH * 4 + 4]), (0, &[1, 2, 3, 0xFF][..]));
    }

    #[test]
    fn te_pulses_a_run_ahead_once_it_is_turned_on() {
        let mut p = panel();
        command(&mut p, SLPOUT, &[]);
        assert!(p.poll(1_000).is_none(), "off until TEON");
        command(&mut p, TEON, &[0]);
        let first = p.poll(1_000).expect("a run of pulses");
        assert_eq!(first.sim_time_ns, 1_000);
        assert!(p.poll(2_000).is_none(), "the run is still ahead");
        let early = 1_000 + TE_RUN as u64 * u64::from(FRAME_NS) - TE_LEAD_NS;
        assert!(p.poll(early).is_some() && p.poll(early).is_none(), "one run, asked twice at one time");
        let mut p = panel();
        command(&mut p, SLPOUT, &[]);
        command(&mut p, TEON, &[0]);
        p.poll(1_000);
        let run = TE_RUN as u64 * u64::from(FRAME_NS);
        let next = p.poll(1_000 + run - TE_LEAD_NS).expect("the next run");
        assert_eq!(next.sim_time_ns, 1_000 + run, "starts where the last ends");
        // After a long pause the run starts now, not in the past.
        assert_eq!(p.poll(10 * run).unwrap().sim_time_ns, 10 * run);
        // A chip reset starts time over: the pulses start over with it.
        assert_eq!(p.poll(5_000).unwrap().sim_time_ns, 5_000);
    }

    #[test]
    fn output_controls_redraw_without_overwriting_ram() {
        let mut p = panel();
        command(&mut p, SLPOUT, &[]);
        command(&mut p, DISPON, &[]);
        fill(&mut p, (0, 0), (0, 0), [0xF8, 0]);
        p.render();
        for (cmd, args, rgb) in [
            (INVON, &[][..], [0, 255, 255]),
            (WRDISBV, &[127], [0, 128, 128]),
            (WRDISBV, &[0], [0, 0, 0]),
            (WRCTRLD, &[0], [0, 255, 255]),
            (INVOFF, &[], [255, 0, 0]),
        ] {
            command(&mut p, cmd, args);
            let (first, count, px) = rendered(&mut p);
            assert_eq!((first, count), (0, HEIGHT));
            assert_eq!(px[..4], [rgb[0], rgb[1], rgb[2], 255]);
            command(&mut p, cmd, args);
            assert!(p.render().is_none());
        }
        command(&mut p, WRDISBV, &[31]);
        assert!(p.render().is_none());
        let state = p.state().unwrap();
        assert_eq!(state.get("brightness"), Some("31"));
        assert_eq!(state.get("rendered_brightness"), Some("255"));
        command(&mut p, WRCTRLD, &[0x20]);
        assert_eq!(p.state().unwrap().get("rendered_brightness"), Some("31"));
        assert_eq!(rendered(&mut p).2[..4], [32, 0, 0, 255]);
    }

    #[test]
    fn off_and_sleep_keep_the_picture_and_hide_writes_until_wake() {
        let mut p = panel();
        command(&mut p, SLPOUT, &[]);
        command(&mut p, DISPON, &[]);
        fill(&mut p, (0, 0), (0, 0), [0xF8, 0]);
        p.render();
        for (off, on, col) in [(DISPOFF, DISPON, 1), (SLPIN, SLPOUT, 2)] {
            command(&mut p, off, &[]);
            assert_eq!(rendered(&mut p).2[..4], [0, 0, 0, 255]);
            fill(&mut p, (col, col), (0, 0), [0, 31]);
            assert_eq!(rendered(&mut p).2[..12], [0, 0, 0, 255].repeat(3));
            command(&mut p, on, &[]);
            let (_, count, px) = rendered(&mut p);
            assert_eq!(count, HEIGHT);
            assert_eq!(px[..4], [255, 0, 0, 255]);
            let i = usize::from(col) * 4;
            assert_eq!(px[i..i + 4], [0, 0, 255, 255]);
        }
    }

    #[test]
    fn brightness_and_state_follow_the_commands() {
        let mut p = panel();
        command(&mut p, WRDISBV, &[204]);
        command(&mut p, SLPOUT, &[]);
        let state = p.state().unwrap();
        assert_eq!((state.get("brightness"), state.get("on")), (Some("204"), Some("false")));
    }

    #[test]
    fn a_chip_reset_inside_a_frame_ends_the_frame() {
        let mut p = panel();
        p.poll(5_000_000);
        transfer(&mut p, &[OP_WRITE_QUAD, 0, RAMWR, 0, 0xFF], true);
        // Emulated time starts over: the firmware's first command is one.
        p.poll(1_000);
        command(&mut p, SLPOUT, &[]);
        command(&mut p, DISPON, &[]);
        assert!(p.lit());
    }

    #[test]
    fn te_rests_low_after_a_run() {
        let mut p = panel();
        command(&mut p, SLPOUT, &[]);
        command(&mut p, TEON, &[0]);
        match p.poll(1_000).and_then(|m| m.payload) {
            Some(esp_part::Payload::PulseDrive(w)) => {
                assert!(w.first_level && w.widths_ns.len() % 2 == 1, "ends after a high time");
            }
            other => panic!("expected a PulseDrive, got {other:?}"),
        }
    }

    #[test]
    fn its_te_on_a_net_claims_no_pad() {
        let mut p = Co5300::default();
        let pins = [(CS, 50), (SCK, 42), (D0, 36), (D1, 51), (D2, 35), (D3, 9), (TE, 64)];
        p.configure(&PartConfig { pins: pins.iter().map(|(n, p)| (n.to_string(), *p)).collect(), ..Default::default() });
        assert!(p.claims().iter().all(|c| !matches!(c.what, Some(claim::What::Gpio(_)))));
    }
}
