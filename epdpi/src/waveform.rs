//! Stateless waveform engine: turns framebuffer rows into per-pass scanlines.

use crate::traits::{DriveCode, EpdPanel};

/// How a refresh drives the panel.
///
/// More modes can be added in a minor version, so a `match` outside this crate needs a wildcard arm:
///
/// ```
/// use epdpi::RefreshMode;
///
/// fn label(mode: RefreshMode) -> &'static str {
///     match mode {
///         RefreshMode::Clear => "clear",
///         RefreshMode::FastMono => "fast black and white",
///         _ => "something else",
///     }
/// }
/// assert_eq!(label(RefreshMode::Clear), "clear");
/// ```
///
/// Without the wildcard arm it does not compile:
///
/// ```compile_fail,E0004
/// use epdpi::RefreshMode;
///
/// fn label(mode: RefreshMode) -> &'static str {
///     match mode {
///         RefreshMode::FastMono
///         | RefreshMode::Quality16
///         | RefreshMode::M5Quality
///         | RefreshMode::M5Text
///         | RefreshMode::M5Fast
///         | RefreshMode::M5Fastest
///         | RefreshMode::Clear => "every mode named",
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[non_exhaustive]
pub enum RefreshMode {
    /// Differential black and white update. Only pixels that changed since the last refresh
    /// are driven, so there is no full-screen flash. Pixels at gray level 8 or above count
    /// as white. Ghosting builds up, so follow a run of these with [`Clear`](Self::Clear).
    ///
    /// For page turns, use this mode on every turn and, every N turns, run
    /// [`Clear`](Self::Clear) and draw the page again. There is no measured N for page turns
    /// (the only ghost test was 250 frames of an animation), so pick one by eye. Drawing only
    /// the changed window with `refresh_rect` keeps a turn short.
    ///
    /// The threshold of 8 is a hard cut. FastEPD has no threshold in its update (its buffer is
    /// 1 bit per pixel) and the 8 does not come from it.
    FastMono,
    /// Full grayscale update: cleans the panel with its [`EpdPanel::CLEAR_SEQUENCE`],
    /// then runs every pass of the panel's waveform matrix. Flashes and takes several seconds.
    /// The ED047TC1 default uses 16 darken then 16 lighten passes. The cleaning pattern is
    /// panel-specific; the bus is responsible for any required inter-frame settle delays.
    Quality16,
    /// 16-level update that follows M5GFX `epd_quality`: a short erase that moves each pixel
    /// from the gray it holds now towards mid gray, then the quality waveform for its target
    /// gray. No full clear, so the previous picture must be recorded (see
    /// [`EpdDisplay::clear`](crate::EpdDisplay::clear)).
    ///
    /// The waveform is built for M5GFX's row data phase of 15.5 us (computed: 248 bytes at
    /// 16 MHz). On a PaperDIY it gave an even ramp over an `LCD_CAM` DMA bus (22 us measured)
    /// and a squashed one over GPIO register writes (62 us).
    M5Quality,
    /// M5GFX `epd_text`: the erase, then `lut_text` (12 passes), but only for pixel pairs that
    /// are not white before and after. White stays untouched, so a page of text flashes less
    /// than [`M5Quality`](Self::M5Quality). Needs the record of the previous picture.
    M5Text,
    /// M5GFX `epd_fast`: the picture is reduced to black and white, pairs of pixels that changed
    /// get `lut_fast` (8 passes, no erase), the rest hold. The record then holds the black and
    /// white picture.
    ///
    /// The reduction is a hard cut at gray 8 and above. M5GFX uses a Bayer threshold, which shows
    /// gray `g` as a density of white pixels, so a gray picture looks different here. M5GFX also
    /// decides from the last requested value and mode, not from the picture on the glass: after
    /// boot it assumes mid gray (`0x88`) and drives every pair on the first fast update. Here
    /// gray 8 counts as white, so a white picture over a `0x88` record holds and the glass stays
    /// mid gray. Run [`EpdDisplay::clear`](crate::EpdDisplay::clear) first.
    M5Fast,
    /// M5GFX `epd_fastest`: like [`M5Fast`](Self::M5Fast) with `lut_fastest` (5 passes).
    M5Fastest,
    /// Cleans the panel with its [`EpdPanel::CLEAR_SEQUENCE`] and leaves it white.
    /// The ED047TC1 default is 16 darken then 16 lighten passes followed by an idle pass.
    Clear,
}

