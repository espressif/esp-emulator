//! A Texas Instruments TCA9548A eight-channel I2C switch, written as a
//! virtual part.
//!
//! A part is a WebAssembly module that models a component wired to the chip's
//! pins. This one sits on the chip's I2C bus at 0x70 and joins any of its
//! eight downstream channels to that bus. The firmware writes one byte, the
//! control register, whose bit N opens channel N, and reads it back, as it
//! would on a real one. It follows TI's datasheet SCPS207 (TCA9548A).
//!
//! The devices behind it are on nets only parts are on: the board puts a
//! sensor's SDA and SCL on the same nets as a channel's SDn and SCn. Two
//! sensors at one address may sit behind two channels, which is what a switch
//! is for. The part claims its own address and the switch (its bus and each
//! wired channel), and after each write tells the emulator which channels are
//! open; the emulator asks a device behind a channel only while it is open.
//!
//! `Tca9548a` is the device and knows nothing about WebAssembly. The
//! `export_part!` line at the end makes it a part.

use esp_part::prelude::*;

/// The switch's own names for its upstream pins. The board says which chip
/// pins the bus is on, and which nets each channel is on, as `{ pins: { SCL:
/// 6, SDA: 5, SC0: 65, SD0: 64 } }`.
const SCL: &str = "SCL";
const SDA: &str = "SDA";

/// The address with A2, A1 and A0 tied to ground. The board gives 0x71 to
/// 0x77 as `addr`.
const DEFAULT_ADDR: u32 = 0x70;

#[derive(Default)]
struct Tca9548a {
    /// The chip pins the upstream bus is on. `None` until the board says.
    scl: Option<u32>,
    sda: Option<u32>,
    /// Each channel the board wires: its number, and the nets of its SCn
    /// and SDn.
    channels: Vec<(u32, u32, u32)>,
    addr: u32,
    /// The control register: bit N set while channel N is open. Every
    /// channel is closed at power-on.
    control: u8,
    /// What the emulator was last told is open. It starts as the emulator
    /// does, with every channel closed, so the part speaks only on a change.
    told: u8,
}

impl Device for Tca9548a {
    const NAME: &'static str = "tca9548a";
    const ON_BUS: bool = true;

    /// Where the board wired the part, and the address it strapped it to.
    fn configure(&mut self, config: &PartConfig) {
        self.scl = config.pins.get(SCL).copied();
        self.sda = config.pins.get(SDA).copied();
        self.channels = (0..8)
            .filter_map(|n| {
                let pin = |name: &str| config.pins.get(&format!("{name}{n}")).copied();
                Some((n, pin("SC")?, pin("SD")?))
            })
            .collect();
        // Zero means the part's own default.
        self.addr = if config.addr == 0 { DEFAULT_ADDR } else { config.addr };
    }

    /// Its address on the bus, and the switch: the bus it sits on and each
    /// wired channel. A switch with no channel wired joins nothing, and
    /// claims none.
    fn claims(&self) -> Vec<Claim> {
        let i2c = I2cClaim { addr: self.addr, scl_pin: self.scl, sda_pin: self.sda };
        let mut claims = vec![Claim { what: Some(claim::What::I2c(i2c)) }];
        if let (Some(scl), Some(sda), false) = (self.scl, self.sda, self.channels.is_empty()) {
            claims.push(i2c_switch(scl, sda, &self.channels));
        }
        claims
    }

    /// The guest's I2C transaction to this part: a write sets the control
    /// register to its last byte (section 8.6.1: of several, the last one
    /// counts), and a read returns it.
    fn on_bus(&mut self, request: &BusRequest) -> Option<BusReply> {
        let (correlation_id, op) = (request.correlation_id, BusOp::I2c as i32);
        let mut reply = BusReply { correlation_id, op, ..Default::default() };
        let Some(bus_request::Op::I2c(i2c)) = &request.op else { return Some(reply) };
        if i2c.addr != self.addr {
            return Some(reply);
        }
        if let Some(&control) = i2c.write.last() {
            self.control = control;
        }
        reply.data = vec![self.control; i2c.read_len as usize];
        reply.ack = true;
        Some(reply)
    }

