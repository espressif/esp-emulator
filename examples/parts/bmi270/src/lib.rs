//! A Bosch BMI270 motion sensor (accelerometer and gyroscope) on I2C,
//! written as a virtual part somebody tilts and shakes.
//!
//! The firmware drives it as Bosch's BMI2 API does: it reads the chip ID,
//! resets the sensor, uploads its configuration file and checks that the
//! sensor took it, then reads acceleration and rotation. A page or a script
//! sets how the board is held: tilted, lying flat, turning, or shaken.
//! README.md lists what it leaves out.

use esp_part::prelude::*;

const SCL: &str = "SCL";
const SDA: &str = "SDA";

/// The address with SDO low. The board gives 0x69 with SDO high.
const DEFAULT_ADDR: u32 = 0x68;

const CHIP_ID: usize = 0x00;
const STATUS: usize = 0x03;
/// Acceleration then rotation, three 16-bit axes each, low byte first.
const DATA: usize = 0x0C;
const SENSORTIME: usize = 0x18;
const INTERNAL_STATUS: usize = 0x21;
const ACC_CONF: usize = 0x40;
const ACC_RANGE: usize = 0x41;
const GYR_CONF: usize = 0x42;
const GYR_RANGE: usize = 0x43;
const INIT_CTRL: usize = 0x59;
/// Where the configuration file is written; its bytes are not kept.
const INIT_DATA: usize = 0x5E;
const PWR_CONF: usize = 0x7C;
const CMD: usize = 0x7E;

const ID_BMI270: u8 = 0x24;
/// `STATUS`: new acceleration and rotation data.
const DRDY: u8 = 0xC0;
/// `INTERNAL_STATUS`: the configuration file was taken.
const INIT_OK: u8 = 0x01;
const CMD_SOFT_RESET: u8 = 0xB6;

/// One tick of the sensor's clock.
const SENSORTIME_NS: u64 = 39_062;
/// A shake: how long it lasts, how hard and how fast it swings.
const SHAKE_NS: u64 = 500_000_000;
const SHAKE_G: f64 = 2.5;
const SHAKE_HZ: f64 = 10.0;

struct Bmi270 {
    scl: Option<u32>,
    sda: Option<u32>,
    addr: u32,
    regs: [u8; 256],
    /// The register the last write addressed.
    ptr: u8,
    /// How the board is held: acceleration in g and rotation in degrees a
    /// second, each on x, y and z.
    accel: [f64; 3],
    gyro: [f64; 3],
    /// A shake under way ends at this time.
    shake_until: u64,
    now_ns: u64,
}

impl Default for Bmi270 {
    fn default() -> Self {
        let mut sensor = Self {
            scl: None,
            sda: None,
            addr: DEFAULT_ADDR,
            regs: [0; 256],
            ptr: 0,
            // Lying flat, screen up: gravity along z.
            accel: [0.0, 0.0, 1.0],
            gyro: [0.0; 3],
            shake_until: 0,
            now_ns: 0,
        };
        sensor.power_on();
        sensor
    }
}

impl Bmi270 {
    /// The registers as a power-on or a soft reset leaves them.
    fn power_on(&mut self) {
        self.regs = [0; 256];
        self.regs[CHIP_ID] = ID_BMI270;
        self.regs[ACC_CONF] = 0xA8;
        self.regs[ACC_RANGE] = 0x02;
        self.regs[GYR_CONF] = 0xA9;
        self.regs[PWR_CONF] = 0x03;
    }

    fn write(&mut self, reg: usize, value: u8) {
        match reg {
            CMD if value == CMD_SOFT_RESET => self.power_on(),
            CHIP_ID | STATUS | INTERNAL_STATUS | CMD | INIT_DATA => {}
            INIT_CTRL => {
                self.regs[INIT_CTRL] = value;
                // The file is complete once loading is switched back on.
                self.regs[INTERNAL_STATUS] = if value & 1 != 0 { INIT_OK } else { 0 };
            }
            _ => self.regs[reg] = value,
        }
    }

    /// Acceleration now, in g: how the board is held, and the shake on it.
    fn accel_now(&self) -> [f64; 3] {
        let mut a = self.accel;
        if self.now_ns < self.shake_until {
            let t = (self.shake_until - self.now_ns) as f64 / 1e9;
            let swing = SHAKE_G * (std::f64::consts::TAU * SHAKE_HZ * t).sin();
            a[0] += swing;
            a[1] += swing * 0.6;
        }
        a
    }

