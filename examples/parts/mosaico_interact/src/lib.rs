//! The interaction module of an ESP-Mosaico, written as a virtual part
//! somebody uses.
//!
//! A Mosaico finds what is plugged into a slot by its identity EEPROM: 134
//! bytes at I2C address 0x50 (left slot) or 0x51 (right), which name the
//! board and carry three checksums. This part is that EEPROM, saying
//! "interaction module", and the module's two keys, its motion sensor and
//! its light sensor. README.md lists what it leaves out.

use esp_part::prelude::*;

const SCL: &str = "SCL";
const SDA: &str = "SDA";
/// The two keys: touch pads the firmware also reads as keys to ground.
const KEY_L: &str = "KEY_L";
const KEY_R: &str = "KEY_R";
/// The motion sensor's output, high while it sees motion.
const PIR: &str = "PIR";
/// The light sensor's output, a voltage.
const LDR: &str = "LDR";

/// The left slot's address. The board gives 0x51 for the right slot.
const DEFAULT_ADDR: u32 = 0x50;

/// The identity image (`mosaico_module_mgr.h`): the descriptor, the
/// manufacturing block and the parameter block, each followed by its CRC.
const IMAGE_LEN: usize = 0x86;
const DESC_CRC: usize = 0x34;
const MFG: usize = 0x36;
const MFG_CRC: usize = 0x3E;
const PARAM: usize = 0x40;
const PARAM_CRC: usize = 0x84;

const MAGIC: &[u8] = b"ESP";
const BOARD_TYPE_AT: usize = 0x03;
const BOARD_TYPE_INTERACT: u8 = 0x16;
const BOARD_NAME: &[u8] = b"Mosaico Interact";
/// The name of a module `params["type"]` or `set:type` puts in the slot.
const OTHER_NAME: &[u8] = b"Mosaico Module";
const HW_VERSION: u16 = 0x0100;

const RAIL_MV: u32 = 3300;

/// The checksum the module manager computes: CRC-16 with the reflected
/// polynomial 0xA001, starting from 0xFFFF.
fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0xFFFF, |crc, byte| {
        (0..8).fold(crc ^ u16::from(*byte), |crc, _| if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 })
    })
}

/// A blank EEPROM with the identity image of a `board_type` module at its
/// start.
fn identity(board_type: u8) -> [u8; 256] {
    let mut rom = [0xFF; 256];
    let image = &mut rom[..IMAGE_LEN];
    image.fill(0);
    image[..3].copy_from_slice(MAGIC);
    image[BOARD_TYPE_AT] = board_type;
    image[0x04..0x06].copy_from_slice(&1u16.to_le_bytes()); // board id
    image[0x06..0x08].copy_from_slice(&HW_VERSION.to_le_bytes());
    image[0x10..0x14].copy_from_slice(&1u32.to_le_bytes()); // serial number
    let name = if board_type == BOARD_TYPE_INTERACT { BOARD_NAME } else { OTHER_NAME };
    image[0x14..][..name.len()].copy_from_slice(name);
    for (from, crc_at) in [(0, DESC_CRC), (MFG, MFG_CRC), (PARAM, PARAM_CRC)] {
        let crc = crc16(&image[from..crc_at]);
        image[crc_at..][..2].copy_from_slice(&crc.to_le_bytes());
    }
    rom
}

struct Interact {
    scl: Option<u32>,
    sda: Option<u32>,
    addr: u32,
    rom: [u8; 256],
    /// The memory address the next read starts at.
    ptr: u8,
    /// A key with its pin, whether it is held, and what the emulator was
    /// last told; then the motion sensor the same way.
    keys: [Line; 2],
    pir: Line,
    ldr: Option<u32>,
    /// The light on the sensor, 0 to 100 percent, and the voltage last sent.
    light: u32,
    light_sent: Option<u32>,
}

#[derive(Default)]
struct Line {
    pin: Option<u32>,
    active: bool,
    reported: bool,
}

