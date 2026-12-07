//! A SmartSens SC101IOT camera sensor on a DVP bus, written as a virtual
//! part. It is the sensor of an ESP-Mosaico's camera module.
//!
//! The firmware talks to it the way `esp_cam_sensor`'s SC101IOT driver does:
//! over SCCB (I2C at 0x68, 8-bit registers in pages chosen by register
//! 0xF0), reading its chip ID, programming the output window and the YUV422
//! byte order, and taking it out of sleep. While it is awake and the chip's
//! camera receiver captures, the part sends a frame a period of that window
//! in that order: the last picture it was shown in that mode, else eight
//! colour bars. README.md lists what it leaves out.
//!
//! `Sc101iot` is the device and knows nothing about WebAssembly; the
//! `export_part!` line at the end makes it a part.

use esp_part::camera::{fourcc, Mode, Sensor};
use esp_part::prelude::*;

/// The sensor's address on SCCB.
const DEFAULT_ADDR: u32 = 0x68;

/// Register 0xF0 of every page chooses the page the others are in, so a
/// register's full address is the page and then the register.
const PAGE_SEL: u8 = 0xF0;

/// The chip ID, 0xDA4A.
const ID: [(u16, u8); 2] = [(0x31F7, 0xDA), (0x31F8, 0x4A)];
/// Bit 0 set: the sensor is awake and sends frames.
const SLEEP_MODE: u16 = 0x3100;
/// Bit 0 written as 1 resets every register.
const SOFT_RESET: u16 = 0x3103;

/// The sensor's pixel array.
const ARRAY: (u32, u32) = (1280, 720);

/// The output window, in pixels of that array: the low bytes of
/// where it starts and ends, then both high nibbles (end in bits 7:4).
const WIN_X_START: u16 = 0x0170;
const WIN_X_END: u16 = 0x0171;
const WIN_X_HIGH: u16 = 0x0172;
const WIN_Y_START: u16 = 0x0173;
const WIN_Y_END: u16 = 0x0174;
const WIN_Y_HIGH: u16 = 0x0175;
/// The YUV422 byte order: bit 1 set is UYVY, clear is YUYV.
const YUV_ORDER: u16 = 0x0179;
const YUV_ORDER_UYVY: u8 = 0x02;

/// The frame rate of the driver's default modes: the clock and timing
/// registers are not modelled.
const DEFAULT_FPS: f64 = 15.0;

/// The board's names for the sensor's 8-bit data bus.
const DATA: [&str; 8] = ["D0", "D1", "D2", "D3", "D4", "D5", "D6", "D7"];

struct Sc101iot {
    pclk: Option<u32>,
    vsync: Option<u32>,
    href: Option<u32>,
    xclk: Option<u32>,
    data: [Option<u32>; 8],
    sioc: Option<u32>,
    siod: Option<u32>,
    addr: u32,
    /// The page register 0xF0 chose, and every page's registers as written.
    page: u8,
    regs: Vec<u8>,
    /// The register an SCCB read starts at.
    pointer: u8,
    /// Its frames, rate and bars.
    camera: Sensor,
}

impl Default for Sc101iot {
    fn default() -> Self {
        Self {
            pclk: None,
            vsync: None,
            href: None,
            xclk: None,
            data: [None; 8],
            sioc: None,
            siod: None,
            addr: DEFAULT_ADDR,
            page: 0,
            regs: vec![0; 1 << 16],
            pointer: 0,
            camera: Sensor::default(),
        }
    }
}

impl Sc101iot {
    fn reg(&self, at: u16) -> u8 {
        self.regs[usize::from(at)]
    }