    /// The data registers from how the board is held, in the ranges the
    /// firmware chose.
    fn measure(&mut self) {
        // ±2, 4, 8 or 16 g, and ±2000, 1000, 500, 250 or 125 degrees a second.
        let g_range = f64::from(2u32 << (self.regs[ACC_RANGE] & 3));
        let dps_range = 2000.0 / f64::from(1u32 << (self.regs[GYR_RANGE] & 7).min(4));
        let code = |value: f64, range: f64| (value / range * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
        let accel = self.accel_now().map(|g| code(g, g_range));
        let gyro = self.gyro.map(|dps| code(dps, dps_range));
        for (i, v) in accel.into_iter().chain(gyro).enumerate() {
            self.regs[DATA + 2 * i..][..2].copy_from_slice(&v.to_le_bytes());
        }
        let ticks = (self.now_ns / SENSORTIME_NS) as u32;
        self.regs[SENSORTIME..][..3].copy_from_slice(&ticks.to_le_bytes()[..3]);
        self.regs[STATUS] = DRDY;
    }
}

impl Device for Bmi270 {
    const NAME: &'static str = "bmi270";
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

    /// A write's first byte is the register address and the rest goes in
    /// from there; a read goes on from the address. A write to `INIT_DATA`
    /// stays there: it is the configuration file, in bursts.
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
                self.write(usize::from(self.ptr), *byte);
                if usize::from(self.ptr) != INIT_DATA {
                    self.ptr = self.ptr.wrapping_add(1);
                }
            }
        }
        self.measure();
        reply.ack = true;
        reply.data = (0..i2c.read_len).map(|i| self.regs[usize::from(self.ptr.wrapping_add(i as u8))]).collect();
        Some(reply)
    }

    /// Keeps the time, which `on_bus` is not told.
    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        // A chip reset starts emulated time over.
        if now_ns < self.now_ns {
            self.shake_until = 0;
        }
        self.now_ns = now_ns;
        None
    }

    /// `tilt:X,Y` holds the board tilted by X degrees to the right and Y
    /// degrees towards the viewer; `flat` lays it down; `shake` shakes it
    /// for half a second. `set:ax=`, `ay`, `az` set acceleration in g and
    /// `set:gx=`, `gy`, `gz` rotation in degrees a second.
    fn on_input(&mut self, name: &str) {
        if let Some((key, value)) = set_value(name) {
            let [kind, axis] = key.as_bytes() else { return };
            // Four decimals: `state` prints these, and 1e-300 is 300 digits.
            let value = (value * 1e4).round() / 1e4;
            let axis = match axis {
                b'x' => 0,
                b'y' => 1,
                b'z' => 2,
                _ => return,
            };
            match kind {
                b'a' => self.accel[axis] = value.clamp(-16.0, 16.0),
                b'g' => self.gyro[axis] = value.clamp(-2000.0, 2000.0),
                _ => {}
            }
            return;
        }
        match name {
            "flat" => self.accel = [0.0, 0.0, 1.0],
            "shake" => self.shake_until = self.now_ns + SHAKE_NS,
            _ => {
                // Anything else is not an interaction this part has.
                let Some((x, y)) = name.strip_prefix("tilt:").and_then(|a| a.split_once(',')) else { return };
                let (Ok(x), Ok(y)) = (x.trim().parse::<f64>(), y.trim().parse::<f64>()) else { return };
                if !(x.is_finite() && y.is_finite()) {
                    return;
                }
                // Past 90 degrees on X the board is face down.
                let (x, y) = (x.clamp(-180.0, 180.0).to_radians(), y.clamp(-90.0, 90.0).to_radians());
                // Gravity as the tilted board feels it.
                self.accel = [x.sin() * y.cos(), y.sin(), x.cos() * y.cos()];
            }
        }
    }

    fn state(&self) -> Option<State> {
        let [ax, ay, az] = self.accel;
        let [gx, gy, gz] = self.gyro;
        Some(
            State::new()
                .set("ax", ax)
                .set("ay", ay)
                .set("az", az)
                .set("gx", gx)
                .set("gy", gy)
                .set("gz", gz)
                .set("shaking", self.now_ns < self.shake_until)
                .set("configured", self.regs[INTERNAL_STATUS] == INIT_OK),
        )
    }
}

// The driver uploads its configuration file in bursts of up to 256 bytes.
esp_part::export_part!(Bmi270, buffer = 1024);

#[cfg(test)]
mod tests {
    use super::*;