impl RefreshMode {
    /// Whether a panel declares the waveform data needed for this mode.
    /// Reject a missing table rather than clocking only the final idle frame
    /// and falsely recording an image that was never drawn.
    pub fn supported_for<PANEL: EpdPanel>(self) -> bool {
        let valid = |lut: &[u8]| !lut.is_empty() && lut.len() % 16 == 0;
        match self {
            Self::Clear => PANEL::CLEAR_SEQUENCE.iter().any(|&(code, passes)| {
                passes > 0 && matches!(code, DriveCode::Darken | DriveCode::Lighten)
            }),
            Self::Quality16 => valid(PANEL::WAVEFORM_LUT),
            Self::FastMono => PANEL::SUPPORTS_FAST_MONO,
            Self::M5Quality => valid(PANEL::ERASER_LUT) && valid(PANEL::QUALITY_LUT),
            Self::M5Text => valid(PANEL::ERASER_LUT) && valid(PANEL::TEXT_LUT),
            Self::M5Fast => valid(PANEL::FAST_LUT),
            Self::M5Fastest => valid(PANEL::FASTEST_LUT),
        }
    }

    /// True when the refresh reduces the picture to black and white, so the record of what the
    /// panel shows must be reduced the same way.
    pub(crate) fn is_binary(self) -> bool {
        matches!(self, Self::M5Fast | Self::M5Fastest)
    }
}

/// Default darken and lighten pass count for ED047TC1. Eight passes left faint ghosts after
/// 250 [`RefreshMode::FastMono`] frames on a PaperDIY; 16 left it clean.
pub(crate) const CLEAR_PASSES: usize = 16;
/// Passes in a [`RefreshMode::FastMono`] update.
pub(crate) const MONO_PASSES: usize = 4;
/// Gray level at and above which [`RefreshMode::FastMono`] treats a pixel as white.
const MONO_THRESHOLD: u8 = 8;

/// Universal waveform engine. Every panel-specific number lives on [`EpdPanel`].
///
/// Internal: it is public so the tests and the buses of the workspace can reach it, but it is
/// hidden from the documentation and not part of the semver promise of this crate.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct WaveformEngine;

fn pack(codes: [u8; 4]) -> u8 {
    (codes[0] << 6) | (codes[1] << 4) | (codes[2] << 2) | codes[3]
}

fn clear_padding<PANEL: EpdPanel>(out: &mut [u8]) {
    let end = PANEL::SCANLINE_BYTES.min(out.len());
    let start = PANEL::SCANLINE_PIXEL_BYTES.min(end);
    out[start..end].fill(0);
}

impl WaveformEngine {
    /// Number of waveform passes `mode` runs after any clear cycle.
    pub fn passes<PANEL: EpdPanel>(mode: RefreshMode) -> usize {
        match mode {
            RefreshMode::FastMono => MONO_PASSES,
            RefreshMode::Quality16 => PANEL::PASSES,
            RefreshMode::M5Quality => PANEL::ERASER_PASSES + PANEL::QUALITY_PASSES,
            RefreshMode::M5Text => PANEL::ERASER_PASSES + PANEL::TEXT_PASSES,
            RefreshMode::M5Fast => PANEL::FAST_PASSES,
            RefreshMode::M5Fastest => PANEL::FASTEST_PASSES,
            RefreshMode::Clear => 0,
        }
    }

    /// Fills `out` with one drive code for every pixel, for clear and discharge passes.
    pub fn uniform_scanline<PANEL: EpdPanel>(code: DriveCode, out: &mut [u8]) {
        let c = code as u8;
        let end = PANEL::SCANLINE_PIXEL_BYTES.min(out.len());
        out[..end].fill(pack([c; 4]));
        clear_padding::<PANEL>(out);
    }

