//! A Texas Instruments ADS1115 16-bit ADC, written as a virtual part.
//!
//! A part is a WebAssembly module that models a component wired to the chip's
//! pins. This one sits on the chip's I2C bus and reads the voltages other
//! parts drive on its four inputs: the firmware writes the config register to
//! start a conversion and reads the conversion register, as it would on a real
//! one. It follows TI's datasheet SBAS444 (ADS111x), but converts at once and
//! leaves the comparator out; README.md lists what it leaves out.
//!
//! Its inputs are wired to other parts, not to the chip: the board puts an
//! input on the same net as the part that drives it (a knob's wiper), and a
//! `net` wire names both. The emulator hands this part what the other drives
//! (`on_analog`), and the part decides what it means: a voltage is read as
//! itself, a level as 0 V or the rail, as a real ADC would read a logic
//! output wired to it.
//!
//! `Ads1115` is the device and knows nothing about WebAssembly. The
//! `export_part!` line at the end makes it a part.

use esp_part::prelude::*;

/// The ADC's own names for its pins. The board says which chip pins the bus
/// is on, and which nets the inputs are on, as `{ pins: { SCL: 6, SDA: 5,
/// A0: 1 } }`.
const SCL: &str = "SCL";
const SDA: &str = "SDA";
const INPUTS: [&str; 4] = ["A0", "A1", "A2", "A3"];

/// The address with ADDR tied to ground. ADDR to VDD, SDA or SCL makes it
/// 0x49, 0x4A or 0x4B, which the board gives as `addr`.
const DEFAULT_ADDR: u32 = 0x48;

/// The supply, in millivolts: what a high level on an input reads as.
const VDD_MV: i32 = 3300;

/// The address pointer's registers (Table 8-3).
const CONVERSION: u8 = 0x00;
const CONFIG: u8 = 0x01;
const LO_THRESH: u8 = 0x02;
const HI_THRESH: u8 = 0x03;

/// The config register after power-on: one-shot mode, AIN0 against AIN1,
/// ±2.048 V, 128 samples a second, comparator off (Table 8-6).
const CONFIG_AT_RESET: u16 = 0x8583;
/// Bit 15, OS: written 1 it starts a conversion; read 1, none is running.
const OS: u16 = 1 << 15;
/// Bit 8, MODE: 1 is one-shot and power-down, 0 continuous.
const MODE: u16 = 1 << 8;

/// Full scale for each PGA setting, bits 11:9, in microvolts so ±0.256 V is
/// exact.
const FULL_SCALE_UV: [i64; 8] = [6_144_000, 4_096_000, 2_048_000, 1_024_000, 512_000, 256_000, 256_000, 256_000];

/// One input: the net it is on, and the millivolts there.
#[derive(Clone, Copy, Default)]
struct Input {
    net: Option<u32>,
    mv: i32,
}

struct Ads1115 {
    /// The chip pins `SCL` and `SDA` are wired to. A part wired to neither
    /// answers for nothing.
    scl: Option<u32>,
    sda: Option<u32>,
    /// The 7-bit address it answers at.
    addr: u32,
    inputs: [Input; 4],
    /// The register the next read starts at (the address pointer).
    pointer: u8,
    config: u16,
    lo_thresh: u16,
    hi_thresh: u16,
    /// The last conversion, as the conversion register holds it.
    conversion: i16,
}

impl Default for Ads1115 {
    fn default() -> Self {
        Self {
            scl: None,
            sda: None,
            addr: DEFAULT_ADDR,
            inputs: [Input::default(); 4],
            pointer: CONVERSION,
            config: CONFIG_AT_RESET,
            lo_thresh: 0x8000,
            hi_thresh: 0x7FFF,
            conversion: 0,
        }
    }
}

impl Ads1115 {
    /// The voltage the multiplexer puts across the converter, in millivolts:
    /// bits 14:12 (Table 8-6). The four lowest are differential pairs, the
    /// four highest each input against ground.
    fn across_mv(&self) -> i32 {
        let v = |i: usize| self.inputs[i].mv;
        match (self.config >> 12) & 0b111 {
            0b000 => v(0) - v(1),
            0b001 => v(0) - v(3),
            0b010 => v(1) - v(3),
            0b011 => v(2) - v(3),
            mux => v(usize::from(mux as u8 - 0b100)),
        }
    }

    /// A conversion of the voltage across the inputs now: two's complement,
    /// full scale at the PGA's range, clipped at its ends (section 8.3.3).
    fn convert(&self) -> i16 {
        let fs_uv = FULL_SCALE_UV[usize::from(((self.config >> 9) & 0b111) as u8)];
        let code = i64::from(self.across_mv()) * 1000 * 32768 / fs_uv;
        code.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
    }

