/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

//! An OBD-II engine controller on a CAN bus: the node a scan tool talks to
//! through a car's diagnostic connector. README.md says what it models.

use esp_part::prelude::*;

/// The transceiver's pins, as the board wires them to the chip's TWAI pads.
const TXD: &str = "TXD";
const RXD: &str = "RXD";

/// ISO 15765-4 on an 11-bit bus: the functional request every controller
/// hears, this controller's own request identifier, and its answers'.
const FUNCTIONAL_REQUEST: u32 = 0x7DF;
const ENGINE_REQUEST: u32 = 0x7E0;
const ENGINE_RESPONSE: u32 = 0x7E8;

/// Service 01, "show current data", and its positive response.
const SHOW_CURRENT_DATA: u8 = 0x01;
const POSITIVE_RESPONSE: u8 = 0x40;

const PID_SUPPORTED_01_20: u8 = 0x00;
const PID_COOLANT_TEMP: u8 = 0x05;
const PID_ENGINE_RPM: u8 = 0x0C;
const PID_VEHICLE_SPEED: u8 = 0x0D;

/// The controller answers this long after a request ends: well inside the
/// 50 ms a scan tool allows (P2).
const ANSWER_AFTER_NS: u64 = 2_000_000;

struct Obd2 {
    txd: Option<u32>,
    rxd: Option<u32>,
    /// Whether the chip's controller is on the bus.
    rpm: f64,
    speed_kmh: f64,
    coolant_c: f64,
    /// Answers waiting to be sent, each with its start of frame.
    answers: Vec<(u64, CanFrame)>,
}

impl Default for Obd2 {
    fn default() -> Self {
        Self { txd: None, rxd: None, rpm: 850.0, speed_kmh: 0.0, coolant_c: 90.0, answers: Vec::new() }
    }
}

impl Obd2 {
    /// The data bytes of a PID, or `None` for one this controller has not.
    fn data(&self, pid: u8) -> Option<Vec<u8>> {
        match pid {
            // A bit for each PID from 0x01, the first in the top bit.
            PID_SUPPORTED_01_20 => {
                let bit = |pid: u8| 1u32 << (32 - u32::from(pid));
                Some((bit(PID_COOLANT_TEMP) | bit(PID_ENGINE_RPM) | bit(PID_VEHICLE_SPEED)).to_be_bytes().to_vec())
            }
            // Degrees Celsius, offset by 40.
            PID_COOLANT_TEMP => Some(vec![(self.coolant_c + 40.0).round().clamp(0.0, 255.0) as u8]),
            // Quarter revolutions per minute.
            PID_ENGINE_RPM => Some(((self.rpm * 4.0).round().clamp(0.0, 65535.0) as u16).to_be_bytes().to_vec()),
            PID_VEHICLE_SPEED => Some(vec![self.speed_kmh.round().clamp(0.0, 255.0) as u8]),
            _ => None,
        }
    }

    /// The answer to a request frame, if it is one this controller answers.
    fn answer(&self, request: &CanFrame) -> Option<CanFrame> {
        if request.extended || request.remote || request.fd {
            return None;
        }
        if request.id != FUNCTIONAL_REQUEST && request.id != ENGINE_REQUEST {
            return None;
        }
        // A single frame: its length, the service, the PID.
        let [len, service, pid, ..] = request.data[..] else { return None };
        if len != 2 || service != SHOW_CURRENT_DATA {
            return None;
        }
        let data = self.data(pid)?;
        let mut body = vec![2 + data.len() as u8, SHOW_CURRENT_DATA | POSITIVE_RESPONSE, pid];
        body.extend(data);
        // Padded to eight bytes, as ISO 15765-4 has it.
        body.resize(8, 0x00);
        Some(CanFrame { id: ENGINE_RESPONSE, data: body, ..CanFrame::default() })
    }
}

impl Device for Obd2 {
    const NAME: &'static str = "obd2";
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        self.txd = config.pins.get(TXD).copied();
        self.rxd = config.pins.get(RXD).copied();
    }

    fn claims(&self) -> Vec<Claim> {
        vec![can_bus(self.txd, self.rxd)]
    }

    fn on_can_bus(&mut self, bus: &TwaiBus) {
        if !bus.online {
            // A scan tool that left the bus hears no late answer.
            self.answers.clear();
        }
    }

    fn on_can_frame(&mut self, frame: &CanFrame, at_ns: u64) {
        if let Some(answer) = self.answer(frame) {
            self.answers.push((at_ns + ANSWER_AFTER_NS, answer));
        }
    }

    fn poll(&mut self, _now_ns: u64) -> Option<EmulatorMessage> {
        if self.answers.is_empty() {
            return None;
        }
        // The emulator holds each until its time.
        let (at_ns, frame) = self.answers.remove(0);
        Some(can_send(frame, at_ns))
    }

    fn on_input(&mut self, name: &str) {
        match set_value(name) {
            Some(("rpm", value)) => self.rpm = value.clamp(0.0, 16383.0),
            Some(("speed", value)) => self.speed_kmh = value.clamp(0.0, 255.0),
            Some(("coolant", value)) => self.coolant_c = value.clamp(-40.0, 215.0),
            _ => {} // Not a value this part has.
        }
    }

    fn state(&self) -> Option<State> {
        Some(State::new().set("rpm", self.rpm).set("speed", self.speed_kmh).set("coolant", self.coolant_c))
    }
}

esp_part::export_part!(Obd2, buffer = 256);