    /// Builds the scanline for `pass` of the panel's waveform matrix from one 4 bits per
    /// pixel framebuffer row (left pixel in the high nibble).
    pub fn gray_scanline<PANEL: EpdPanel>(fb_row: &[u8], pass: usize, out: &mut [u8]) {
        Self::lut_scanline::<PANEL>(fb_row, PANEL::WAVEFORM_LUT, PANEL::PASSES, pass, out);
    }

    /// Builds the scanline for `pass` of any `16 * passes` byte table, level-major, from one
    /// 4 bits per pixel row. The row picks each pixel's level, so the same call drives a
    /// table indexed by target gray (a framebuffer row) or by current gray (a record row).
    pub fn lut_scanline<PANEL: EpdPanel>(
        level_row: &[u8],
        lut: &[u8],
        passes: usize,
        pass: usize,
        out: &mut [u8],
    ) {
        let code = |gray: u8| {
            lut.get(usize::from(gray) * passes + pass)
                .copied()
                .unwrap_or(0)
        };
        for (dst, src) in out
            .iter_mut()
            .take(PANEL::SCANLINE_PIXEL_BYTES)
            .zip(level_row.chunks_exact(2))
        {
            *dst = pack([
                code(src[0] >> 4),
                code(src[0] & 0x0f),
                code(src[1] >> 4),
                code(src[1] & 0x0f),
            ]);
        }
        clear_padding::<PANEL>(out);
    }

    /// Clears the codes of every pixel outside `x0..x1` in a scanline, so those pixels hold. `x0`
    /// and `x1` are pixel columns, `x1` exclusive, both even.
    pub fn mask_scanline<PANEL: EpdPanel>(out: &mut [u8], x0: u32, x1: u32) {
        let end = PANEL::SCANLINE_PIXEL_BYTES.min(out.len());
        let first = (x0 as usize / 4).min(end);
        let last = (x1 as usize).div_ceil(4).clamp(first, end);
        out[..first].fill(0);
        out[last..end].fill(0);
        // Four pixels per byte, the first in bits 7:6. Keep the pixels from `x0` on in the first
        // byte and up to `x1` in the last one.
        let lead = x0 % 4;
        if lead > 0 && first < last {
            out[first] &= 0xff >> (2 * lead);
        }
        let trail = x1 % 4;
        if trail > 0 && last > first {
            out[last - 1] &= 0xffu8 << (8 - 2 * trail);
        }
    }

    /// Builds a differential black and white scanline: unchanged pixels hold, changed
    /// pixels are driven to black or white.
    pub fn mono_scanline<PANEL: EpdPanel>(prev_row: &[u8], next_row: &[u8], out: &mut [u8]) {
        let is_white = |gray: u8| gray >= MONO_THRESHOLD;
        let code = |old: u8, new: u8| {
            if is_white(old) == is_white(new) {
                DriveCode::Hold as u8
            } else if is_white(new) {
                DriveCode::Lighten as u8
            } else {
                DriveCode::Darken as u8
            }
        };
        for (dst, (p, n)) in out
            .iter_mut()
            .take(PANEL::SCANLINE_PIXEL_BYTES)
            .zip(prev_row.chunks_exact(2).zip(next_row.chunks_exact(2)))
        {
            *dst = pack([
                code(p[0] >> 4, n[0] >> 4),
                code(p[0] & 0x0f, n[0] & 0x0f),
                code(p[1] >> 4, n[1] >> 4),
                code(p[1] & 0x0f, n[1] & 0x0f),
            ]);
        }
        clear_padding::<PANEL>(out);
    }

