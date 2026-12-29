//! A BQ27220 battery fuel gauge on I2C, written as a virtual part somebody
//! sets.
//!
//! The firmware reads it as a `bq27220` driver does: one command byte, then
//! the 16-bit value at that command, low byte first. `Control()` at 0x00
//! takes a subcommand whose answer is read from `MACData` at 0x40. A page or
//! a script sets the battery: its charge, voltage, current and temperature.
//! README.md lists what it leaves out.

use esp_part::prelude::*;

const SCL: &str = "SCL";
const SDA: &str = "SDA";

const DEFAULT_ADDR: u32 = 0x55;

/// The standard commands (the data sheet's table 6-1).
const CONTROL: u8 = 0x00;
const TEMPERATURE: u8 = 0x06;
const VOLTAGE: u8 = 0x08;
const BATTERY_STATUS: u8 = 0x0A;
const CURRENT: u8 = 0x0C;
const REMAINING_CAPACITY: u8 = 0x10;
const FULL_CHARGE_CAPACITY: u8 = 0x12;
const STATE_OF_CHARGE: u8 = 0x2C;
const STATE_OF_HEALTH: u8 = 0x2E;
const OPERATION_STATUS: u8 = 0x3A;
const DESIGN_CAPACITY: u8 = 0x3C;
/// The subcommand echo, then its data, its checksum and its length.
const MAC: u8 = 0x3E;
const MAC_DATA: u8 = 0x40;
const MAC_DATA_SUM: u8 = 0x60;
const MAC_DATA_LEN: u8 = 0x61;

/// `Control()` subcommands answered.
const SUB_DEVICE_NUMBER: u16 = 0x0001;
const SUB_FW_VERSION: u16 = 0x0002;
const SUB_HW_VERSION: u16 = 0x0003;
const SUB_SEALED: u16 = 0x0030;
const SUB_ENTER_CFG_UPDATE: u16 = 0x0090;
const SUB_EXIT_CFG_UPDATE_REINIT: u16 = 0x0091;
const SUB_EXIT_CFG_UPDATE: u16 = 0x0092;
const DEVICE_NUMBER: u16 = 0x0220;
const FW_VERSION: u16 = 0x0190;
const HW_VERSION: u16 = 0x00A8;
/// The keys as shipped: two words to unseal, then one word twice for full
/// access.
const UNSEAL_KEYS: [u16; 2] = [0x0414, 0x3672];
const FULL_ACCESS_KEY: u16 = 0xFFFF;
/// The data memory a subcommand in this range selects, 32 bytes a block.
const DATA_MEMORY: std::ops::Range<u16> = 0x9000..0x9400;
const DATA_MEMORY_SIZE: usize = 0x400;

/// `BatteryStatus()`: discharging, battery present, and full.
const STATUS_DSG: u16 = 1 << 0;
const STATUS_BATTPRES: u16 = 1 << 3;
const STATUS_FC: u16 = 1 << 9;
/// `OperationStatus()`: the security mode at bits 1..2, initialisation
/// complete, and CONFIG UPDATE mode.
const OPERATION_INITCOMP: u16 = 1 << 5;
const OPERATION_CFGUPDATE: u16 = 1 << 10;
const SEALED: u16 = 3;
const UNSEALED: u16 = 2;
const FULL_ACCESS: u16 = 1;

const CAPACITY_MAH: u16 = 2000;

struct Bq27220 {
    scl: Option<u32>,
    sda: Option<u32>,
    addr: u32,
    /// The registers, by command.
    regs: [u8; 256],
    /// The command the last write addressed.
    ptr: u8,
    /// The security mode, and the subcommand before this one: a key is two.
    security: u16,
    last_sub: u16,
    cfg_update: bool,
    /// The data memory a driver writes its battery profile to.
    memory: [u8; DATA_MEMORY_SIZE],
    /// The battery, as somebody set it.
    soc: u16,
    millivolts: u16,
    milliamps: i16,
    celsius: f32,
    present: bool,
}

impl Default for Bq27220 {
    fn default() -> Self {
        let mut gauge = Self {
            scl: None,
            sda: None,
            addr: DEFAULT_ADDR,
            regs: [0; 256],
            ptr: 0,
            security: SEALED,
            last_sub: 0,
            cfg_update: false,
            memory: [0; DATA_MEMORY_SIZE],
            soc: 80,
            millivolts: 3900,
            milliamps: 0,
            celsius: 25.0,
            present: true,
        };
        gauge.put(STATE_OF_HEALTH, 100);
        gauge.status();
        gauge.put(DESIGN_CAPACITY, CAPACITY_MAH);
        gauge.put(FULL_CHARGE_CAPACITY, CAPACITY_MAH);
        gauge.measure();
        gauge
    }
}