    /// The output the firmware programmed: `None` while the sensor sleeps
    /// or has no window.
    fn mode(&self) -> Option<Mode> {
        if self.reg(SLEEP_MODE) & 1 == 0 {
            return None;
        }
        let span = |start: u16, end: u16, high: u16| {
            let high = u32::from(self.reg(high));
            let start = (high & 0x0F) << 8 | u32::from(self.reg(start));
            let end = (high >> 4) << 8 | u32::from(self.reg(end));
            end.saturating_sub(start)
        };
        let width = span(WIN_X_START, WIN_X_END, WIN_X_HIGH);
        let height = span(WIN_Y_START, WIN_Y_END, WIN_Y_HIGH);
        // A window larger than the array is no output.
        if width == 0 || height == 0 || width > ARRAY.0 || height > ARRAY.1 {
            return None;
        }
        let name = if self.reg(YUV_ORDER) & YUV_ORDER_UYVY != 0 { b"UYVY" } else { b"YUYV" };
        Some(Mode { width, height, fourcc: fourcc(name) })
    }

    /// A register of the page chosen now, as its full address.
    fn at(&self, reg: u8) -> u16 {
        u16::from_be_bytes([self.page, reg])
    }

    fn read(&self, reg: u8) -> u8 {
        if reg == PAGE_SEL {
            return self.page;
        }
        let at = self.at(reg);
        ID.iter().find(|(r, _)| *r == at).map_or(self.reg(at), |(_, v)| *v)
    }

    fn write(&mut self, reg: u8, value: u8) {
        if reg == PAGE_SEL {
            self.page = value;
            return;
        }
        let at = self.at(reg);
        if at == SOFT_RESET && value & 1 != 0 {
            // Every register back to 0, the page too: asleep, no window.
            // The sensor's own power-on values are not modelled.
            self.regs.fill(0);
            self.page = 0;
            return;
        }
        self.regs[usize::from(at)] = value;
    }
}

impl Device for Sc101iot {
    const NAME: &'static str = "sc101iot";
    const ON_BUS: bool = true;
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        let pin = |name: &str| config.pins.get(name).copied();
        self.pclk = pin("PCLK");
        self.vsync = pin("VSYNC");
        self.href = pin("HREF");
        self.xclk = pin("XCLK");
        for (slot, name) in self.data.iter_mut().zip(DATA) {
            *slot = pin(name);
        }
        self.sioc = pin("SIOC");
        self.siod = pin("SIOD");
        self.addr = if config.addr == 0 { DEFAULT_ADDR } else { config.addr };
    }

    /// SCCB's address on the two pins wired to it, and the DVP bus once its
    /// clock, VSYNC and the eight data pins are wired. A board that wired
    /// neither gets a part that claims nothing.
    fn claims(&self) -> Vec<Claim> {
        let mut claims = Vec::new();
        if self.sioc.is_some() || self.siod.is_some() {
            let i2c = I2cClaim { addr: self.addr, scl_pin: self.sioc, sda_pin: self.siod };
            claims.push(Claim { what: Some(claim::What::I2c(i2c)) });
        }
        let data: Option<Vec<u32>> = self.data.iter().copied().collect();
        if let (Some(pclk), Some(vsync), Some(data)) = (self.pclk, self.vsync, data) {
            let data: [u32; 8] = data.try_into().expect("eight data pins");
            claims.push(dvp(pclk, vsync, data, self.href, self.xclk));
        }
        claims
    }

    /// An SCCB transaction: the first byte written is the register, the rest
    /// are stored from it on; a read answers from the register last named.
    fn on_bus(&mut self, request: &BusRequest) -> Option<BusReply> {
        let mut reply = BusReply { correlation_id: request.correlation_id, op: BusOp::I2c as i32, ..Default::default() };
        let Some(bus_request::Op::I2c(i2c)) = &request.op else { return Some(reply) };
        if i2c.addr != self.addr {
            return Some(reply);
        }
        if let Some((&reg, values)) = i2c.write.split_first() {
            self.pointer = reg;
            for &v in values {
                self.write(self.pointer, v);
                self.pointer = self.pointer.wrapping_add(1);
            }
        }
        reply.data = (0..i2c.read_len)
            .map(|_| {
                let v = self.read(self.pointer);
                self.pointer = self.pointer.wrapping_add(1);
                v
            })
            .collect();
        reply.ack = true;
        Some(reply)
    }

    fn on_dvp_format(&mut self, format: &DvpFormat, at_ns: u64) {
        self.camera.format(format.capturing, format.session, at_ns, DEFAULT_FPS);
    }

    /// A frame a period in the mode programmed now: the picture it was
    /// shown for that mode, else the bars.
    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        let mode = self.mode();
        self.camera.poll(now_ns, DEFAULT_FPS, PART_BUFFER, mode)
    }

    /// What to show it: an RGB888 picture of the mode programmed now, at
    /// its rate; nothing larger than its buffer takes.
    fn video_format(&mut self) -> Option<VideoFormat> {
        let mode = self.mode();
        self.camera.video_format(mode, DEFAULT_FPS, PART_BUFFER)
    }

    /// A picture for the mode programmed now, kept and sent as its frames.
    fn video_in(&mut self, picture: &[u8]) -> Result<(), String> {
        let mode = self.mode();
        self.camera.video_in(mode, picture)
    }

    /// `set:fps=<n>`: the frame rate, from 1 to 60 a second.
    fn on_input(&mut self, name: &str) {
        self.camera.on_input(name);
    }

    fn state(&self) -> Option<State> {
        Some(self.camera.state(self.mode(), DEFAULT_FPS))
    }
}

