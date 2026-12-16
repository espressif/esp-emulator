//! A 74HC595 8-bit shift register with output latches, written as a virtual
//! part.
//!
//! A part is a WebAssembly module that models a component wired to the chip's
//! pins. On SPI this one is a device the firmware only writes: the chip clocks
//! bytes in on SER with SRCLK, and RCLK, wired to the chip select, copies the
//! shift register to the outputs QA to QH when it rises at the end of the
//! transfer. It follows TI's datasheet SCLS041 (SN74HC595).
//!
//! Its serial out, QH′ (`QH_OUT` here), is what lets several share one chip
//! select: wired to the next one's SER, every byte clocked in pushes the
//! oldest one on. The board puts one's QH_OUT and the next one's SER on a net
//! only parts are on, and the part claims both: the emulator then asks it
//! what it shifts out while a transfer goes in, and hands that to the next.
//!
//! `Hc595` is the device and knows nothing about WebAssembly. The
//! `export_part!` line at the end makes it a part.

use esp_part::prelude::*;

/// The part's own names for its pins, TI's but for QH′. The board says
/// where each is, as `{ pins: { SER: 11, SRCLK: 12, RCLK: 10, QH_OUT: 68 } }`;
/// the next one in a chain has `SER: 68`.
const SER: &str = "SER";
const SRCLK: &str = "SRCLK";
const RCLK: &str = "RCLK";
const QH_OUT: &str = "QH_OUT";

#[derive(Default)]
struct Hc595 {
    /// Where the board wired each pin. `None` until the board says.
    ser: Option<u32>,
    srclk: Option<u32>,
    rclk: Option<u32>,
    qh_out: Option<u32>,
    /// The shift register: QH in bit 7, QA in bit 0.
    shift: u8,
    /// The storage register, which QA to QH show, in the same order.
    outputs: u8,
}

impl Device for Hc595 {
    const NAME: &'static str = "hc595";
    const ON_BUS: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        let pin = |name: &str| config.pins.get(name).copied();
        (self.ser, self.srclk, self.rclk, self.qh_out) = (pin(SER), pin(SRCLK), pin(RCLK), pin(QH_OUT));
    }

    /// The SPI device on RCLK's chip select. Chained after another, its SER
    /// is on a net, and so is its QH_OUT when another follows. With RCLK
    /// nowhere, it is on no chip select and claims nothing.
    fn claims(&self) -> Vec<Claim> {
        let Some(cs) = self.rclk else { return Vec::new() };
        let spi = SpiClaim {
            cs_pin: Some(cs),
            clk_pin: self.srclk,
            mosi_pin: self.ser,
            miso_pin: self.qh_out,
            ..Default::default()
        };
        vec![Claim { what: Some(claim::What::Spi(spi)) }]
    }

    /// Each byte clocked in pushes the register out of QH_OUT, most
    /// significant bit first unless the transfer says otherwise: what goes
    /// out is the register as it was, then every byte in but the last. RCLK
    /// rises when the transfer ends, unless the next one continues it, and
    /// the outputs take the register.
    fn on_bus(&mut self, request: &BusRequest) -> Option<BusReply> {
        let mut reply = BusReply { correlation_id: request.correlation_id, op: BusOp::Spi as i32, ..Default::default() };
        let Some(bus_request::Op::Spi(x)) = &request.op else { return Some(reply) };
        let order = |b: u8| if x.lsb_first { b.reverse_bits() } else { b };
        let clocked = x.tx.len().max(x.rx_len as usize);
        // A MOSI nobody drives reads high, as an undriven MISO does.
        let bytes_in = x.tx.iter().copied().chain(std::iter::repeat(0xFF)).take(clocked);
        let mut out = Vec::with_capacity(clocked);
        for b in bytes_in {
            out.push(order(self.shift));
            self.shift = order(b);
        }
        if !x.cs_keep_active {
            self.outputs = self.shift;
        }
        out.truncate(x.rx_len as usize);
        reply.data = out;
        reply.ack = true;
        Some(reply)
    }

    /// The outputs, QH first, as `0x3C`.
    fn state(&self) -> Option<State> {
        Some(State::new().set("outputs", format!("0x{:02X}", self.outputs)))
    }
}

