//! An Everest ES8311 mono audio codec, written as a virtual part that makes
//! a sound and hears one.
//!
//! The firmware sets it up over I2C as `esp_codec_dev`'s ES8311 driver does:
//! one register address, then that register's byte. What the chip sends on
//! I2S the codec plays through its DAC, at the DAC volume and mute the
//! firmware set and while the amplifier it feeds is enabled; what its
//! microphone hears it sends back. A host plays the one (`part_audio_out`)
//! and supplies the other (`part_audio_in`). README.md lists what it leaves
//! out.

use std::collections::VecDeque;
use std::f64::consts::TAU;

use esp_part::prelude::*;

const SCL: &str = "SCL";
const SDA: &str = "SDA";
/// The codec's serial data input (the chip transmits there) and output.
const DSDIN: &str = "DSDIN";
const ASDOUT: &str = "ASDOUT";
/// The enable of the amplifier the codec's output feeds, high for on. Left
/// out on a board whose amplifier is always on.
const PA: &str = "PA";

/// The address with the CE pin low. The board gives 0x19 with CE high.
const DEFAULT_ADDR: u32 = 0x18;

/// DAC mute (bits 6 and 5) and DAC volume: 0.5 dB a step, 0xBF is 0 dB.
const REG_DAC_MUTE: usize = 0x31;
const REG_DAC_VOLUME: usize = 0x32;
const DAC_MUTED: u8 = 0x60;
const VOLUME_0DB: i32 = 0xBF;
/// The chip's identity, read only.
const REG_ID1: usize = 0xFD;
const REG_ID2: usize = 0xFE;
const REG_VERSION: usize = 0xFF;

/// How much sound it keeps either way, in ms of the stream: sound nobody
/// collected, or heard late, is only delay, so the oldest goes past this.
const HELD_MS: u64 = 250;
/// What `state` describes: the peak of the last 100 ms played.
const WINDOW_NS: u64 = 100_000_000;
const SILENT_DBFS: i32 = -99;
/// How far ahead of emulated time the microphone's samples are kept.
const LEAD_NS: u64 = 50_000_000;
/// What of the shared buffer a message's own fields take.
const ENVELOPE: usize = 32;
/// The test tone's level.
const TONE_DBFS: f64 = -12.0;

struct Es8311 {
    scl: Option<u32>,
    sda: Option<u32>,
    addr: u32,
    dsdin: Option<u32>,
    asdout: Option<u32>,
    pa: Option<u32>,
    regs: [u8; 256],
    /// The register the last write addressed.
    ptr: u8,
    /// The amplifier enable's level, while a chip pin drives it.
    pa_high: bool,
    /// The stream the chip transmits, and the bytes of a frame cut in two.
    play: Option<audio::Frame>,
    rest: Vec<u8>,
    /// What the speaker played and no host has collected.
    held: VecDeque<i16>,
    /// The window being measured: its samples and peak; then the last whole
    /// window's level, and when sound last arrived.
    count: u32,
    peak: u32,
    level_dbfs: i32,
    played_ns: u64,
    /// The stream the chip receives, when it started and the frames sent.
    record: Option<audio::Frame>,
    start_ns: u64,
    sent: u64,
    /// What a host fed the microphone, and a test tone in its place.
    heard: VecDeque<i16>,
    tone_hz: u32,
    phase: f64,
    /// The last time it was told, to tell a chip reset by.
    last_ns: u64,
}

impl Default for Es8311 {
    fn default() -> Self {
        let mut regs = [0; 256];
        regs[REG_ID1] = 0x83;
        regs[REG_ID2] = 0x11;
        regs[REG_VERSION] = 0x00;
        Self {
            scl: None,
            sda: None,
            addr: DEFAULT_ADDR,
            dsdin: None,
            asdout: None,
            pa: None,
            regs,
            ptr: 0,
            pa_high: false,
            play: None,
            rest: Vec::new(),
            held: VecDeque::new(),
            count: 0,
            peak: 0,
            level_dbfs: SILENT_DBFS,
            played_ns: 0,
            record: None,
            start_ns: 0,
            sent: 0,
            heard: VecDeque::new(),
            tone_hz: 0,
            phase: 0.0,
            last_ns: 0,
        }
    }
}

