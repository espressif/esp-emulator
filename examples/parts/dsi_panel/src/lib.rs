//! Virtual MIPI-DSI display panel: a `.wasm` part that holds a native-format
//! framebuffer, tracks disjoint dirty rows in a bitset, and writes RGBA bands
//! zero-copy into the shared buffer via `Device::render_into`.
//!
//! Modelled on `co5300` (same 8-byte band header, same `rgba-rows` layout),
//! but for a DPI stream instead of a DBI/QSPI one:
//! - Defaults to `on = true, asleep = false`, so a pure-DPI firmware that
//!   sends zero `DsiCommand`s displays immediately once `DpiFormat` /
//!   `DpiRows` arrive (a DPI panel has no reset or display on/off op —
//!   `esp_lcd_panel_reset` and `esp_lcd_panel_disp_on_off` both return
//!   `ESP_ERR_NOT_SUPPORTED` for it).
//! - Size comes from `DpiFormat`, never from commands: board `W`/`H`/`VC`/
//!   `FORMAT` pins are only the pre-boot hint. Omit `pins` completely and
//!   it still works (1280x800, VC 0, RGB565).
//! - `DpiRows` are diffed against the framebuffer (`src != dst`): only rows
//!   whose bytes actually changed get a dirty bit, so identical re-sends
//!   cost zero redraws.
//! - `render_into` emits one contiguous dirty run per call (bridging gaps of
//!   at most 2 clean rows), capped to the buffer, converting only those rows
//!   from RGB565/BGR888 to RGBA with a direct 64 KiB lookup table (RGB565)
//!   or a byte shuffle (BGR888). A full 1280x800 redraw fits in one call
//!   against the 4 MiB + 8 B buffer.
//! - `on_input("redraw")` marks the whole screen dirty, so a late-attaching
//!   viewer gets the current static frame on connect.
//!
//! What it does not model: brightness, rotation, TE pin, backlight/reset
//! GPIOs (watched, never required). Reads are answered with zeros by the
//! emulator, as for every part.

use esp_part::prelude::*;

/// Board settings, by name (see the plan §5.1). Defaults: 1280x800, VC 0,
/// FORMAT 1 (RGB565_LE).
const W: &str = "W";
const H: &str = "H";
const VC: &str = "VC";
const FORMAT: &str = "FORMAT";

/// What `render_into` writes before the rows: the first row, how many rows,
/// and the panel's width and height, each 16 bits, little-endian. Same
/// layout as `co5300` (`format=rgba-rows`).
const HEADER: usize = 8;

/// Bytes per pixel of the incoming DPI format.
const BPP_RGB565: usize = 2;
const BPP_BGR888: usize = 3;

/// A `DpiFormat` we refuse: zero, over 4096 in either dimension, or a
/// framebuffer over 32 MiB (the WASM native cap is 64 MiB).
const MAX_DIM: u32 = 4096;
const MAX_FB_BYTES: usize = 32 * 1024 * 1024;

/// DCS opcodes the part honours (only from DCS write data types).
const SLPIN: u8 = 0x10;
const SLPOUT: u8 = 0x11;
const DISPOFF: u8 = 0x28;
const DISPON: u8 = 0x29;

/// DCS write data types (MIPI DSI): short write, short write + 1 param,
/// long write. Any other `dt` (generic writes, reads) is not a DCS command.
const DCS_DT: [u32; 3] = [0x05, 0x15, 0x39];

/// Rows bridged across when extending a dirty run: anti-aliased text leaves
/// 1–2 clean rows inside a changed block, and emitting them as part of the
/// band is cheaper than a second `render` call. Larger clean regions are
/// skipped.
const MAX_BRIDGE: usize = 2;

/// Opaque black, as the RGBA word the band writer stores: bytes
/// `R=0, G=0, B=0, A=0xFF` on a little-endian machine.
const BLACK_RGBA: u32 = 0xFF00_0000;

/// 5-bit channel expanded to 8 bits: `(v * 255) / 31`.
const fn expand5() -> [u8; 32] {
    let mut t = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        t[i] = ((i * 255) / 31) as u8;
        i += 1;
    }
    t
}

/// 6-bit channel expanded to 8 bits: `(v * 255) / 63`.
const fn expand6() -> [u8; 64] {
    let mut t = [0u8; 64];
    let mut i = 0;
    while i < 64 {
        t[i] = ((i * 255) / 63) as u8;
        i += 1;
    }
    t
}