impl Device for Bq27220 {
    const NAME: &'static str = "bq27220";
    const ON_BUS: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        self.scl = config.pins.get(SCL).copied();
        self.sda = config.pins.get(SDA).copied();
        self.addr = if config.addr == 0 { DEFAULT_ADDR } else { config.addr };
    }

    fn claims(&self) -> Vec<Claim> {
        let i2c = I2cClaim { addr: self.addr, scl_pin: self.scl, sda_pin: self.sda };
        vec![Claim { what: Some(claim::What::I2c(i2c)) }]
    }

    fn on_bus(&mut self, request: &BusRequest) -> Option<BusReply> {
        let (correlation_id, op) = (request.correlation_id, BusOp::I2c as i32);
        let mut reply = BusReply { correlation_id, op, ..Default::default() };
        let Some(bus_request::Op::I2c(i2c)) = &request.op else { return Some(reply) };
        if i2c.addr != self.addr {
            return Some(reply);
        }
        if let [command, data @ ..] = &i2c.write[..] {
            self.ptr = *command;
            match (*command, data) {
                (CONTROL, [lo, hi, ..]) => self.control(u16::from(*hi) << 8 | u16::from(*lo)),
                (MAC, [lo, hi, block @ ..]) => {
                    self.control(u16::from(*hi) << 8 | u16::from(*lo));
                    // A block to write follows its address, staged at `MAC_DATA`.
                    let size = block.len().min(32);
                    self.regs[usize::from(MAC_DATA)..][..size].copy_from_slice(&block[..size]);
                }
                // The subcommand block is the only one a host writes, and
                // writing its length commits it.
                (MAC..=MAC_DATA_LEN, _) => {
                    let end = usize::from(MAC_DATA_LEN) + 1;
                    let size = data.len().min(end - usize::from(*command));
                    self.regs[usize::from(*command)..][..size].copy_from_slice(&data[..size]);
                    if usize::from(*command) + size == end && size > 0 {
                        self.commit();
                    }
                }
                _ => {}
            }
        }
        reply.ack = true;
        reply.data = (0..i2c.read_len).map(|i| self.regs[usize::from(self.ptr.wrapping_add(i as u8))]).collect();
        Some(reply)
    }

    /// `set:charge=<percent>`, `set:voltage=<mV>`, `set:current=<mA>` (below
    /// zero while discharging), `set:temperature=<°C>`, and
    /// `set:present=<0|1>`.
    fn on_input(&mut self, name: &str) {
        match set_value(name) {
            Some(("charge", v)) => self.soc = v.clamp(0.0, 100.0) as u16,
            Some(("voltage", v)) => self.millivolts = v.clamp(0.0, 5000.0) as u16,
            Some(("current", v)) => self.milliamps = v.clamp(-5000.0, 5000.0) as i16,
            Some(("temperature", v)) => self.celsius = v.clamp(-40.0, 85.0) as f32,
            Some(("present", 0.0)) => self.present = false,
            Some(("present", 1.0)) => self.present = true,
            _ => return,
        }
        self.measure();
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("charge", self.soc)
                .set("voltage", self.millivolts)
                .set("current", self.milliamps)
                .set("temperature", self.celsius)
                .set("present", self.present),
        )
    }
}

impl Bq27220 {
    fn put(&mut self, command: u8, value: u16) {
        self.regs[usize::from(command)..][..2].copy_from_slice(&value.to_le_bytes());
    }

    /// The measurement registers from the battery as it was set.
    fn measure(&mut self) {
        // Temperature is in units of 0.1 K.
        self.put(TEMPERATURE, ((self.celsius + 273.15) * 10.0).round() as u16);
        self.put(VOLTAGE, self.millivolts);
        self.put(CURRENT, self.milliamps as u16);
        self.put(STATE_OF_CHARGE, self.soc);
        self.put(REMAINING_CAPACITY, (u32::from(CAPACITY_MAH) * u32::from(self.soc) / 100) as u16);
        let dsg = if self.milliamps < 0 { STATUS_DSG } else { 0 };
        let present = if self.present { STATUS_BATTPRES } else { 0 };
        let full = if self.soc >= 100 { STATUS_FC } else { 0 };
        self.put(BATTERY_STATUS, dsg | present | full);
    }

    /// `OperationStatus()` from the security mode and CONFIG UPDATE.
    fn status(&mut self) {
        let cfg = if self.cfg_update { OPERATION_CFGUPDATE } else { 0 };
        self.put(OPERATION_STATUS, self.security << 1 | OPERATION_INITCOMP | cfg);
    }