/// Drop the oldest of `queue` past `HELD_MS` of sound at `rate_hz`.
fn keep_latest(queue: &mut VecDeque<i16>, rate_hz: u32) {
    let most = (u64::from(rate_hz) * HELD_MS / 1_000) as usize;
    let excess = queue.len().saturating_sub(most);
    queue.drain(..excess);
}

impl Es8311 {
    /// Emulated time, which a chip reset starts over: the streams went with
    /// the chip, and the next come after a format.
    fn at(&mut self, now_ns: u64) {
        if now_ns < self.last_ns {
            (self.play, self.record) = (None, None);
            self.rest.clear();
            self.held.clear();
            self.heard.clear();
            self.quiet();
        }
        self.last_ns = now_ns;
    }

    fn quiet(&mut self) {
        (self.count, self.peak, self.level_dbfs) = (0, 0, SILENT_DBFS);
    }

    /// The amplifier the output feeds is on, or the board has none to switch.
    fn amplifier_on(&self) -> bool {
        self.pa.is_none() || self.pa_high
    }

    fn muted(&self) -> bool {
        self.regs[REG_DAC_MUTE] & DAC_MUTED != 0
    }

    /// The DAC volume, in half decibels from 0 dB.
    fn volume_half_db(&self) -> i32 {
        i32::from(self.regs[REG_DAC_VOLUME]) - VOLUME_0DB
    }

    /// Whether anything reaches the speaker: not muted, and the amplifier on.
    fn audible(&self) -> bool {
        !self.muted() && self.amplifier_on()
    }

    /// One sample out of the speaker, 16 bits.
    fn speaker(&mut self, sample: i16, rate_hz: u32) {
        self.held.push_back(sample);
        self.peak = self.peak.max(u32::from(sample.unsigned_abs()));
        self.count += 1;
        if u64::from(self.count) * 1_000_000_000 >= WINDOW_NS * u64::from(rate_hz) {
            self.level_dbfs = match self.peak {
                0 => SILENT_DBFS,
                peak => (20.0 * (f64::from(peak) / 32768.0).log10()).round() as i32,
            };
            (self.count, self.peak) = (0, 0);
        }
    }

    /// `frames` of what the microphone hears, the same in every slot.
    fn microphone(&mut self, frame: audio::Frame, frames: usize) -> Vec<u8> {
        let mut pcm = vec![0; frames * frame.bytes()];
        let peak = 32767.0 * 10f64.powf(TONE_DBFS / 20.0);
        // A tone above half the rate would come out at another pitch.
        let step = f64::from(self.tone_hz.min(frame.rate_hz / 2)) / f64::from(frame.rate_hz);
        for f in pcm.chunks_exact_mut(frame.bytes()) {
            let sample = if self.tone_hz > 0 {
                self.phase = (self.phase + step).fract();
                (peak * (self.phase * TAU).sin()) as i16
            } else {
                // A feed that ran dry is a quiet room.
                self.heard.pop_front().unwrap_or(0)
            };
            for slot in 0..frame.slots {
                frame.write(f, slot, i32::from(sample) << 16);
            }
        }
        pcm
    }
}