impl Line {
    /// The line's new state, once, when it changed.
    fn changed(&mut self) -> Option<(u32, bool)> {
        let pin = self.pin?;
        (self.active != self.reported).then(|| {
            self.reported = self.active;
            (pin, self.active)
        })
    }
}

impl Default for Interact {
    fn default() -> Self {
        Self {
            scl: None,
            sda: None,
            addr: DEFAULT_ADDR,
            rom: identity(BOARD_TYPE_INTERACT),
            ptr: 0,
            keys: Default::default(),
            // The sensor drives its output: low from the start, not floating.
            pir: Line { reported: true, ..Line::default() },
            ldr: None,
            light: 50,
            light_sent: None,
        }
    }
}

impl Device for Interact {
    const NAME: &'static str = "mosaico_interact";
    const ON_BUS: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        let pin = |name: &str| config.pins.get(name).copied();
        self.scl = pin(SCL);
        self.sda = pin(SDA);
        self.addr = if config.addr == 0 { DEFAULT_ADDR } else { config.addr };
        self.keys[0].pin = pin(KEY_L);
        self.keys[1].pin = pin(KEY_R);
        self.pir.pin = pin(PIR);
        self.ldr = pin(LDR);
        if let Some(raw) = config.params.get("type") {
            let trimmed = raw.trim();
            let parsed = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
                .map_or_else(|| trimmed.parse::<u8>(), |hex| u8::from_str_radix(hex, 16));
            if let Ok(board_type @ 1..=255) = parsed {
                self.rom = identity(board_type);
            }
        }
    }

    fn claims(&self) -> Vec<Claim> {
        let i2c = I2cClaim { addr: self.addr, scl_pin: self.scl, sda_pin: self.sda };
        let mut claims = vec![Claim { what: Some(claim::What::I2c(i2c)) }];
        claims.extend(self.keys.iter().chain([&self.pir]).filter_map(|l| l.pin).filter_map(drives_pin));
        claims.extend(self.ldr.map(analog));
        claims
    }

    /// A 24C02: a write's first byte is the memory address, the rest is
    /// stored from there, and a read goes on from the address.
    fn on_bus(&mut self, request: &BusRequest) -> Option<BusReply> {
        let (correlation_id, op) = (request.correlation_id, BusOp::I2c as i32);
        let mut reply = BusReply { correlation_id, op, ..Default::default() };
        let Some(bus_request::Op::I2c(i2c)) = &request.op else { return Some(reply) };
        if i2c.addr != self.addr {
            return Some(reply);
        }
        if let [address, data @ ..] = &i2c.write[..] {
            self.ptr = *address;
            for byte in data {
                self.rom[usize::from(self.ptr)] = *byte;
                self.ptr = self.ptr.wrapping_add(1);
            }
        }
        reply.ack = true;
        reply.data = (0..i2c.read_len).map(|i| self.rom[usize::from(self.ptr.wrapping_add(i as u8))]).collect();
        self.ptr = self.ptr.wrapping_add(i2c.read_len as u8);
        Some(reply)
    }

    /// `press:l`, `release:l` and the same with `r` for the keys,
    /// `motion:on` / `motion:off`, `set:light=<percent>`, and
    /// `set:type=<number>` for another module's identity.
    fn on_input(&mut self, name: &str) {
        match set_value(name) {
            Some(("light", value)) => {
                self.light = value.round().clamp(0.0, 100.0) as u32;
                return;
            }
            // Another module in the slot: what the firmware finds at its
            // next read of the EEPROM, usually its next start.
            Some(("type", value)) if (1.0..=255.0).contains(&value) => {
                self.rom = identity(value as u8);
                return;
            }
            _ => {}
        }
        let Some((what, which)) = name.split_once(':') else { return };
        let key = match which {
            "l" => 0,
            "r" => 1,
            _ => usize::MAX,
        };
        match (what, which) {
            ("press" | "release", _) if key < 2 => self.keys[key].active = what == "press",
            ("motion", "on" | "off") => self.pir.active = which == "on",
            _ => {} // Not an interaction this part has.
        }
    }

    /// One change a call: a held key pulls its pad low, motion takes the
    /// sensor's output high, and the light sensor holds its voltage.
    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        if let Some((pin, held)) = self.keys.iter_mut().find_map(Line::changed) {
            return Some(drive(pin, !held, now_ns));
        }
        if let Some((pin, motion)) = self.pir.changed() {
            return Some(drive(pin, motion, now_ns));
        }
        let mv = RAIL_MV * self.light / 100;
        if self.light_sent == Some(mv) {
            return None;
        }
        self.light_sent = Some(mv);
        Some(hold(self.ldr?, mv, now_ns))
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("key_l", self.keys[0].active)
                .set("key_r", self.keys[1].active)
                .set("motion", self.pir.active)
                .set("light", self.light)
                .set("type", u32::from(self.rom[BOARD_TYPE_AT])),
        )
    }
}