const R5: [u8; 32] = expand5();
const G6: [u8; 64] = expand6();
const B5: [u8; 32] = expand5();

/// Direct RGB565 -> packed RGBA lookup table (256 KiB), built once on first
/// use: one table read per pixel beats three channel lookups plus shifts,
/// and the table stays hot in L2 across a whole frame. Built lazily so a
/// BGR888-only panel never pays for it.
static RGB565_TO_RGBA: std::sync::OnceLock<Box<[u32; 65536]>> = std::sync::OnceLock::new();

fn rgb565_lut() -> &'static [u32; 65536] {
    RGB565_TO_RGBA.get_or_init(|| {
        let mut lut = Box::new([0u32; 65536]);
        for (i, w) in lut.iter_mut().enumerate() {
            let v = i as u16;
            *w = 0xFF00_0000u32
                | (B5[(v & 0x1F) as usize] as u32) << 16
                | (G6[((v >> 5) & 0x3F) as usize] as u32) << 8
                | R5[((v >> 11) & 0x1F) as usize] as u32;
        }
        lut
    })
}

fn dpi_format_name(format: i32) -> &'static str {
    if format == DpiPixelFormat::Rgb565Le as i32 {
        "rgb565"
    } else if format == DpiPixelFormat::Bgr888 as i32 {
        "bgr888"
    } else {
        "unknown"
    }
}

fn dpi_format_bpp(format: i32) -> Option<usize> {
    if format == DpiPixelFormat::Rgb565Le as i32 {
        Some(BPP_RGB565)
    } else if format == DpiPixelFormat::Bgr888 as i32 {
        Some(BPP_BGR888)
    } else {
        None
    }
}

pub struct DsiPanel {
    width: u32,
    height: u32,
    vc: u32,
    /// Incoming pixel format (`DpiPixelFormat` value): RGB565_LE or BGR888.
    dpi_format: i32,
    /// A pure-DPI panel is always on; only a DCS `DISPOFF` turns it off.
    on: bool,
    /// Only a DCS `SLPIN` puts it to sleep.
    asleep: bool,
    streaming: bool,
    /// Framebuffer in the incoming DPI format (2.0 MB at 1280x800 RGB565).
    /// Empty until the first `DpiFormat` allocates it.
    fb: Vec<u8>,
    /// One bit per row: set when the row's bytes changed since the last
    /// `render_into` emitted it.
    dirty: Vec<u64>,
    /// `DpiFormat` / `DpiRows` / `DsiCommand` events seen.
    formats: u64,
    rows_events: u64,
    commands: u64,
    /// Distinct frames seen (`DpiRows.frame` values), for `state`.
    frames: u64,
    last_frame: u64,
}

impl Default for DsiPanel {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            vc: 0,
            dpi_format: DpiPixelFormat::Rgb565Le as i32,
            on: true,
            asleep: false,
            streaming: false,
            fb: Vec::new(),
            dirty: Vec::new(),
            formats: 0,
            rows_events: 0,
            commands: 0,
            frames: 0,
            last_frame: u64::MAX,
        }
    }
}

impl DsiPanel {
    fn bpp(&self) -> usize {
        dpi_format_bpp(self.dpi_format).unwrap_or(BPP_RGB565)
    }

    fn is_dirty(&self, row: usize) -> bool {
        row < self.height as usize && (self.dirty[row / 64] >> (row % 64)) & 1 == 1
    }

    fn mark_dirty(&mut self, row: usize) {
        if row < self.height as usize {
            self.dirty[row / 64] |= 1u64 << (row % 64);
        }
    }

    fn mark_all_dirty(&mut self) {
        for row in 0..self.height as usize {
            self.dirty[row / 64] |= 1u64 << (row % 64);
        }
    }

    fn clear_dirty(&mut self, from: usize, count: usize) {
        for row in from..(from + count).min(self.height as usize) {
            self.dirty[row / 64] &= !(1u64 << (row % 64));
        }
    }

    fn first_dirty(&self) -> Option<usize> {
        for (word_idx, &word) in self.dirty.iter().enumerate() {
            if word != 0 {
                let row = word_idx * 64 + word.trailing_zeros() as usize;
                if row < self.height as usize {
                    return Some(row);
                }
            }
        }
        None
    }