    /// Builds the scanline for `pass` of one of the M5GFX update modes that only drive the pixel
    /// pairs that need it ([`RefreshMode::M5Text`], [`M5Fast`](RefreshMode::M5Fast) and
    /// [`M5Fastest`](RefreshMode::M5Fastest)). M5GFX tracks two pixels per byte, so a pair is
    /// driven as a whole: a pixel that did not change still gets its pair's waveform.
    ///
    /// Passes below `ERASER_PASSES` erase from the gray in `prev_row` (text mode only), the rest
    /// draw the gray in `next_row`. Any other mode fills the scanline with holds.
    ///
    /// This builds the [`M5Pass`] tables on every call. To build many rows of one pass, make the
    /// [`M5Pass`] once and call [`M5Pass::scanline`] for each row, as the driver does.
    pub fn m5_scanline<PANEL: EpdPanel>(
        mode: RefreshMode,
        prev_row: &[u8],
        next_row: &[u8],
        pass: usize,
        out: &mut [u8],
    ) {
        M5Pass::new::<PANEL>(mode, pass).scanline::<PANEL>(prev_row, next_row, out);
    }
}

/// Precomputed two-pixel drive codes for one grayscale waveform phase.
/// Separate high and low tables eliminate the per-output shift. Encode
/// four output bytes per iteration, with a scalar tail for other widths.
/// No allocation or panel-specific assumptions.
#[doc(hidden)]
pub struct GrayPass {
    high: [u8; 256],
    low: [u8; 256],
}

impl GrayPass {
    /// Build the same mapping as WaveformEngine::lut_scanline.
    pub fn new(lut: &[u8], passes: usize, pass: usize) -> Self {
        let mut codes = [0; 16];
        for (level, code) in codes.iter_mut().enumerate() {
            *code = lut.get(level * passes + pass).copied().unwrap_or(0);
        }
        let mut high = [0; 256];
        let mut low = [0; 256];
        for (byte, (hi, lo)) in high.iter_mut().zip(low.iter_mut()).enumerate() {
            let pair = (codes[byte >> 4] << 2) | codes[byte & 15];
            *hi = pair << 4;
            *lo = pair;
        }
        Self { high, low }
    }

    /// Convert a full Gray4 row, preserving pixel order and zero padding.
    pub fn scanline<PANEL: EpdPanel>(&self, row: &[u8], out: &mut [u8]) {
        let count = PANEL::SCANLINE_PIXEL_BYTES.min(out.len()).min(row.len() / 2);
        let pixels = &mut out[..count];
        let source = &row[..count * 2];
        let mut dst_chunks = pixels.chunks_exact_mut(4);
        let mut src_chunks = source.chunks_exact(8);
        for (dst, src) in dst_chunks.by_ref().zip(src_chunks.by_ref()) {
            dst[0] = self.high[usize::from(src[0])] | self.low[usize::from(src[1])];
            dst[1] = self.high[usize::from(src[2])] | self.low[usize::from(src[3])];
            dst[2] = self.high[usize::from(src[4])] | self.low[usize::from(src[5])];
            dst[3] = self.high[usize::from(src[6])] | self.low[usize::from(src[7])];
        }
        // Both chunks cover the same number of pixels. Preserve the old
        // behavior for partial input/output, including untouched bytes.
        for (dst, src) in dst_chunks.into_remainder().iter_mut()
            .zip(src_chunks.remainder().chunks_exact(2))
        {
            *dst = self.high[usize::from(src[0])] | self.low[usize::from(src[1])];
        }
        clear_padding::<PANEL>(out);
    }
}

/// The per-pass tables for the M5GFX modes that drive only the pixel pairs that need it
/// ([`RefreshMode::M5Text`], [`M5Fast`](RefreshMode::M5Fast), [`M5Fastest`](RefreshMode::M5Fastest)).
///
/// Everything that depends on the pass alone is looked up once here, so building a row is one
/// table read per pair of pixels. See [`WaveformEngine::m5_scanline`] for what a pass drives.
#[doc(hidden)]
pub struct M5Pass {
    mode: RefreshMode,
    /// False for any other mode: every row is holds.
    driven: bool,
    /// The row that picks the codes: the previous picture while erasing, the next one after.
    from_prev: bool,
    /// For each packed byte (two pixels) of the source row, the codes of both pixels, the left
    /// one in bits 3:2 and the right one in bits 1:0.
    codes: [u8; 256],
    /// The byte with both pixels reduced to black or white in the black and white modes, the
    /// byte itself otherwise. Two pairs are the same when their reduced bytes are.
    reduced: [u8; 256],
}