// The module manager reads the whole image, 134 bytes, in one transfer.
esp_part::export_part!(Interact, buffer = 512);

#[cfg(test)]
mod tests {
    use super::*;
    use esp_part::Payload;

    fn module() -> Interact {
        let mut m = Interact::default();
        let pins = [(SCL, 1), (SDA, 0), (KEY_L, 13), (KEY_R, 12), (PIR, 4), (LDR, 53)];
        let pins = pins.iter().map(|(n, p)| (n.to_string(), *p)).collect();
        m.configure(&PartConfig { pins, ..Default::default() });
        m
    }

    fn read(m: &mut Interact, write: &[u8], read_len: u32) -> Vec<u8> {
        let i2c = I2cTransaction { addr: DEFAULT_ADDR, write: write.to_vec(), read_len, ..Default::default() };
        let reply = m.on_bus(&BusRequest { op: Some(bus_request::Op::I2c(i2c)), ..Default::default() }).unwrap();
        assert!(reply.ack);
        reply.data
    }

    fn gpio(msg: Option<EmulatorMessage>) -> (u32, bool) {
        match msg.and_then(|m| m.payload) {
            Some(Payload::GpioDrive(d)) => (d.pin, d.level),
            other => panic!("expected a GpioDrive, got {other:?}"),
        }
    }

    #[test]
    fn the_checksum_is_modbus_crc16() {
        assert_eq!(crc16(b"123456789"), 0x4B37);
    }

    #[test]
    fn the_image_passes_the_module_managers_checks() {
        let mut m = module();
        let raw = read(&mut m, &[0], IMAGE_LEN as u32);
        let le16 = |at: usize| u16::from_le_bytes([raw[at], raw[at + 1]]);
        assert_eq!(&raw[..3], b"ESP");
        assert_eq!(raw[3], BOARD_TYPE_INTERACT);
        assert_eq!(le16(DESC_CRC), crc16(&raw[..DESC_CRC]));
        assert_eq!(le16(MFG_CRC), crc16(&raw[MFG..MFG_CRC]));
        assert_eq!(le16(PARAM_CRC), crc16(&raw[PARAM..PARAM_CRC]));
        assert!(le16(0x42) <= 64, "the parameter length fits its block");
    }

    #[test]
    fn another_module_type_is_a_valid_image_too() {
        let mut m = module();
        m.on_input("set:type=7");
        let raw = read(&mut m, &[0], IMAGE_LEN as u32);
        assert_eq!(raw[3], 7, "a camera module");
        assert_eq!(u16::from_le_bytes([raw[DESC_CRC], raw[DESC_CRC + 1]]), crc16(&raw[..DESC_CRC]));
        m.on_input("set:type=0");
        assert_eq!(read(&mut m, &[3], 1), [7], "no module has type 0");
        assert_eq!(m.state().unwrap().get("type"), Some("7"));
    }