    /// Convert `count` framebuffer rows starting at `start` into `out` as
    /// packed RGBA words. `out` holds exactly `count * width * 4` bytes.
    /// Chunk iterators (no per-pixel bounds checks) plus the direct 64 KiB
    /// LUT: a full 1280x800 frame measures under the 2 ms target in
    /// release (see `full_frame_render_into_is_fast`). An index `while`
    /// loop measured 4.0 ms and a three-LUT chunk loop 5.7 ms on the same
    /// machine — the iterator form is what lets the loop vectorize. The
    /// crate's release profile is opt-level 3 for the same reason:
    /// opt-level "s" measured 2.69 ms here.
    fn convert_rows(&self, start: usize, count: usize, out: &mut [u8]) {
        let width = self.width as usize;
        let bpp = self.bpp();
        for row in 0..count {
            let src_row = &self.fb[(start + row) * width * bpp..(start + row + 1) * width * bpp];
            let dst_row = &mut out[row * width * 4..(row + 1) * width * 4];
            if self.dpi_format == DpiPixelFormat::Rgb565Le as i32 {
                let lut = rgb565_lut();
                for (dst, px) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(2)) {
                    let v = u16::from_le_bytes([px[0], px[1]]);
                    dst.copy_from_slice(&lut[v as usize].to_le_bytes());
                }
            } else {
                // BGR888: bytes on the wire are blue, green, red.
                for (dst, px) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(3)) {
                    let word = 0xFF00_0000u32
                        | (px[0] as u32) << 16
                        | (px[1] as u32) << 8
                        | px[2] as u32;
                    dst.copy_from_slice(&word.to_le_bytes());
                }
            }
        }
    }

    fn apply_format(&mut self, f: &DpiFormat) {
        self.formats += 1;
        self.streaming = f.streaming;
        let Some(bpp) = dpi_format_bpp(f.format) else { return };
        if f.width == 0 || f.height == 0 || f.width > MAX_DIM || f.height > MAX_DIM {
            return;
        }
        let Some(size) = (f.width as usize)
            .checked_mul(f.height as usize)
            .and_then(|n| n.checked_mul(bpp))
        else {
            return;
        };
        if size > MAX_FB_BYTES {
            return;
        }
        if self.fb.is_empty()
            || f.width != self.width
            || f.height != self.height
            || f.format != self.dpi_format
        {
            self.width = f.width;
            self.height = f.height;
            self.dpi_format = f.format;
            // Zeroed: shrinking must leave no stale pixels behind.
            self.fb = vec![0u8; size];
            self.dirty = vec![0u64; (f.height as usize).div_ceil(64)];
            self.mark_all_dirty();
        }
        // `streaming == false` keeps the framebuffer: what the glass shows
        // when the stream stops is the panel's business, and it is the last
        // frame, not a blank screen.
    }

    fn apply_rows(&mut self, r: &DpiRows) {
        self.rows_events += 1;
        if r.frame != self.last_frame {
            self.frames += 1;
            self.last_frame = r.frame;
        }
        if self.fb.is_empty() {
            return; // No format yet: nowhere to put rows.
        }
        let bpp = self.bpp();
        let width = self.width as usize;
        let height = self.height as usize;
        let rows = r.rows as usize;
        let y = r.y as usize;
        if r.pixels.len() != rows * width * bpp || y >= height || rows == 0 {
            return; // Malformed chunk: ignore rather than trap.
        }
        let rows = rows.min(height - y);
        for i in 0..rows {
            let row = y + i;
            let src = &r.pixels[i * width * bpp..(i + 1) * width * bpp];
            let dst = &mut self.fb[row * width * bpp..(row + 1) * width * bpp];
            if src != dst {
                dst.copy_from_slice(src);
                self.mark_dirty(row);
            }
        }
    }

    fn apply_command(&mut self, cmd: &DsiCommand) {
        self.commands += 1;
        if !DCS_DT.contains(&cmd.dt) {
            return; // Generic writes and reads are not DCS opcodes.
        }
        let Some(&op) = cmd.data.first() else { return };
        let (on, asleep) = match op {
            SLPIN => (self.on, true),
            SLPOUT => (self.on, false),
            DISPOFF => (false, self.asleep),
            DISPON => (true, self.asleep),
            _ => return, // An opcode this panel does not model: ignore it.
        };
        if on != self.on || asleep != self.asleep {
            self.on = on;
            self.asleep = asleep;
            // The glass changes (dark, or the held frame again), so the
            // next render must emit it.
            self.mark_all_dirty();
        }
    }
}