// A picture it is shown comes in whole: RGB888 of the full 1280 x 720.
esp_part::export_part!(Sc101iot, buffer = 3145728, sees);

#[cfg(test)]
mod tests {
    use super::*;
    use esp_part::Payload;

    fn wired() -> Sc101iot {
        let mut sensor = Sc101iot::default();
        let pins = [
            ("D0", 4), ("D1", 5), ("D2", 6), ("D3", 7), ("D4", 8), ("D5", 9), ("D6", 10), ("D7", 11),
            ("PCLK", 12), ("VSYNC", 13), ("HREF", 14), ("XCLK", 15), ("SIOC", 16), ("SIOD", 17),
        ];
        let config = PartConfig { pins: pins.iter().map(|(n, p)| (n.to_string(), *p)).collect(), ..Default::default() };
        sensor.configure(&config);
        sensor
    }

    fn sccb(sensor: &mut Sc101iot, write: &[u8], read_len: u32) -> Vec<u8> {
        let i2c = I2cTransaction { bus: 0, addr: DEFAULT_ADDR, write: write.to_vec(), read_len, continues: false };
        let reply = sensor.on_bus(&BusRequest { correlation_id: 7, op: Some(bus_request::Op::I2c(i2c)) }).unwrap();
        assert!(reply.ack && reply.correlation_id == 7);
        reply.data
    }

    /// What `esp_cam_sensor`'s 640 x 480 UYVY table writes to the window and
    /// the byte order, and its `set_stream(1)`.
    fn program_vga_uyvy(sensor: &mut Sc101iot) {
        let window = [[0x70, 0x40], [0x71, 0xC0], [0x72, 0x31], [0x73, 0x78], [0x74, 0x58], [0x75, 0x20]];
        for w in [[0xF0, 0x01]].iter().chain(&window).chain(&[[0x79, 0x02], [0xF0, 0x31], [0x00, 0x00]]) {
            sccb(sensor, w, 0);
        }
        sccb(sensor, &[0x00, 0x01], 0);
    }

    #[test]
    fn it_claims_sccb_and_the_dvp_bus_it_is_wired_to() {
        let claims = wired().claims();
        assert!(matches!(&claims[0].what, Some(claim::What::I2c(c)) if c.addr == 0x68 && c.scl_pin == Some(16)));
        assert!(matches!(&claims[1].what, Some(claim::What::Dvp(d))
            if d.pclk_pin == 12 && d.vsync_pin == 13 && d.de_pin == Some(14) && d.data_pins == [4, 5, 6, 7, 8, 9, 10, 11]));
        assert!(Sc101iot::default().claims().is_empty(), "unwired, it claims nothing");
    }