impl M5Pass {
    /// The tables for `pass` of `mode`.
    pub fn new<PANEL: EpdPanel>(mode: RefreshMode, pass: usize) -> Self {
        let (erase, lut, passes) = match mode {
            RefreshMode::M5Text => (true, PANEL::TEXT_LUT, PANEL::TEXT_PASSES),
            RefreshMode::M5Fast => (false, PANEL::FAST_LUT, PANEL::FAST_PASSES),
            RefreshMode::M5Fastest => (false, PANEL::FASTEST_LUT, PANEL::FASTEST_PASSES),
            _ => {
                return Self {
                    mode,
                    driven: false,
                    from_prev: false,
                    codes: [0; 256],
                    reduced: [0; 256],
                };
            }
        };
        let binary = mode.is_binary();
        // Black and white modes see only the two end levels.
        let level = |nibble: u8| {
            if !binary {
                nibble
            } else if nibble >= MONO_THRESHOLD {
                0x0f
            } else {
                0
            }
        };
        let drawing = !erase || pass >= PANEL::ERASER_PASSES;
        let step = if erase && drawing {
            pass - PANEL::ERASER_PASSES
        } else {
            pass
        };
        let code = |nibble: u8| {
            if drawing {
                lut.get(usize::from(level(nibble)) * passes + step)
            } else {
                PANEL::ERASER_LUT.get(usize::from(nibble) * PANEL::ERASER_PASSES + pass)
            }
            .copied()
            .unwrap_or(0)
        };
        let mut codes = [0u8; 256];
        let mut reduced = [0u8; 256];
        for byte in 0..=255u8 {
            let (hi, lo) = (byte >> 4, byte & 0x0f);
            codes[usize::from(byte)] = (code(hi) << 2) | code(lo);
            reduced[usize::from(byte)] = (level(hi) << 4) | level(lo);
        }
        Self {
            mode,
            driven: true,
            from_prev: !drawing,
            codes,
            reduced,
        }
    }

    /// Fills `out` with the scanline for one row: `prev_row` and `next_row` are the packed rows
    /// of the previous and the next picture.
    pub fn scanline<PANEL: EpdPanel>(&self, prev_row: &[u8], next_row: &[u8], out: &mut [u8]) {
        if !self.driven {
            WaveformEngine::uniform_scanline::<PANEL>(DriveCode::Hold, out);
            return;
        }
        let text = self.mode == RefreshMode::M5Text;
        // Most rows of a typical screen do not change. Text mode skips pairs that are white
        // before and after, the black and white modes pairs that are equal, so a row that is
        // all white (text) or identical (fast) holds everywhere and needs no per-pair work.
        let idle = if text {
            prev_row.iter().all(|&b| b == 0xff) && next_row.iter().all(|&b| b == 0xff)
        } else {
            prev_row == next_row
        };
        if idle {
            WaveformEngine::uniform_scanline::<PANEL>(DriveCode::Hold, out);
            return;
        }
        let source = if self.from_prev { prev_row } else { next_row };
        let pairs = prev_row
            .chunks_exact(2)
            .zip(next_row.chunks_exact(2))
            .zip(source.chunks_exact(2));
        for (dst, ((old, new), src)) in out.iter_mut().take(PANEL::SCANLINE_PIXEL_BYTES).zip(pairs)
        {
            let drive = |i: usize| {
                let (o, n) = (usize::from(old[i]), usize::from(new[i]));
                let active = if text {
                    !(o == 0xff && n == 0xff)
                } else {
                    self.reduced[o] != self.reduced[n]
                };
                if active {
                    self.codes[usize::from(src[i])]
                } else {
                    0
                }
            };
            *dst = (drive(0) << 4) | drive(1);
        }
        clear_padding::<PANEL>(out);
    }
}