    #[test]
    fn board_type_can_be_configured_through_params() {
        let mut m = Interact::default();
        let params = [("type".to_string(), "7".to_string())].into();
        m.configure(&PartConfig { params, ..Default::default() });
        let raw = read(&mut m, &[0], IMAGE_LEN as u32);
        assert_eq!(raw[3], 7, "camera module set before registration");
        assert_eq!(u16::from_le_bytes([raw[DESC_CRC], raw[DESC_CRC + 1]]), crc16(&raw[..DESC_CRC]));
        assert_eq!(m.state().unwrap().get("type"), Some("7"));

        for (raw_val, want, label) in [
            ("0x11", 0x11, "hex board type"),
            ("0X11", 0x11, "uppercase hex board type"),
            (" 7 ", 7, "whitespace-padded board type"),
            ("0", BOARD_TYPE_INTERACT, "type 0 is ignored"),
            ("256", BOARD_TYPE_INTERACT, "overflow decimal is ignored"),
            ("0x100", BOARD_TYPE_INTERACT, "overflow hex is ignored"),
            ("camera", BOARD_TYPE_INTERACT, "non-numeric type is ignored"),
            ("", BOARD_TYPE_INTERACT, "empty type is ignored"),
        ] {
            let mut part = Interact::default();
            let params = [("type".to_string(), raw_val.to_string())].into();
            part.configure(&PartConfig { params, ..Default::default() });
            assert_eq!(read(&mut part, &[3], 1), [want], "{label}");
        }
    }

    #[test]
    fn it_answers_a_probe_and_only_at_its_address() {
        let mut m = module();
        assert!(read(&mut m, &[], 0).is_empty());
        let i2c = I2cTransaction { addr: 0x51, write: vec![0], read_len: 1, ..Default::default() };
        let reply = m.on_bus(&BusRequest { op: Some(bus_request::Op::I2c(i2c)), ..Default::default() }).unwrap();
        assert!(!reply.ack);
    }

    #[test]
    fn a_write_is_stored_and_a_read_goes_on_from_the_address() {
        let mut m = module();
        read(&mut m, &[0xF0, 0xAA, 0xBB], 0);
        assert_eq!(read(&mut m, &[0xF0], 1), [0xAA]);
        assert_eq!(read(&mut m, &[], 2), [0xBB, 0xFF]);
    }

    #[test]
    fn keys_pull_low_and_motion_drives_high_one_change_a_poll() {
        let mut m = module();
        // The motion output at rest and the light sensor's first voltage,
        // then nothing to say.
        assert_eq!(gpio(m.poll(0)), (4, false));
        assert!(matches!(m.poll(0).and_then(|e| e.payload), Some(Payload::AnalogDrive(_))));
        assert!(m.poll(1).is_none());
        m.on_input("press:l");
        m.on_input("press:r");
        m.on_input("motion:on");
        assert_eq!(gpio(m.poll(2)), (13, false));
        assert_eq!(gpio(m.poll(2)), (12, false));
        assert_eq!(gpio(m.poll(2)), (4, true));
        assert!(m.poll(3).is_none());
        m.on_input("release:r");
        assert_eq!(gpio(m.poll(4)), (12, true));
        assert_eq!(m.state().unwrap().get("key_l"), Some("true"));
    }

    #[test]
    fn an_unwired_module_is_only_its_eeprom() {
        let mut m = Interact::default();
        m.configure(&PartConfig::default());
        m.on_input("press:l");
        m.on_input("set:light=90");
        assert!(m.poll(0).is_none());
        assert_eq!(m.claims().len(), 1);
    }

    #[test]
    fn its_keys_and_pir_on_nets_claim_no_pad_and_drive_them() {
        let mut m = Interact::default();
        let pins = [(SCL, 1), (SDA, 0), (KEY_L, 64), (KEY_R, 65), (PIR, 66), (LDR, 53)];
        m.configure(&PartConfig { pins: pins.iter().map(|(n, p)| (n.to_string(), *p)).collect(), ..Default::default() });
        assert!(m.claims().iter().all(|c| !matches!(c.what, Some(claim::What::Gpio(_)))));
        m.on_input("press:l");
        let msg = m.poll(0).expect("the key goes down");
        assert!(matches!(msg.payload, Some(Payload::GpioDrive(GpioDrive { pin: 64, .. }))), "{msg:?}");
    }
}