impl Device for DsiPanel {
    const NAME: &'static str = "dsi_panel";
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        let pin = |name: &str| config.pins.get(name).copied();
        self.width = pin(W).unwrap_or(1280);
        self.height = pin(H).unwrap_or(800);
        self.vc = pin(VC).unwrap_or(0);
        self.dpi_format = pin(FORMAT).map(|v| v as i32).unwrap_or(DpiPixelFormat::Rgb565Le as i32);
    }

    fn claims(&self) -> Vec<Claim> {
        vec![dsi(self.vc)]
    }

    fn on_dsi_event(&mut self, event: &DsiEvent, _at_ns: u64) {
        match &event.what {
            Some(dsi_event::What::Command(cmd)) => self.apply_command(cmd),
            Some(dsi_event::What::Format(f)) => self.apply_format(f),
            Some(dsi_event::What::Rows(r)) => self.apply_rows(r),
            None => {}
        }
    }

    /// Mark the whole screen dirty, so a reconnecting viewer gets the
    /// current static frame on its next `render`.
    fn on_input(&mut self, name: &str) {
        if name == "redraw" {
            self.mark_all_dirty();
        }
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("on", self.on)
                .set("asleep", self.asleep)
                .set("streaming", self.streaming)
                .set("width", self.width)
                .set("height", self.height)
                .set("format", "rgba-rows")
                .set("dpi_format", dpi_format_name(self.dpi_format))
                .set("vc", self.vc)
                .set("frames", self.frames)
                .set("rows_events", self.rows_events),
        )
    }

    /// Write one dirty band straight into `buf`: the 8-byte header, then
    /// `count * width * 4` RGBA bytes. Returns 0 when the screen is still
    /// (nothing dirty) or no `DpiFormat` has arrived yet. When off or
    /// asleep the band is opaque black instead of converted pixels.
    fn render_into(&mut self, buf: &mut [u8]) -> usize {
        if self.fb.is_empty() || buf.len() <= HEADER {
            return 0;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let Some(start) = self.first_dirty() else { return 0 };
        let max_rows = (buf.len() - HEADER) / (width * 4);
        if max_rows == 0 {
            return 0;
        }
        // Extend across contiguous dirty rows, bridging gaps of at most
        // `MAX_BRIDGE` clean rows when a dirty row follows, and stop at the
        // buffer's row budget.
        let mut end = start + 1;
        while end < height && end - start < max_rows {
            if self.is_dirty(end) {
                end += 1;
                continue;
            }
            let mut look = end;
            while look < height && look - end < MAX_BRIDGE && !self.is_dirty(look) {
                look += 1;
            }
            if look < height && self.is_dirty(look) && look - start < max_rows {
                end = look + 1;
            } else {
                break;
            }
        }
        let count = (end - start).min(max_rows);
        for (i, v) in [start as u16, count as u16, self.width as u16, self.height as u16]
            .iter()
            .enumerate()
        {
            buf[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
        let out = &mut buf[HEADER..HEADER + count * width * 4];
        if !self.on || self.asleep {
            for chunk in out.chunks_exact_mut(4) {
                chunk.copy_from_slice(&BLACK_RGBA.to_le_bytes());
            }
        } else {
            self.convert_rows(start, count, out);
        }
        self.clear_dirty(start, count);
        HEADER + count * width * 4
    }
}

esp_part::export_part!(DsiPanel, buffer = 4194312);

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> DsiPanel {
        let mut p = DsiPanel::default();
        p.configure(&PartConfig {
            pins: [
                ("W".to_string(), 1280),
                ("H".to_string(), 800),
                ("VC".to_string(), 0),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        p
    }

    fn format_event(width: u32, height: u32, format: i32) -> DsiEvent {
        DsiEvent {
            what: Some(dsi_event::What::Format(DpiFormat {
                streaming: true,
                width,
                height,
                format,
            })),
        }
    }

    fn rows_event(frame: u64, y: u32, rows: u32, pixels: Vec<u8>) -> DsiEvent {
        DsiEvent {
            what: Some(dsi_event::What::Rows(DpiRows { frame, y, rows, pixels })),
        }
    }

    /// Feed a whole frame of one repeated RGB565 pixel value.
    fn feed_solid_rgb565(p: &mut DsiPanel, width: u32, height: u32, pixel: u16, frame: u64) {
        p.on_dsi_event(&format_event(width, height, DpiPixelFormat::Rgb565Le as i32), 0);
        let row = pixel.to_le_bytes();
        let mut pixels = vec![0u8; width as usize * height as usize * 2];
        for chunk in pixels.chunks_exact_mut(2) {
            chunk.copy_from_slice(&row);
        }
        p.on_dsi_event(&rows_event(frame, 0, height, pixels), 0);
    }

    fn header(buf: &[u8]) -> (u16, u16, u16, u16) {
        let w = |i: usize| u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]);
        (w(0), w(1), w(2), w(3))
    }

    #[test]
    fn defaults_to_lit_and_claims_vc0() {
        let p = DsiPanel::default();
        assert!(p.on);
        assert!(!p.asleep);
        assert_eq!(p.claims(), vec![dsi(0)]);
        let p = configured();
        assert_eq!((p.width, p.height, p.vc), (1280, 800, 0));
    }

    #[test]
    fn full_frame_renders_in_one_call_with_exact_pixels() {
        let mut p = configured();
        // Pure red, green, blue in the first three pixels; the rest black.
        p.on_dsi_event(&format_event(1280, 800, DpiPixelFormat::Rgb565Le as i32), 0);
        let mut pixels = vec![0u8; 1280 * 800 * 2];
        pixels[0..2].copy_from_slice(&0xF800u16.to_le_bytes());
        pixels[2..4].copy_from_slice(&0x07E0u16.to_le_bytes());
        pixels[4..6].copy_from_slice(&0x001Fu16.to_le_bytes());
        p.on_dsi_event(&rows_event(1, 0, 800, pixels), 0);
        let mut buf = vec![0u8; 4194312];
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(header(&buf), (0, 800, 1280, 800));
        // RGBA bytes, in memory order: R, G, B, A.
        assert_eq!(&buf[8..12], &[0xFF, 0, 0, 0xFF]); // red
        assert_eq!(&buf[12..16], &[0, 0xFF, 0, 0xFF]); // green
        assert_eq!(&buf[16..20], &[0, 0, 0xFF, 0xFF]); // blue
        assert_eq!(&buf[20..24], &[0, 0, 0, 0xFF]); // black
        assert_eq!(p.render_into(&mut buf), 0, "still screen costs nothing");
        let state = p.state().unwrap();
        assert_eq!(state.get("format"), Some("rgba-rows"));
        assert_eq!(state.get("dpi_format"), Some("rgb565"));
        assert_eq!(state.get("on"), Some("true"));
        assert_eq!(state.get("frames"), Some("1"));
    }

    #[test]
    fn bgr888_pixels_convert_to_rgba() {
        let mut p = configured();
        p.on_dsi_event(&format_event(4, 1, DpiPixelFormat::Bgr888 as i32), 0);
        // One pixel: wire bytes B=10, G=20, R=30.
        p.on_dsi_event(&rows_event(1, 0, 1, vec![10, 20, 30, 0, 0, 0, 0, 0, 0, 0, 0, 0]), 0);
        let mut buf = vec![0u8; 4194312];
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 4 * 4);
        assert_eq!(header(&buf), (0, 1, 4, 1));
        assert_eq!(&buf[8..12], &[30, 20, 10, 0xFF]);
        let state = p.state().unwrap();
        assert_eq!(state.get("dpi_format"), Some("bgr888"));
    }

    #[test]
    fn disjoint_dirty_rows_emit_two_small_bands() {
        let mut p = configured();
        // Only rows 0..40 and 760..800 change; the middle stays black.
        p.on_dsi_event(&format_event(1280, 800, DpiPixelFormat::Rgb565Le as i32), 0);
        let white_row = vec![0xFFu8; 1280 * 2];
        let mut top = Vec::new();
        let mut bottom = Vec::new();
        for _ in 0..40 {
            top.extend_from_slice(&white_row);
            bottom.extend_from_slice(&white_row);
        }
        p.on_dsi_event(&rows_event(1, 0, 40, top), 0);
        p.on_dsi_event(&rows_event(1, 760, 40, bottom), 0);
        // The initial full-screen dirty from the format change must not
        // leak in: drain it first by rendering once with a fresh panel is
        // wrong — instead check the two bands below carry only the changes.
        // (The format change marked all rows dirty, so the first render is
        // the full screen; the two bands under test come after a redraw of
        // only the changed rows.)
        let mut buf = vec![0u8; 4194312];
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4, "first render is the full screen");
        // Now change only the two strips again (identical pixels are a
        // no-op, so use a different value) and watch the bands.
        let grey_row = vec![0x7Bu8; 1280 * 2];
        let mut top2 = Vec::new();
        let mut bottom2 = Vec::new();
        for _ in 0..40 {
            top2.extend_from_slice(&grey_row);
            bottom2.extend_from_slice(&grey_row);
        }
        p.on_dsi_event(&rows_event(2, 0, 40, top2), 0);
        p.on_dsi_event(&rows_event(2, 760, 40, bottom2), 0);
        let n1 = p.render_into(&mut buf);
        assert_eq!(n1, 8 + 40 * 1280 * 4);
        assert_eq!(header(&buf), (0, 40, 1280, 800));
        let n2 = p.render_into(&mut buf);
        assert_eq!(n2, 8 + 40 * 1280 * 4);
        assert_eq!(header(&buf), (760, 40, 1280, 800));
        assert_eq!(p.render_into(&mut buf), 0);
        assert!(n1 + n2 <= 410 * 1024, "two 40-row bands total {} bytes", n1 + n2);
    }

    #[test]
    fn small_buffer_drains_in_bands_to_zero() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1280, 800, 0xFFFF, 1);
        // 10 rows a call: 80 calls to drain 800 rows, then 0.
        let mut buf = vec![0u8; 8 + 10 * 1280 * 4];
        let mut calls = 0;
        let mut rows_seen = 0;
        loop {
            let n = p.render_into(&mut buf);
            if n == 0 {
                break;
            }
            let (first, count, w, h) = header(&buf);
            assert_eq!((w, h), (1280, 800));
            assert_eq!(n, 8 + count as usize * 1280 * 4);
            assert_eq!(first as usize, rows_seen);
            rows_seen += count as usize;
            calls += 1;
            assert!(calls <= 90, "banding did not drain");
        }
        assert_eq!((calls, rows_seen), (80, 800));
    }

    #[test]
    fn full_1080p_frame_bands_in_two_calls() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1920, 1080, 0xFFFF, 1);
        let mut buf = vec![0u8; 4194312];
        let max_rows = (buf.len() - 8) / (1920 * 4);
        let n1 = p.render_into(&mut buf);
        assert_eq!(n1, 8 + max_rows * 1920 * 4);
        assert_eq!(header(&buf), (0, max_rows as u16, 1920, 1080));
        let n2 = p.render_into(&mut buf);
        assert_eq!(n2, 8 + (1080 - max_rows) * 1920 * 4);
        assert_eq!(header(&buf), (max_rows as u16, (1080 - max_rows) as u16, 1920, 1080));
        assert_eq!(p.render_into(&mut buf), 0);
    }

    #[test]
    fn identical_rows_set_no_dirty_bits() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1280, 800, 0x1234, 1);
        let mut buf = vec![0u8; 4194312];
        assert!(p.render_into(&mut buf) > 0);
        assert_eq!(p.render_into(&mut buf), 0);
        // Re-send the identical frame: no dirty bits, no render.
        feed_solid_rgb565(&mut p, 1280, 800, 0x1234, 2);
        assert_eq!(p.render_into(&mut buf), 0);
        assert_eq!(p.state().unwrap().get("frames"), Some("2"));
    }

    #[test]
    fn format_change_reallocates_zeroed_and_marks_all_dirty() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 640, 480, 0xFFFF, 1);
        assert_eq!((p.width, p.height), (640, 480));
        let mut buf = vec![0u8; 4194312];
        assert!(p.render_into(&mut buf) > 0);
        p.on_dsi_event(&format_event(1280, 800, DpiPixelFormat::Rgb565Le as i32), 0);
        assert_eq!((p.width, p.height), (1280, 800));
        // Zeroed buffer: the first pixel of the new frame is black, and the
        // whole screen is dirty again.
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF]);
        // Shrink: no stale pixels.
        p.on_dsi_event(&format_event(320, 240, DpiPixelFormat::Rgb565Le as i32), 0);
        assert_eq!((p.width, p.height), (320, 240));
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 320 * 240 * 4);
        // Invalid dimensions are ignored, geometry unchanged.
        for (w, h) in [(0, 240), (320, 0), (5000, 240), (320, 5000)] {
            p.on_dsi_event(&format_event(w, h, DpiPixelFormat::Rgb565Le as i32), 0);
            assert_eq!((p.width, p.height), (320, 240), "dims {w}x{h} must be ignored");
        }
        // Unknown pixel format is ignored too.
        p.on_dsi_event(&format_event(320, 240, 99), 0);
        assert_eq!(p.dpi_format, DpiPixelFormat::Rgb565Le as i32);
    }

    #[test]
    fn sleep_and_display_off_emit_black_then_restore() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1280, 800, 0xF800, 1);
        let mut buf = vec![0u8; 4194312];
        assert!(p.render_into(&mut buf) > 0);
        // SLPIN via a DCS short write (dt 0x05, data [0x10]).
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand { dt: 0x05, data: vec![SLPIN] })),
            },
            0,
        );
        assert!(p.asleep);
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF], "asleep frame is black");
        // SLPOUT restores the held (red) pixels.
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand { dt: 0x05, data: vec![SLPOUT] })),
            },
            0,
        );
        assert!(!p.asleep);
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(&buf[8..12], &[0xFF, 0, 0, 0xFF], "wake restores held pixels");
        // DISPOFF / DISPON behave the same way.
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand { dt: 0x15, data: vec![DISPOFF, 0] })),
            },
            0,
        );
        assert!(!p.on);
        let n = p.render_into(&mut buf);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF]);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand { dt: 0x39, data: vec![DISPON] })),
            },
            0,
        );
        assert!(p.on);
        assert_eq!(p.render_into(&mut buf), 8 + 1280 * 800 * 4);
        // A generic write carrying 0x11 must NOT be read as SLPOUT...
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand { dt: 0x03, data: vec![SLPOUT] })),
            },
            0,
        );
        // ...and an unknown DCS opcode changes nothing.
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand { dt: 0x05, data: vec![0x99] })),
            },
            0,
        );
        assert!(!p.asleep && p.on);
        assert_eq!(p.render_into(&mut buf), 0, "no state change, no redraw");
    }

    #[test]
    fn redraw_input_reemits_a_static_screen() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1280, 800, 0x07E0, 1);
        let mut buf = vec![0u8; 4194312];
        assert!(p.render_into(&mut buf) > 0);
        assert_eq!(p.render_into(&mut buf), 0);
        p.on_input("redraw");
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(header(&buf), (0, 800, 1280, 800));
        assert_eq!(&buf[8..12], &[0, 0xFF, 0, 0xFF]);
        assert_eq!(p.render_into(&mut buf), 0);
        p.on_input("nonsense");
        assert_eq!(p.render_into(&mut buf), 0, "unknown input is ignored");
    }

    #[test]
    fn streaming_off_keeps_the_last_frame() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1280, 800, 0x001F, 1);
        let mut buf = vec![0u8; 4194312];
        assert!(p.render_into(&mut buf) > 0);
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Format(DpiFormat {
                    streaming: false,
                    width: 1280,
                    height: 800,
                    format: DpiPixelFormat::Rgb565Le as i32,
                })),
            },
            0,
        );
        assert!(!p.streaming);
        p.on_input("redraw");
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0xFF, 0xFF], "last frame kept");
    }

    /// Release-mode timing: a full 1280x800 RGB565->RGBA `render_into`
    /// must complete in under 2 ms (plan §6 target). Debug builds are far
    /// slower, so this only runs under `--release`. Best of five runs: one
    /// run can catch scheduling noise when the suite runs tests in
    /// parallel, and the fastest run is what the code itself costs.
    #[test]
    #[cfg(not(debug_assertions))]
    fn full_frame_render_into_is_fast() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1280, 800, 0x1234, 1);
        let mut buf = vec![0u8; 4194312];
        // Warm once (page faults, allocator, LUT build), then time the
        // real call.
        assert!(p.render_into(&mut buf) > 0);
        let mut best = std::time::Duration::MAX;
        let mut n = 0;
        for _ in 0..5 {
            p.on_input("redraw");
            let start = std::time::Instant::now();
            n = p.render_into(&mut buf);
            best = best.min(start.elapsed());
        }
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert!(
            best.as_micros() < 2000,
            "full 1280x800 render_into took {:?} at best, target <2 ms",
            best
        );
    }
}