impl Device for Es8311 {
    const NAME: &'static str = "es8311";
    const ON_BUS: bool = true;
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        let pin = |name: &str| config.pins.get(name).copied();
        (self.scl, self.sda) = (pin(SCL), pin(SDA));
        // PA on a net from 64 up is unconnected: the part reads a level only
        // from a chip pin.
        (self.dsdin, self.asdout, self.pa) = (pin(DSDIN), pin(ASDOUT), pin(PA).filter(|&p| p < 64));
        self.addr = if config.addr == 0 { DEFAULT_ADDR } else { config.addr };
    }

    fn claims(&self) -> Vec<Claim> {
        let i2c = I2cClaim { addr: self.addr, scl_pin: self.scl, sda_pin: self.sda };
        let mut claims = vec![Claim { what: Some(claim::What::I2c(i2c)) }];
        if self.dsdin.is_some() || self.asdout.is_some() {
            claims.push(i2s(self.dsdin, self.asdout));
        }
        claims
    }

    fn on_pins(&mut self, levels: u64, now_ns: u64) {
        self.at(now_ns);
        if let Some(pa) = self.pa.and_then(|pa| levels.checked_shr(pa)) {
            self.pa_high = pa & 1 == 1;
        }
    }

    /// A write's first byte is the register address and the rest is stored
    /// from there; a read goes on from the address.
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
                if usize::from(self.ptr) < REG_ID1 {
                    self.regs[usize::from(self.ptr)] = *byte;
                }
                self.ptr = self.ptr.wrapping_add(1);
            }
        }
        reply.ack = true;
        reply.data = (0..i2c.read_len).map(|i| self.regs[usize::from(self.ptr.wrapping_add(i as u8))]).collect();
        Some(reply)
    }

    fn on_i2s_format(&mut self, format: &I2sFormat, at_ns: u64) {
        self.at(at_ns);
        let frame = audio::Frame::of(format);
        if format.receive {
            if frame.map(|f| f.rate_hz) != self.record.map(|f| f.rate_hz) {
                // What was heard at the old rate would come out at the wrong pitch.
                self.heard.clear();
            }
            (self.record, self.start_ns, self.sent) = (frame, at_ns, 0);
        } else {
            if frame.map(|f| f.rate_hz) != self.play.map(|f| f.rate_hz) {
                // Samples at the old rate would play at the wrong pitch.
                self.held.clear();
            }
            self.play = frame;
            self.rest.clear();
        }
    }

    /// What the chip transmits: the left slot through the DAC, since the
    /// codec is mono, at the volume the firmware set.
    fn on_i2s_out(&mut self, pcm: &[u8], at_ns: u64) {
        self.at(at_ns);
        let Some(frame) = self.play else { return };
        self.played_ns = at_ns;
        let gain = if self.audible() { 10f64.powf(f64::from(self.volume_half_db()) / 40.0) } else { 0.0 };
        let mut bytes = std::mem::take(&mut self.rest);
        bytes.extend_from_slice(pcm);
        let whole = bytes.len() - bytes.len() % frame.bytes();
        for f in bytes[..whole].chunks_exact(frame.bytes()) {
            let sample = f64::from(frame.read(f, 0) >> 16) * gain;
            self.speaker(sample.clamp(-32768.0, 32767.0) as i16, frame.rate_hz);
        }
        self.rest = bytes.split_off(whole);
        keep_latest(&mut self.held, frame.rate_hz);
    }

    /// The microphone's samples, kept a little ahead of emulated time.
    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        self.at(now_ns);
        if now_ns.saturating_sub(self.played_ns) > 2 * WINDOW_NS {
            self.quiet();
        }
        let frame = self.record?;
        self.asdout?;
        // Behind, after a long jump between two polls: samples for a time
        // already past would only add delay.
        let sent_ns = (u128::from(self.sent) * 1_000_000_000 / u128::from(frame.rate_hz)) as u64;
        if self.start_ns + sent_ns < now_ns {
            (self.start_ns, self.sent) = (now_ns, 0);
        }
        let due = frame.frames_in(now_ns + LEAD_NS - self.start_ns);
        let room = ((PART_BUFFER - ENVELOPE) / frame.bytes()) as u64;
        let frames = due.saturating_sub(self.sent).min(room);
        if frames == 0 {
            return None;
        }
        let pcm = self.microphone(frame, frames as usize);
        self.sent += frames;
        Some(samples(&pcm, now_ns))
    }

    /// `set:tone-hz=<Hz>` puts a test tone on the microphone in place of
    /// what a host feeds it; 0 takes it off.
    fn on_input(&mut self, name: &str) {
        if let Some(("tone-hz", hz)) = set_value(name) {
            self.tone_hz = hz.round().clamp(0.0, 20_000.0) as u32;
        }
    }

    fn audio_out(&mut self, out: &mut [u8]) -> usize {
        let n = self.held.len().min(out.len() / 2);
        for (pair, sample) in out.chunks_exact_mut(2).zip(self.held.drain(..n)) {
            pair.copy_from_slice(&sample.to_le_bytes());
        }
        2 * n
    }

    fn audio_in(&mut self, pcm: &[u8]) {
        let Some(frame) = self.record else { return };
        self.heard.extend(pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        keep_latest(&mut self.heard, frame.rate_hz);
    }

    fn audio_rate(&self, receive: bool) -> u32 {
        let frame = if receive { self.record } else { self.play };
        frame.map_or(0, |f| f.rate_hz)
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("playing", self.level_dbfs > SILENT_DBFS)
                .set("level-dbfs", self.level_dbfs)
                .set("volume-db", f64::from(self.volume_half_db()) / 2.0)
                .set("muted", self.muted())
                .set("amplifier", self.amplifier_on())
                .set("play-hz", self.audio_rate(false))
                .set("record-hz", self.audio_rate(true))
                .set("tone-hz", self.tone_hz),
        )
    }
}