    /// The register the pointer names, as read.
    fn register(&self, reg: u8) -> u16 {
        match reg {
            // In continuous mode the register follows the inputs.
            CONVERSION if self.config & MODE == 0 => self.convert() as u16,
            CONVERSION => self.conversion as u16,
            // A conversion takes no time here, so none is ever running.
            CONFIG => self.config | OS,
            LO_THRESH => self.lo_thresh,
            _ => self.hi_thresh,
        }
    }

    /// A write: the pointer byte, then, if two more follow, the register.
    fn write(&mut self, bytes: &[u8]) {
        let Some((&pointer, value)) = bytes.split_first() else { return };
        self.pointer = pointer & 0b11;
        let &[hi, lo, ..] = value else { return };
        let value = u16::from_be_bytes([hi, lo]);
        match self.pointer {
            CONFIG => {
                // OS reads back as the state, never as written.
                self.config = value & !OS;
                if value & OS != 0 || value & MODE == 0 {
                    self.conversion = self.convert();
                }
            }
            LO_THRESH => self.lo_thresh = value,
            HI_THRESH => self.hi_thresh = value,
            _ => {} // The conversion register is read-only.
        }
    }
}

impl Device for Ads1115 {
    const NAME: &'static str = "ads1115";
    const ON_BUS: bool = true;
    /// It hears what other parts drive on its inputs.
    const ON_MESSAGE: bool = true;

    /// Where the board wired the part, and the address it strapped it to.
    fn configure(&mut self, config: &PartConfig) {
        self.scl = config.pins.get(SCL).copied();
        self.sda = config.pins.get(SDA).copied();
        for (input, name) in self.inputs.iter_mut().zip(INPUTS) {
            input.net = config.pins.get(name).copied();
        }
        // Zero means the part's own default.
        self.addr = if config.addr == 0 { DEFAULT_ADDR } else { config.addr };
    }

    /// Its address on the two bus pins. The inputs need no claim: the
    /// emulator hands the part whatever another part drives on their nets.
    fn claims(&self) -> Vec<Claim> {
        let i2c = I2cClaim { addr: self.addr, scl_pin: self.scl, sda_pin: self.sda };
        vec![Claim { what: Some(claim::What::I2c(i2c)) }]
    }

    /// A voltage another part drives on `pin`: the inputs on that net read it.
    fn on_analog(&mut self, pin: u32, millivolts: u32, _at_ns: u64) {
        let mv = millivolts.min(i32::MAX as u32) as i32;
        for input in self.inputs.iter_mut().filter(|i| i.net == Some(pin)) {
            input.mv = mv;
        }
    }

    /// A level another part drives on `pin`: 0 V or the rail.
    fn on_level(&mut self, pin: u32, level: bool, at_ns: u64) {
        self.on_analog(pin, if level { VDD_MV as u32 } else { 0 }, at_ns);
    }

    /// `set:a0=<mV>` (to `a3`) puts a voltage on an input by hand, for an
    /// input no part drives.
    fn on_input(&mut self, name: &str) {
        let Some((what, value)) = set_value(name) else { return };
        if let Some(i) = INPUTS.iter().position(|n| n.eq_ignore_ascii_case(what)) {
            self.inputs[i].mv = value.round().clamp(-300.0, f64::from(VDD_MV + 300)) as i32;
        }
    }

    /// The guest's I2C transaction to this part: a write sets the pointer
    /// and maybe a register; a read clocks out the register the pointer
    /// names, most significant byte first.
    fn on_bus(&mut self, request: &BusRequest) -> Option<BusReply> {
        let (correlation_id, op) = (request.correlation_id, BusOp::I2c as i32);
        let mut reply = BusReply { correlation_id, op, ..Default::default() };
        let Some(bus_request::Op::I2c(i2c)) = &request.op else { return Some(reply) };
        if i2c.addr != self.addr {
            return Some(reply);
        }
        self.write(&i2c.write);
        if i2c.read_len > 0 {
            // Past the register's two bytes the device repeats them, as the
            // master clocks on (section 8.5.3).
            let word = self.register(self.pointer).to_be_bytes();
            reply.data = (0..i2c.read_len as usize).map(|i| word[i % 2]).collect();
        }
        reply.ack = true;
        Some(reply)
    }

    fn state(&self) -> Option<State> {
        let mut s = State::new();
        for (input, name) in self.inputs.iter().zip(["a0", "a1", "a2", "a3"]) {
            s = s.set(name, input.mv);
        }
        Some(s.set("conversion", self.conversion))
    }
}

esp_part::export_part!(Ads1115);

// The device runs on the host too, so `cargo test` checks it without an
// emulator.
#[cfg(test)]
mod tests {
    use super::*;

    /// Wired as the part-links board wires it: the bus on GPIO 6 and 5, A0 on
    /// GPIO 1 with a knob.
    fn adc() -> Ads1115 {
        let mut a = Ads1115::default();
        let pins = [(SCL, 6), (SDA, 5), ("A0", 1)].map(|(n, p)| (n.to_string(), p));
        a.configure(&PartConfig { pins: pins.into(), ..Default::default() });
        a
    }