    /// A `Control()` subcommand: echoed at `MAC`, its answer at `MAC_DATA`.
    fn control(&mut self, sub: u16) {
        let before = std::mem::replace(&mut self.last_sub, sub);
        self.put(MAC, sub);
        // A subcommand not answered here reads as zero, not as the last one.
        self.regs[usize::from(MAC_DATA)..][..32].fill(0);
        match sub {
            SUB_DEVICE_NUMBER => self.put(MAC_DATA, DEVICE_NUMBER),
            SUB_FW_VERSION => self.put(MAC_DATA, FW_VERSION),
            SUB_HW_VERSION => self.put(MAC_DATA, HW_VERSION),
            // Sealing also ends CONFIG UPDATE: a sealed gauge takes no writes.
            SUB_SEALED => (self.security, self.cfg_update) = (SEALED, false),
            _ if [before, sub] == UNSEAL_KEYS && self.security == SEALED => self.security = UNSEALED,
            FULL_ACCESS_KEY if before == sub && self.security == UNSEALED => self.security = FULL_ACCESS,
            SUB_ENTER_CFG_UPDATE if self.security != SEALED => self.cfg_update = true,
            SUB_EXIT_CFG_UPDATE | SUB_EXIT_CFG_UPDATE_REINIT => self.cfg_update = false,
            // A sealed gauge does not show its data memory.
            _ if DATA_MEMORY.contains(&sub) && self.security != SEALED => {
                let at = usize::from(sub - DATA_MEMORY.start);
                let block = &self.memory[at..self.memory.len().min(at + 32)];
                self.regs[usize::from(MAC_DATA)..][..block.len()].copy_from_slice(block);
                // The block's checksum and length, as a driver reads them back.
                let sum = self.regs[usize::from(MAC)..][..2 + block.len()].iter().fold(0u8, |a, b| a.wrapping_add(*b));
                self.regs[usize::from(MAC_DATA_SUM)] = !sum;
                self.regs[usize::from(MAC_DATA_LEN)] = block.len() as u8 + 4;
            }
            _ => {}
        }
        self.status();
    }

    /// The staged block goes to the data memory when its length is written,
    /// if its checksum is right: the length counts the address, the checksum
    /// and itself.
    fn commit(&mut self) {
        let (sum, len) = (self.regs[usize::from(MAC_DATA_SUM)], self.regs[usize::from(MAC_DATA_LEN)]);
        let sub = u16::from_le_bytes([self.regs[usize::from(MAC)], self.regs[usize::from(MAC) + 1]]);
        let size = usize::from(len.saturating_sub(4)).min(32);
        let staged = &self.regs[usize::from(MAC)..][..2 + size];
        let good = staged.iter().fold(0u8, |a, b| a.wrapping_add(*b)) == !sum;
        if !good || !self.cfg_update || !DATA_MEMORY.contains(&sub) {
            return;
        }
        let at = usize::from(sub - DATA_MEMORY.start);
        let size = size.min(self.memory.len() - at);
        self.memory[at..at + size].copy_from_slice(&self.regs[usize::from(MAC_DATA)..][..size]);
    }
}

// The driver's longest transfer is a subcommand block of 36 bytes.
esp_part::export_part!(Bq27220, buffer = 512);

#[cfg(test)]
mod tests {
    use super::*;

    fn gauge() -> Bq27220 {
        let mut g = Bq27220::default();
        let pins = [(SCL, 3), (SDA, 56)].iter().map(|(n, p)| (n.to_string(), *p)).collect();
        g.configure(&PartConfig { pins, ..Default::default() });
        g
    }

    fn word(g: &mut Bq27220, write: &[u8]) -> u16 {
        let i2c = I2cTransaction { addr: DEFAULT_ADDR, write: write.to_vec(), read_len: 2, ..Default::default() };
        let reply = g.on_bus(&BusRequest { op: Some(bus_request::Op::I2c(i2c)), ..Default::default() }).unwrap();
        assert!(reply.ack);
        u16::from_le_bytes([reply.data[0], reply.data[1]])
    }

    #[test]
    fn it_reads_as_a_battery_at_rest() {
        let mut g = gauge();
        assert_eq!(word(&mut g, &[STATE_OF_CHARGE]), 80);
        assert_eq!(word(&mut g, &[VOLTAGE]), 3900);
        assert_eq!(word(&mut g, &[TEMPERATURE]), 2982);
        assert_eq!(word(&mut g, &[REMAINING_CAPACITY]), 1600);
        assert_eq!(word(&mut g, &[BATTERY_STATUS]), STATUS_BATTPRES);
        assert_eq!(g.state().unwrap().get("present"), Some("true"));
    }