#[cfg(test)]
mod tests {
    use super::*;

    fn ecu() -> Obd2 {
        let mut ecu = Obd2::default();
        let pins = [(TXD.to_string(), 4), (RXD.to_string(), 5)].into();
        ecu.configure(&PartConfig { pins, ..Default::default() });
        ecu.on_can_bus(&TwaiBus { rx_pin: 5, online: true, bitrate: 500_000, ..TwaiBus::default() });
        ecu
    }

    fn request(id: u32, pid: u8) -> CanFrame {
        CanFrame { id, data: vec![2, SHOW_CURRENT_DATA, pid, 0, 0, 0, 0, 0], ..CanFrame::default() }
    }

    /// The frame the part sends next and its time, if it sends one.
    fn sent(ecu: &mut Obd2) -> Option<(u64, CanFrame)> {
        match ecu.poll(0)?.payload {
            Some(esp_part::Payload::TwaiRx(rx)) => {
                assert!(!rx.error);
                Some((0, rx.frame.unwrap()))
            }
            other => panic!("not a TwaiRx: {other:?}"),
        }
    }

    #[test]
    fn it_claims_the_bus_behind_its_transceiver() {
        let claims = ecu().claims();
        assert_eq!(claims.len(), 1);
        match &claims[0].what {
            Some(claim::What::Twai(t)) => assert_eq!((t.tx_pin, t.rx_pin, t.silent), (Some(4), Some(5), false)),
            other => panic!("not a TWAI claim: {other:?}"),
        }
    }

    #[test]
    fn the_engine_speed_comes_back_in_quarter_revolutions() {
        let mut ecu = ecu();
        ecu.on_input("set:rpm=3000");
        ecu.on_can_frame(&request(FUNCTIONAL_REQUEST, PID_ENGINE_RPM), 1_000);
        let msg = ecu.poll(0).unwrap();
        assert_eq!(msg.sim_time_ns, 1_000 + ANSWER_AFTER_NS, "after the controller's response time");
        let Some(esp_part::Payload::TwaiRx(rx)) = msg.payload else { panic!("not a TwaiRx") };
        let frame = rx.frame.unwrap();
        assert_eq!(frame.id, ENGINE_RESPONSE);
        // 3000 rpm is 12000 quarters: 0x2EE0.
        assert_eq!(frame.data, [4, 0x41, PID_ENGINE_RPM, 0x2E, 0xE0, 0, 0, 0]);
        assert!(ecu.poll(0).is_none(), "answered once");
    }

    #[test]
    fn it_says_which_pids_it_has_and_answers_each() {
        let mut ecu = ecu();
        ecu.on_can_frame(&request(ENGINE_REQUEST, PID_SUPPORTED_01_20), 0);
        // PIDs 0x05, 0x0C and 0x0D.
        assert_eq!(sent(&mut ecu).unwrap().1.data, [6, 0x41, 0x00, 0x08, 0x18, 0x00, 0x00, 0]);
        ecu.on_input("set:speed=88");
        ecu.on_input("set:coolant=-5");
        ecu.on_can_frame(&request(FUNCTIONAL_REQUEST, PID_VEHICLE_SPEED), 0);
        ecu.on_can_frame(&request(FUNCTIONAL_REQUEST, PID_COOLANT_TEMP), 0);
        assert_eq!(sent(&mut ecu).unwrap().1.data[..4], [3, 0x41, PID_VEHICLE_SPEED, 88]);
        assert_eq!(sent(&mut ecu).unwrap().1.data[..4], [3, 0x41, PID_COOLANT_TEMP, 35]);
    }

    #[test]
    fn what_is_not_a_request_for_it_gets_no_answer() {
        let mut ecu = ecu();
        // A PID it has not, another controller's identifier, another service,
        // an extended frame, a remote frame, a short frame.
        ecu.on_can_frame(&request(FUNCTIONAL_REQUEST, 0x2F), 0);
        ecu.on_can_frame(&request(0x7E1, PID_ENGINE_RPM), 0);
        ecu.on_can_frame(&CanFrame { data: vec![2, 0x09, 0x02], ..request(FUNCTIONAL_REQUEST, 0) }, 0);
        ecu.on_can_frame(&CanFrame { extended: true, ..request(FUNCTIONAL_REQUEST, PID_ENGINE_RPM) }, 0);
        ecu.on_can_frame(&CanFrame { remote: true, data: vec![], dlc: 8, ..request(FUNCTIONAL_REQUEST, 0) }, 0);
        ecu.on_can_frame(&CanFrame { data: vec![2, 1], ..request(FUNCTIONAL_REQUEST, 0) }, 0);
        assert!(ecu.poll(0).is_none());
    }

    #[test]
    fn a_scan_tool_that_leaves_the_bus_hears_nothing_later() {
        let mut ecu = ecu();
        ecu.on_can_frame(&request(FUNCTIONAL_REQUEST, PID_ENGINE_RPM), 0);
        ecu.on_can_bus(&TwaiBus { rx_pin: 5, online: false, ..TwaiBus::default() });
        assert!(ecu.poll(0).is_none());
    }

    #[test]
    fn its_values_are_set_and_shown_by_name() {
        let mut ecu = ecu();
        ecu.on_input("set:rpm=99999");
        ecu.on_input("set:nothing=1");
        ecu.on_input("press");
        assert_eq!(ecu.rpm, 16383.0, "the most two bytes of quarter revolutions hold");
        assert!(ecu.state().is_some());
    }
}