esp_part::export_part!(Hc595);

// The device runs on the host too, so `cargo test` checks it without an
// emulator.
#[cfg(test)]
mod tests {
    use super::*;

    /// Wired as `pins` says.
    fn wired(pins: &[(&str, u32)]) -> Hc595 {
        let mut h = Hc595::default();
        let pins = pins.iter().map(|(n, p)| (n.to_string(), *p)).collect();
        h.configure(&PartConfig { pins, ..Default::default() });
        h
    }

    fn transfer(h: &mut Hc595, tx: &[u8], rx_len: u32, lsb_first: bool, cs_keep_active: bool) -> Vec<u8> {
        let x = SpiTransfer { tx: tx.to_vec(), rx_len, lsb_first, cs_keep_active, ..Default::default() };
        let reply = h.on_bus(&BusRequest { correlation_id: 1, op: Some(bus_request::Op::Spi(x)) }).unwrap();
        assert!(reply.ack);
        reply.data
    }

    fn outputs(h: &Hc595) -> String {
        h.state().unwrap().get("outputs").unwrap().to_string()
    }

    #[test]
    fn it_claims_the_chip_select_on_rclk_and_its_data_in_and_out() {
        let first = wired(&[(SER, 11), (SRCLK, 12), (RCLK, 10), (QH_OUT, 68)]);
        let spi = SpiClaim { cs_pin: Some(10), clk_pin: Some(12), mosi_pin: Some(11), miso_pin: Some(68), ..Default::default() };
        assert_eq!(first.claims(), [Claim { what: Some(claim::What::Spi(spi)) }]);
        assert!(wired(&[(SER, 11), (SRCLK, 12)]).claims().is_empty(), "no chip select, no claim");
    }

    #[test]
    fn the_outputs_take_the_last_byte_and_the_rest_goes_out() {
        let mut h = wired(&[(RCLK, 10)]);
        assert_eq!(transfer(&mut h, &[0xA5, 0x3C], 2, false, false), [0x00, 0xA5], "the old register, then the first");
        assert_eq!(outputs(&h), "0x3C");
        assert_eq!(transfer(&mut h, &[0x01], 0, false, false), Vec::<u8>::new(), "a write reads nothing");
        assert_eq!(outputs(&h), "0x01");
    }

    #[test]
    fn two_in_a_chain_take_the_bytes_in_turn() {
        let (mut sr1, mut sr2) = (wired(&[(RCLK, 10)]), wired(&[(RCLK, 10)]));
        let passed = transfer(&mut sr1, &[0xA5, 0x3C], 2, false, false);
        transfer(&mut sr2, &passed, 0, false, false);
        assert_eq!((outputs(&sr1), outputs(&sr2)), ("0x3C".into(), "0xA5".into()));
    }

    #[test]
    fn a_transfer_the_next_continues_latches_nothing_yet() {
        let mut h = wired(&[(RCLK, 10)]);
        transfer(&mut h, &[0x81], 0, false, true);
        assert_eq!(outputs(&h), "0x00", "RCLK has not risen");
        transfer(&mut h, &[0x42], 0, false, false);
        assert_eq!(outputs(&h), "0x42");
    }

    #[test]
    fn least_significant_bit_first_reaches_qh_first() {
        let mut h = wired(&[(RCLK, 10)]);
        transfer(&mut h, &[0x01], 0, true, false);
        assert_eq!(outputs(&h), "0x80", "the first bit in ends on QH");
        assert_eq!(transfer(&mut h, &[0x00], 1, true, false), [0x01], "and goes out first");
    }
}