    #[test]
    fn the_chip_id_is_in_page_0x31() {
        let mut sensor = wired();
        sccb(&mut sensor, &[0xF0, 0x31], 0);
        assert_eq!(sccb(&mut sensor, &[0xF7], 1), [0xDA]);
        assert_eq!(sccb(&mut sensor, &[0xF8], 1), [0x4A]);
        assert_eq!(sccb(&mut sensor, &[0xF0], 1), [0x31], "the page reads back");
        sccb(&mut sensor, &[0xF0, 0x01], 0);
        assert_eq!(sccb(&mut sensor, &[0xF7], 1), [0x00], "no ID in another page");
    }

    #[test]
    fn the_output_is_the_window_and_order_programmed_once_awake() {
        let mut sensor = wired();
        assert_eq!(sensor.mode(), None, "nothing programmed");
        program_vga_uyvy(&mut sensor);
        assert_eq!(sensor.mode(), Some(Mode { width: 640, height: 480, fourcc: fourcc(b"UYVY") }));
        // The driver's 1280 x 720 YUYV table.
        for w in [[0xF0, 0x01], [0x70, 0x02], [0x71, 0x02], [0x72, 0x50], [0x73, 0x02], [0x74, 0xD2], [0x79, 0x00]] {
            sccb(&mut sensor, &w, 0);
        }
        assert_eq!(sensor.mode(), Some(Mode { width: 1280, height: 720, fourcc: fourcc(b"YUYV") }));
        // A window past the array is no output.
        sccb(&mut sensor, &[0x71, 0xFF, 0xF0], 0);
        assert_eq!(sensor.mode(), None);
        sccb(&mut sensor, &[0x71, 0x02, 0x50], 0);
        // Asleep it sends nothing.
        sccb(&mut sensor, &[0xF0, 0x31], 0);
        sccb(&mut sensor, &[0x00, 0x00], 0);
        assert_eq!(sensor.mode(), None);
        // A soft reset forgets the window too.
        sccb(&mut sensor, &[0x00, 0x01], 0);
        sccb(&mut sensor, &[0x03, 0x01], 0);
        assert_eq!(sensor.mode(), None);
        assert_eq!(sccb(&mut sensor, &[0xF0], 1), [0x00], "back in page 0");
        sccb(&mut sensor, &[0xF0, 0x31], 0);
        assert_eq!(sccb(&mut sensor, &[0xF7], 1), [0xDA], "the ID is not a register it lost");
    }

    #[test]
    fn a_capturing_receiver_gets_the_bars_in_pieces_a_period_apart() {
        let mut sensor = wired();
        program_vga_uyvy(&mut sensor);
        sensor.on_dvp_format(&DvpFormat { capturing: true, session: 1, ..Default::default() }, 1_000);
        let mut frame = Vec::<u8>::new();
        let start = loop {
            match sensor.poll(1_000) {
                Some(EmulatorMessage { sim_time_ns, payload: Some(Payload::CamFrame(f)) }) => {
                    frame.extend(&f.data);
                    if f.end_of_frame {
                        assert_eq!((f.width, f.height, f.fourcc, f.session), (640, 480, fourcc(b"UYVY"), 1));
                        break sim_time_ns;
                    }
                }
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(start, 1_000 + 66_666_666, "a period after the format, at 15 fps");
        assert_eq!(frame.len(), 640 * 480 * 2);
        assert!(sensor.poll(1_000).is_none(), "the next frame is a period off");
        assert_eq!(sensor.state().unwrap().get("frames"), Some("1"));
    }

    #[test]
    fn it_asks_for_a_picture_of_its_window_and_refuses_another_size() {
        let mut sensor = wired();
        assert!(sensor.video_format().is_none(), "asleep, it wants nothing");
        program_vga_uyvy(&mut sensor);
        let f = sensor.video_format().unwrap();
        assert_eq!((f.width, f.height, f.fps), (640, 480, 15));
        assert!(sensor.video_in(&[0; 10]).is_err());
        assert_eq!(sensor.video_in(&vec![0x55; 640 * 480 * 3]), Ok(()));
        assert_eq!(sensor.state().unwrap().get("shown"), Some("614400"), "kept as UYVY");
    }
}