    fn imu() -> Bmi270 {
        let mut s = Bmi270::default();
        let pins = [(SCL, 3), (SDA, 56)].iter().map(|(n, p)| (n.to_string(), *p)).collect();
        s.configure(&PartConfig { pins, addr: 0x69, ..Default::default() });
        s
    }

    fn xfer(s: &mut Bmi270, write: &[u8], read_len: u32) -> Vec<u8> {
        let t = I2cTransaction { addr: 0x69, write: write.to_vec(), read_len, ..Default::default() };
        let reply = s.on_bus(&BusRequest { op: Some(bus_request::Op::I2c(t)), ..Default::default() }).unwrap();
        assert!(reply.ack);
        reply.data
    }

    fn axes(s: &mut Bmi270) -> [i16; 6] {
        let d = xfer(s, &[DATA as u8], 12);
        std::array::from_fn(|i| i16::from_le_bytes([d[2 * i], d[2 * i + 1]]))
    }

    #[test]
    fn the_driver_finds_it_and_loads_its_configuration() {
        let mut s = imu();
        assert_eq!(xfer(&mut s, &[CHIP_ID as u8], 1), [ID_BMI270]);
        xfer(&mut s, &[CMD as u8, CMD_SOFT_RESET], 0);
        xfer(&mut s, &[PWR_CONF as u8, 0x00], 0);
        xfer(&mut s, &[INIT_CTRL as u8, 0x00], 0);
        assert_eq!(xfer(&mut s, &[INTERNAL_STATUS as u8], 1), [0]);
        let mut burst = vec![INIT_DATA as u8];
        burst.extend([0xC8; 256]);
        xfer(&mut s, &burst, 0);
        // The file went nowhere else: the register after it is untouched.
        assert_eq!(xfer(&mut s, &[0x5F], 1), [0]);
        xfer(&mut s, &[INIT_CTRL as u8, 0x01], 0);
        assert_eq!(xfer(&mut s, &[INTERNAL_STATUS as u8], 1), [INIT_OK]);
        assert_eq!(s.state().unwrap().get("configured"), Some("true"));
    }

    #[test]
    fn flat_reads_one_g_on_z_in_the_range_chosen() {
        let mut s = imu();
        assert_eq!(xfer(&mut s, &[STATUS as u8], 1), [DRDY]);
        // ±8 g at power-on: 1 g is 4096.
        assert_eq!(axes(&mut s), [0, 0, 4096, 0, 0, 0]);
        xfer(&mut s, &[ACC_RANGE as u8, 0x00], 0);
        assert_eq!(axes(&mut s)[2], 16384);
    }

    #[test]
    fn a_tilt_moves_gravity_and_a_turn_reads_as_rotation() {
        let mut s = imu();
        s.on_input("tilt:30,0");
        let a = axes(&mut s);
        assert_eq!((a[0], a[1]), (2048, 0));
        assert!((a[2] - 3547).abs() <= 1);
        s.on_input("set:gz=1000");
        assert_eq!(axes(&mut s)[5], 16384, "half of ±2000 degrees a second");
        s.on_input("tilt:180,0");
        assert_eq!(axes(&mut s)[2], -4096, "face down");
        s.on_input("set:gx=0.00000000000000000001");
        assert_eq!(s.state().unwrap().get("gx"), Some("0"), "nothing long to print");
        s.on_input("tilt:nan,0");
        assert_eq!(axes(&mut s)[2], -4096, "not an angle: nothing moves");
        s.on_input("flat");
        assert_eq!(axes(&mut s)[..3], [0, 0, 4096]);
    }

    #[test]
    fn a_shake_swings_the_acceleration_for_half_a_second() {
        let mut s = imu();
        s.poll(1_000_000_000);
        s.on_input("shake");
        s.poll(1_000_000_000);
        let peak = (1..50).map(|ms| {
            s.poll(1_000_000_000 + ms * 10_000_000);
            axes(&mut s)[0].unsigned_abs()
        });
        assert!(peak.max().unwrap() > 8000, "about 2.5 g at ±8 g");
        s.poll(1_600_000_000);
        assert_eq!(axes(&mut s)[..3], [0, 0, 4096], "over");
    }

    #[test]
    fn a_soft_reset_puts_the_ranges_back() {
        let mut s = imu();
        xfer(&mut s, &[ACC_RANGE as u8, 0x03], 0);
        xfer(&mut s, &[CMD as u8, CMD_SOFT_RESET], 0);
        assert_eq!(xfer(&mut s, &[ACC_RANGE as u8], 1), [0x02]);
        assert_eq!(xfer(&mut s, &[CHIP_ID as u8], 1), [ID_BMI270]);
    }
}