    #[test]
    fn the_device_number_answers_its_subcommand() {
        let mut g = gauge();
        send(&mut g, &[CONTROL, 0x01, 0x00]);
        assert_eq!(word(&mut g, &[MAC_DATA]), DEVICE_NUMBER);
        assert_eq!(word(&mut g, &[MAC]), SUB_DEVICE_NUMBER);
    }

    #[test]
    fn what_somebody_sets_is_what_the_firmware_reads() {
        let mut g = gauge();
        g.on_input("set:charge=100");
        g.on_input("set:current=-250");
        assert_eq!(word(&mut g, &[STATE_OF_CHARGE]), 100);
        assert_eq!(word(&mut g, &[CURRENT]) as i16, -250);
        assert_eq!(word(&mut g, &[BATTERY_STATUS]), STATUS_DSG | STATUS_BATTPRES | STATUS_FC);
        assert_eq!(g.state().unwrap().get("charge"), Some("100"));
    }

    #[test]
    fn battery_presence_toggles_battpres() {
        let mut g = gauge();
        g.on_input("set:present=0");
        assert_eq!(word(&mut g, &[BATTERY_STATUS]) & STATUS_BATTPRES, 0);
        assert_eq!(g.state().unwrap().get("present"), Some("false"));
        // Values other than 0 or 1 are ignored rather than coerced.
        for ignored in ["set:present=-1", "set:present=0.5", "set:present=2", "present:on"] {
            g.on_input(ignored);
            assert_eq!(word(&mut g, &[BATTERY_STATUS]) & STATUS_BATTPRES, 0, "{ignored}");
        }
        g.on_input("set:present=1");
        assert_eq!(word(&mut g, &[BATTERY_STATUS]) & STATUS_BATTPRES, STATUS_BATTPRES);
        assert_eq!(g.state().unwrap().get("present"), Some("true"));
        g.on_input("present:off");
        assert_eq!(word(&mut g, &[BATTERY_STATUS]) & STATUS_BATTPRES, STATUS_BATTPRES);
    }

    fn send(g: &mut Bq27220, write: &[u8]) {
        let i2c = I2cTransaction { addr: DEFAULT_ADDR, write: write.to_vec(), ..Default::default() };
        g.on_bus(&BusRequest { op: Some(bus_request::Op::I2c(i2c)), ..Default::default() });
    }

    fn security(g: &mut Bq27220) -> u16 {
        word(g, &[OPERATION_STATUS]) >> 1 & 3
    }

    #[test]
    fn its_keys_unseal_it_and_a_command_seals_it() {
        let mut g = gauge();
        assert_eq!(security(&mut g), SEALED);
        send(&mut g, &[CONTROL, 0x72, 0x36]);
        send(&mut g, &[CONTROL, 0x14, 0x04]);
        assert_eq!(security(&mut g), SEALED, "the keys in the wrong order");
        send(&mut g, &[CONTROL, 0xFF, 0xFF]);
        send(&mut g, &[CONTROL, 0xFF, 0xFF]);
        assert_eq!(security(&mut g), SEALED, "full access is from unsealed only");
        send(&mut g, &[CONTROL, 0x14, 0x04]);
        send(&mut g, &[CONTROL, 0x01, 0x00]);
        send(&mut g, &[CONTROL, 0x72, 0x36]);
        assert_eq!(security(&mut g), SEALED, "a key is its two words in a row");
        send(&mut g, &[CONTROL, 0x14, 0x04]);
        send(&mut g, &[CONTROL, 0x72, 0x36]);
        assert_eq!(security(&mut g), UNSEALED);
        send(&mut g, &[CONTROL, 0xFF, 0xFF]);
        assert_eq!(security(&mut g), UNSEALED);
        send(&mut g, &[CONTROL, 0xFF, 0xFF]);
        assert_eq!(security(&mut g), FULL_ACCESS);
        send(&mut g, &[CONTROL, 0x30, 0x00]);
        assert_eq!(security(&mut g), SEALED);
    }