    fn i2c(a: &mut Ads1115, write: &[u8], read_len: u32) -> Vec<u8> {
        let request = BusRequest {
            correlation_id: 1,
            op: Some(bus_request::Op::I2c(I2cTransaction {
                addr: DEFAULT_ADDR,
                write: write.to_vec(),
                read_len,
                ..Default::default()
            })),
        };
        let reply = a.on_bus(&request).unwrap();
        assert!(reply.ack);
        reply.data
    }

    /// One-shot, AIN0 against ground, ±4.096 V: the config the example's
    /// firmware writes.
    const ONE_SHOT_A0_4V: [u8; 3] = [CONFIG, 0xC3, 0x83];

    #[test]
    fn it_claims_its_address_on_the_bus_pins_and_nothing_for_its_inputs() {
        let i2c = I2cClaim { addr: 0x48, scl_pin: Some(6), sda_pin: Some(5) };
        assert_eq!(adc().claims(), vec![Claim { what: Some(claim::What::I2c(i2c)) }]);
    }

    #[test]
    fn a_one_shot_conversion_reads_the_voltage_another_part_drives() {
        let mut a = adc();
        a.on_analog(1, 1650, 0);
        i2c(&mut a, &ONE_SHOT_A0_4V, 0);
        let code = i16::from_be_bytes(i2c(&mut a, &[CONVERSION], 2).try_into().unwrap());
        // 1.65 V of 4.096 V full scale.
        assert_eq!(code, 13200);
        assert_eq!(i2c(&mut a, &[CONFIG], 2), [0xC3, 0x83], "OS reads 1: no conversion running");
    }

    #[test]
    fn a_one_shot_conversion_keeps_its_value_until_the_next() {
        let mut a = adc();
        a.on_analog(1, 1000, 0);
        i2c(&mut a, &ONE_SHOT_A0_4V, 0);
        a.on_analog(1, 3000, 0);
        assert_eq!(i16::from_be_bytes(i2c(&mut a, &[CONVERSION], 2).try_into().unwrap()), 8000);
    }

    #[test]
    fn in_continuous_mode_the_conversion_follows_the_input() {
        let mut a = adc();
        i2c(&mut a, &[CONFIG, 0x42, 0x83], 0); // continuous, AIN0, ±4.096 V
        a.on_analog(1, 2048, 0);
        assert_eq!(i16::from_be_bytes(i2c(&mut a, &[CONVERSION], 2).try_into().unwrap()), 16384);
    }

    #[test]
    fn a_level_reads_as_ground_or_the_rail() {
        let mut a = adc();
        a.on_level(1, true, 0);
        i2c(&mut a, &[CONFIG, 0xC1, 0x83], 0); // ±6.144 V
        assert_eq!(i16::from_be_bytes(i2c(&mut a, &[CONVERSION], 2).try_into().unwrap()), 17600);
        a.on_level(1, false, 0);
        i2c(&mut a, &[CONFIG, 0xC1, 0x83], 0);
        assert_eq!(i2c(&mut a, &[CONVERSION], 2), [0, 0]);
    }

    #[test]
    fn a_voltage_on_another_net_is_not_its_input() {
        let mut a = adc();
        a.on_analog(64, 1650, 0);
        i2c(&mut a, &ONE_SHOT_A0_4V, 0);
        assert_eq!(i2c(&mut a, &[CONVERSION], 2), [0, 0]);
    }

    #[test]
    fn past_full_scale_the_code_clips() {
        let mut a = adc();
        a.on_analog(1, 3300, 0);
        i2c(&mut a, &[CONFIG, 0xC5, 0x83], 0); // ±2.048 V
        assert_eq!(i2c(&mut a, &[CONVERSION], 2), [0x7F, 0xFF]);
    }

    #[test]
    fn the_default_mux_is_ain0_against_ain1() {
        let mut a = Ads1115::default();
        a.inputs[0].mv = 1500;
        a.inputs[1].mv = 500;
        i2c(&mut a, &[CONFIG, 0x85, 0x83], 0); // the reset config, OS set
        assert_eq!(i16::from_be_bytes(i2c(&mut a, &[CONVERSION], 2).try_into().unwrap()), 16000);
    }

    #[test]
    fn set_puts_a_voltage_on_an_input_by_hand() {
        let mut a = adc();
        a.on_input("set:a2=1024");
        i2c(&mut a, &[CONFIG, 0xE3, 0x83], 0); // AIN2 against ground, ±4.096 V
        assert_eq!(i16::from_be_bytes(i2c(&mut a, &[CONVERSION], 2).try_into().unwrap()), 8192);
    }

    #[test]
    fn another_address_is_not_answered() {
        let mut a = adc();
        let request = BusRequest {
            correlation_id: 1,
            op: Some(bus_request::Op::I2c(I2cTransaction { addr: 0x49, read_len: 2, ..Default::default() })),
        };
        assert!(!a.on_bus(&request).unwrap().ack);
    }
}