// A host hands over what the chip transmits 4096 bytes at a time, and what
// the microphone supplies is at most the buffer less the message's fields.
esp_part::export_part!(Es8311, buffer = 16384, hears, sounds);

#[cfg(test)]
mod tests {
    use super::*;
    use esp_part::Payload;

    const RATE: u32 = 16_000;

    fn codec(pa: bool) -> Es8311 {
        let mut c = Es8311::default();
        let mut pins = vec![(SCL, 3), (SDA, 56), (DSDIN, 52), (ASDOUT, 40)];
        if pa {
            pins.push((PA, 45));
        }
        let pins = pins.iter().map(|(n, p)| (n.to_string(), *p)).collect();
        c.configure(&PartConfig { pins, addr: 0x19, ..Default::default() });
        c
    }

    fn i2c(c: &mut Es8311, write: &[u8], read_len: u32) -> Vec<u8> {
        let t = I2cTransaction { addr: 0x19, write: write.to_vec(), read_len, ..Default::default() };
        let reply = c.on_bus(&BusRequest { op: Some(bus_request::Op::I2c(t)), ..Default::default() }).unwrap();
        assert!(reply.ack);
        reply.data
    }

    fn format(receive: bool) -> I2sFormat {
        I2sFormat { receive, sample_rate_hz: RATE, channels: 2, bits: 16 }
    }

    /// `ms` of a full-scale square wave on the left slot.
    fn square(ms: usize) -> Vec<u8> {
        let frame = audio::Frame::of(&format(false)).unwrap();
        let mut pcm = vec![0; 16 * ms * frame.bytes()];
        for (n, f) in pcm.chunks_exact_mut(frame.bytes()).enumerate() {
            frame.write(f, 0, if n / 8 % 2 == 0 { i32::MAX } else { i32::MIN });
        }
        pcm
    }

    fn played(c: &mut Es8311) -> Vec<i16> {
        let mut out = vec![0; 8192];
        let n = c.audio_out(&mut out);
        out[..n].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
    }

    #[test]
    fn its_registers_read_back_and_its_identity_is_fixed() {
        let mut c = codec(false);
        i2c(&mut c, &[0x09, 0x0C, 0x0D], 0);
        assert_eq!(i2c(&mut c, &[0x09], 2), [0x0C, 0x0D]);
        i2c(&mut c, &[0xFD, 0x00], 0);
        assert_eq!(i2c(&mut c, &[0xFD], 2), [0x83, 0x11]);
        assert_eq!(c.claims().len(), 2);
    }