    #[test]
    fn a_profile_written_in_config_update_reads_back() {
        let mut g = gauge();
        let block = [0x29u8, 0x92, 1, 2, 3, 4, 5];
        let commit = [MAC_DATA_SUM, !block.iter().fold(0u8, |a, b| a.wrapping_add(*b)), block.len() as u8 + 2];
        let stage = [&[MAC][..], &block].concat();
        // Sealed, and then unsealed but not in CONFIG UPDATE: nothing is kept.
        for unseal in [false, true] {
            if unseal {
                send(&mut g, &[CONTROL, 0x14, 0x04]);
                send(&mut g, &[CONTROL, 0x72, 0x36]);
            }
            send(&mut g, &stage);
            send(&mut g, &commit);
            send(&mut g, &[MAC, 0x29, 0x92]);
            assert_eq!(word(&mut g, &[MAC_DATA]), 0);
        }
        send(&mut g, &[CONTROL, 0x90, 0x00]);
        assert_ne!(word(&mut g, &[OPERATION_STATUS]) & OPERATION_CFGUPDATE, 0);
        send(&mut g, &stage);
        send(&mut g, &[MAC_DATA_SUM, 0, 9]);
        send(&mut g, &[MAC, 0x29, 0x92]);
        assert_eq!(word(&mut g, &[MAC_DATA]), 0, "a wrong checksum writes nothing");
        send(&mut g, &stage);
        send(&mut g, &commit);
        send(&mut g, &[CONTROL, 0x91, 0x00]);
        assert_eq!(word(&mut g, &[OPERATION_STATUS]) & (OPERATION_CFGUPDATE | OPERATION_INITCOMP), OPERATION_INITCOMP);
        send(&mut g, &[MAC, 0x29, 0x92]);
        assert_eq!(word(&mut g, &[MAC]), 0x9229, "the address is echoed");
        assert_eq!(word(&mut g, &[MAC_DATA]), 0x0201);
        send(&mut g, &[MAC, 0x2B, 0x92]);
        assert_eq!(word(&mut g, &[MAC_DATA]), 0x0403, "any address in the memory, not blocks");
        assert_eq!(word(&mut g, &[MAC_DATA_SUM]) >> 8, 36, "a block read is 32 bytes and its frame");
    }

    #[test]
    fn a_block_commits_at_its_length_and_never_on_a_sealed_gauge() {
        let mut g = gauge();
        send(&mut g, &[CONTROL, 0x14, 0x04]);
        send(&mut g, &[CONTROL, 0x72, 0x36]);
        send(&mut g, &[CONTROL, 0x90, 0x00]);
        // The checksum and the length written one at a time, as TI describes.
        send(&mut g, &[MAC, 0xF0, 0x93, 7]);
        send(&mut g, &[MAC_DATA_SUM, !(0xF0u8.wrapping_add(0x93).wrapping_add(7))]);
        send(&mut g, &[MAC, 0xF0, 0x93]);
        assert_eq!(word(&mut g, &[MAC_DATA]), 0, "not before the length");
        send(&mut g, &[MAC, 0xF0, 0x93, 7]);
        send(&mut g, &[MAC_DATA_SUM, !(0xF0u8.wrapping_add(0x93).wrapping_add(7))]);
        send(&mut g, &[MAC_DATA_LEN, 5]);
        send(&mut g, &[MAC, 0xF0, 0x93]);
        assert_eq!(word(&mut g, &[MAC_DATA]), 7);
        // Sealing ends CONFIG UPDATE.
        send(&mut g, &[CONTROL, 0x30, 0x00]);
        assert_eq!(word(&mut g, &[OPERATION_STATUS]) & OPERATION_CFGUPDATE, 0);
        send(&mut g, &[MAC, 0xF0, 0x93, 9]);
        send(&mut g, &[MAC_DATA_SUM, !(0xF0u8.wrapping_add(0x93).wrapping_add(9)), 5]);
        send(&mut g, &[CONTROL, 0x14, 0x04]);
        send(&mut g, &[CONTROL, 0x72, 0x36]);
        send(&mut g, &[MAC, 0xF0, 0x93]);
        assert_eq!(word(&mut g, &[MAC_DATA]), 7, "the sealed write changed nothing");
        // Bytes after a `Control()` subcommand are not a block.
        send(&mut g, &[CONTROL, 0x01, 0x00, 0xAA, 0xBB]);
        assert_eq!(word(&mut g, &[MAC_DATA]), DEVICE_NUMBER);
    }

    #[test]
    fn a_subcommand_it_does_not_know_reads_zero() {
        let mut g = gauge();
        for write in [[CONTROL, 0x01, 0x00], [MAC, 0x01, 0x00]] {
            send(&mut g, &write);
            assert_eq!(word(&mut g, &[MAC_DATA]), DEVICE_NUMBER);
            send(&mut g, &[CONTROL, 0x09, 0x00]);
            assert_eq!(word(&mut g, &[MAC_DATA]), 0);
        }
    }
}