    /// Which channels are open, once after each change. Asked right after
    /// `on_bus` and sent before its reply, so the emulator has it before the
    /// firmware's next transaction.
    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        if self.control == self.told || self.channels.is_empty() {
            return None;
        }
        self.told = self.control;
        Some(open_channels(u32::from(self.control), now_ns))
    }

    /// The open channels, as `0,1`, or `none`.
    fn state(&self) -> Option<State> {
        let open: Vec<String> = (0..8).filter(|n| self.control >> n & 1 != 0).map(|n| n.to_string()).collect();
        Some(State::new().set("open", if open.is_empty() { "none".to_string() } else { open.join(",") }))
    }
}

esp_part::export_part!(Tca9548a);

// The device runs on the host too, so `cargo test` checks it without an
// emulator.
#[cfg(test)]
mod tests {
    use super::*;
    use esp_part::Payload;

    /// Wired as the part-links board wires it: the bus on GPIO 6 and 5,
    /// channel 0 on nets 65/64 and channel 1 on 67/66.
    fn switch() -> Tca9548a {
        let mut t = Tca9548a::default();
        let pins = [(SCL, 6), (SDA, 5), ("SC0", 65), ("SD0", 64), ("SC1", 67), ("SD1", 66)];
        t.configure(&PartConfig { pins: pins.map(|(n, p)| (n.to_string(), p)).into(), ..Default::default() });
        t
    }

    fn i2c(t: &mut Tca9548a, addr: u32, write: &[u8], read_len: u32) -> BusReply {
        let request = BusRequest {
            correlation_id: 1,
            op: Some(bus_request::Op::I2c(I2cTransaction {
                addr,
                write: write.to_vec(),
                read_len,
                ..Default::default()
            })),
        };
        t.on_bus(&request).unwrap()
    }

    fn told(t: &mut Tca9548a) -> Option<u32> {
        match t.poll(5).and_then(|m| m.payload) {
            Some(Payload::I2cSwitchState(s)) => Some(s.open),
            None => None,
            other => panic!("expected which channels are open, got {other:?}"),
        }
    }

    #[test]
    fn it_claims_its_address_and_the_channels_the_board_wires() {
        let claims = switch().claims();
        let i2c = I2cClaim { addr: 0x70, scl_pin: Some(6), sda_pin: Some(5) };
        assert_eq!(claims, [Claim { what: Some(claim::What::I2c(i2c)) }, i2c_switch(6, 5, &[(0, 65, 64), (1, 67, 66)])]);
        assert_eq!(Tca9548a::default().claims().len(), 1, "an unwired switch claims its address alone");
    }

    #[test]
    fn a_write_opens_channels_and_the_emulator_is_told_once() {
        let mut t = switch();
        assert_eq!(told(&mut t), None, "closed at power-on, as the emulator starts");
        assert!(i2c(&mut t, 0x70, &[0x01], 0).ack);
        assert_eq!(told(&mut t), Some(0x01));
        assert_eq!(told(&mut t), None, "nothing new");
        i2c(&mut t, 0x70, &[0x01], 0);
        assert_eq!(told(&mut t), None, "the same channels again");
        i2c(&mut t, 0x70, &[0x01, 0x02], 0);
        assert_eq!(told(&mut t), Some(0x02), "the last byte counts");
    }

    #[test]
    fn a_read_returns_the_control_register() {
        let mut t = switch();
        i2c(&mut t, 0x70, &[0x03], 0);
        assert_eq!(i2c(&mut t, 0x70, &[], 2).data, [0x03, 0x03]);
        assert_eq!(t.state().unwrap().get("open"), Some("0,1"));
    }

    #[test]
    fn another_address_is_not_acknowledged() {
        let mut t = switch();
        assert!(!i2c(&mut t, 0x71, &[0x01], 0).ack);
        assert_eq!(t.state().unwrap().get("open"), Some("none"));
    }

    #[test]
    fn the_board_straps_its_address() {
        let mut t = Tca9548a::default();
        t.configure(&PartConfig { addr: 0x74, ..Default::default() });
        assert!(i2c(&mut t, 0x74, &[0x80], 0).ack);
    }
}