    #[test]
    fn it_plays_at_the_volume_the_firmware_set() {
        let mut c = codec(false);
        i2c(&mut c, &[REG_DAC_VOLUME as u8, 0xBF], 0);
        c.on_i2s_format(&format(false), 0);
        c.on_i2s_out(&square(100), 1_000);
        let out = played(&mut c);
        assert_eq!(out.len(), 1600);
        assert_eq!((out[0], out[8]), (32767, -32768));
        let state = c.state().unwrap();
        assert_eq!((state.get("playing"), state.get("level-dbfs"), state.get("volume-db")), (Some("true"), Some("0"), Some("0")));

        // 12 dB down is a quarter of the amplitude.
        i2c(&mut c, &[REG_DAC_VOLUME as u8, 0xBF - 24], 0);
        c.on_i2s_out(&square(10), 2_000);
        assert!((played(&mut c)[0] - 8231).abs() <= 2);
    }

    #[test]
    fn mute_and_the_amplifier_enable_silence_it() {
        let mut c = codec(true);
        i2c(&mut c, &[REG_DAC_VOLUME as u8, 0xBF], 0);
        c.on_i2s_format(&format(false), 0);
        c.on_i2s_out(&square(10), 1_000);
        assert!(played(&mut c).iter().all(|s| *s == 0), "the amplifier is off");
        c.on_pins(1 << 45, 2_000);
        c.on_i2s_out(&square(10), 3_000);
        assert!(played(&mut c).iter().any(|s| *s != 0));
        i2c(&mut c, &[REG_DAC_MUTE as u8, DAC_MUTED], 0);
        c.on_i2s_out(&square(10), 4_000);
        assert!(played(&mut c).iter().all(|s| *s == 0), "muted");
    }

    #[test]
    fn the_microphone_sends_what_it_was_fed_then_silence() {
        let mut c = codec(false);
        assert!(c.poll(0).is_none(), "nothing before the chip receives");
        c.on_i2s_format(&format(true), 1_000);
        c.audio_in(&[0x34, 0x12, 0xCC, 0xED]);
        let Some(Payload::I2sIn(sent)) = c.poll(1_000).and_then(|m| m.payload) else { panic!("samples") };
        // 50 ms ahead at 16 kHz, stereo 16-bit, the sample in both slots.
        assert_eq!(sent.pcm.len(), 800 * 4);
        assert_eq!(sent.pcm[..8], [0x34, 0x12, 0x34, 0x12, 0xCC, 0xED, 0xCC, 0xED]);
        assert!(sent.pcm[8..].iter().all(|b| *b == 0));
        assert!(c.poll(1_000).is_none(), "nothing more is due yet");
        assert_eq!(c.audio_rate(true), RATE);
    }

    #[test]
    fn a_test_tone_takes_the_microphones_place() {
        let mut c = codec(false);
        c.on_i2s_format(&format(true), 0);
        c.on_input("set:tone-hz=1000");
        let Some(Payload::I2sIn(sent)) = c.poll(0).and_then(|m| m.payload) else { panic!("samples") };
        let peak = sent.pcm.chunks_exact(4).map(|f| i16::from_le_bytes([f[0], f[1]]).unsigned_abs()).max().unwrap();
        assert!((8000..8400).contains(&peak), "-12 dBFS, got {peak}");
    }

    #[test]
    fn a_chip_reset_ends_both_streams() {
        let mut c = codec(false);
        c.on_i2s_format(&format(false), 5_000_000);
        c.on_i2s_format(&format(true), 5_000_000);
        c.on_pins(0, 1_000);
        assert_eq!((c.audio_rate(false), c.audio_rate(true)), (0, 0));
        assert!(c.poll(2_000).is_none());
    }

    #[test]
    fn on_a_net_its_amplifier_enable_is_as_unwired() {
        let mut c = Es8311::default();
        let pins = [(SCL, 3), (SDA, 56), (DSDIN, 52), (ASDOUT, 40), (PA, 64)];
        let pins = pins.iter().map(|(n, p)| (n.to_string(), *p)).collect();
        c.configure(&PartConfig { pins, addr: 0x19, ..Default::default() });
        // GPIO 0 low, the bit a shift by 64 wraps to, switches nothing off.
        c.on_pins(0, 0);
        assert!(c.amplifier_on());
    }
}
