//! One-shot diagnostics for Soldered's Inkplate5V2 full-refresh waveforms.

use epdpi::{EpdPanel, panels::Ed052tc4};

use super::{
    I2c, Inkplate5v2Bus, Inkplate5v2BusError, Inkplate5v2ControlPin, Inkplate5v2Dma,
    INKPLATE5V2_ROW_BYTES, INKPLATE5V2_ROWS, PowerDelay,
};

const PIXEL_BYTES: usize = INKPLATE5V2_ROW_BYTES - 16;
type Row = [u8; INKPLATE5V2_ROW_BYTES];

/// A diagnostic row already arranged in classic ESP32 I2S DMA byte order.
pub struct PackedMonoRow(Row);

impl PackedMonoRow {
    fn new(logical: &Row) -> Result<Self, crate::i2s_parallel::PackError> {
        let mut packed = [0; INKPLATE5V2_ROW_BYTES];
        crate::i2s_parallel::pack_inkplate5v2_scanline(logical, &mut packed)?;
        Ok(Self(packed))
    }

    /// The bytes to copy into the DMA buffer, including the trailing clocks.
    pub fn as_bytes(&self) -> &Row {
        &self.0
    }
}

const DEMO_WIDTH: usize = 640;
const DEMO_HEIGHT: usize = INKPLATE5V2_ROWS / 2;
const DEMO_STRIDE: usize = DEMO_WIDTH / 8;
const PBM_HEADER: &[u8] = b"P4\n640 360\n";
const DEPARTURES: &[u8; PBM_HEADER.len() + DEMO_HEIGHT * DEMO_STRIDE] =
    include_bytes!("../../assets/inkplate-departures.pbm");
const GRAY_STRIDE: usize = DEMO_WIDTH / 2;
const GRAY_DEPARTURES: &[u8; DEMO_HEIGHT * GRAY_STRIDE] =
    include_bytes!("../../assets/inkplate-departures-gray.bin");
const CHRISTMAS: &[u8; DEMO_HEIGHT * GRAY_STRIDE] =
    include_bytes!("../../assets/inkplate-christmas-gray.bin");
const GRAY_PHASES: usize = Ed052tc4::PASSES;

// A normal 640x360 Gray3 bitmap, exactly the same geometry and source
// format as CHRISTMAS. Keep it in static storage and select it through
// the same lookup path, rather than producing the drive bytes directly.
static GRAY_BANDS_IMAGE: [u8; DEMO_HEIGHT * GRAY_STRIDE] = {
    let mut image = [0; DEMO_HEIGHT * GRAY_STRIDE];
    let mut i = 0;
    while i < image.len() {
        image[i] = ((i % GRAY_STRIDE) / (GRAY_STRIDE / 8)) as u8 * 0x11;
        i += 1;
    }
    image
};

// Shade zero supplies darken, hold and lighten in phases 2, 0 and 4.
// A real static bitmap uses the same lookup path as the artwork.
static GRAY_CLEAN_IMAGE: [u8; DEMO_HEIGHT * GRAY_STRIDE] = [0; DEMO_HEIGHT * GRAY_STRIDE];

/// Fixed target images supported by the one-shot panel diagnostic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MonoPattern {
    /// Black-white on the top row of fields, white-black on the bottom.
    Checkerboard,
    /// The complement of the original four fields.
    InvertedCheckerboard,
    /// Static departure board with an illustrated commuter train.
    Departures,
    /// Eight-level departure board with a labeled shade ramp.
    Grayscale,
    /// Full-screen Christmas illustration in eight target shades.
    Christmas,
    /// Eight equal-width, full-height bars, from logical black to white.
    ShadeBands,
    /// Identical eight-shade bands with bounded drawing-row pacing.
    ShadeBandsPaced,
    /// Same vertical bands via the ordinary grayscale bitmap rendering path.
    ShadeBandsBitmap,
    /// Bitmap drawing, with the final complete cleaning cycle also repacked.
    ShadeBandsBitmapClean,
    /// Alternating black and white vertical bands using the vendor mono tail.
    MonoBands,
}

impl MonoPattern {
    /// Whether the image uses the full ED052TC4 grayscale waveform.
    pub const fn is_grayscale(self) -> bool {
        matches!(self, Self::Grayscale | Self::Christmas | Self::ShadeBands | Self::ShadeBandsPaced | Self::ShadeBandsBitmap | Self::ShadeBandsBitmapClean)
    }
}

#[derive(Clone, Copy)]
enum Pass {
    Uniform(u8),
    /// Uniform cleaning code generated via the ordinary Gray3 image LUT.
    UniformBitmap { phase: usize },
    Draw { white: u8 },
    Gray { phase: usize },
}

// Both Soldered full refresh modes use the panel's common cleaning sequence.
const MONO_TAIL: [(Pass, usize); 3] = [
    (Pass::Draw { white: 0xff }, 3),
    (Pass::Draw { white: 0xaa }, 1),
    (Pass::Uniform(0x00), 1),
];

const GRAY_TAIL: [(Pass, usize); GRAY_PHASES + 1] = {
    let mut passes = [(Pass::Uniform(Ed052tc4::POST_REFRESH_CODE as u8 * 0x55), 1); GRAY_PHASES + 1];
    let mut phase = 0;
    while phase < GRAY_PHASES {
        passes[phase] = (Pass::Gray { phase }, 1);
        phase += 1;
    }
    passes
};

// One input byte contains two shades at 640-pixel resolution. The output
// repeats each of the two drive codes twice for the 1280-pixel panel.
const GRAY_DRIVE_BYTES: [[u8; 256]; GRAY_PHASES] = {
    let mut table = [[0; 256]; GRAY_PHASES];
    let mut phase = 0;
    while phase < GRAY_PHASES {
        let mut byte = 0;
        while byte < 256 {
            let left_shade = (byte >> 4) & 7;
            let right_shade = byte & 7;
            let left = Ed052tc4::WAVEFORM_LUT[left_shade * 2 * GRAY_PHASES + phase];
            let right = Ed052tc4::WAVEFORM_LUT[right_shade * 2 * GRAY_PHASES + phase];
            table[phase][byte] = ((left * 5) << 4) | (right * 5);
            byte += 1;
        }
        phase += 1;
    }
    table
};

fn passes(pattern: MonoPattern) -> impl Iterator<Item = (Pass, usize)> {
    let tail: &[(Pass, usize)] = if pattern.is_grayscale() { &GRAY_TAIL } else { &MONO_TAIL };
    Ed052tc4::CLEAR_SEQUENCE.iter().enumerate()
        .map(move |(index, &(code, repeat))| {
            let pass = if pattern == MonoPattern::ShadeBandsBitmapClean && index >= 5 {
                // Repack the entire final darken/hold/lighten cycle.
                match code {
                    epdpi::DriveCode::Darken => Pass::UniformBitmap { phase: 2 },
                    epdpi::DriveCode::Hold => Pass::UniformBitmap { phase: 0 },
                    epdpi::DriveCode::Lighten => Pass::UniformBitmap { phase: 4 },
                    _ => Pass::Uniform(code as u8 * 0x55),
                }
            } else {
                Pass::Uniform(code as u8 * 0x55)
            };
            (pass, repeat)
        })
        .chain(tail.iter().copied())
}

#[cfg(feature = "inkplate-direct-clear-dry")]
fn clear_passes() -> impl Iterator<Item = (Pass, usize)> {
    Ed052tc4::CLEAR_SEQUENCE.iter()
        .map(|&(code, repeat)| (Pass::Uniform(code as u8 * 0x55), repeat))
        .chain(core::iter::once((Pass::Uniform(Ed052tc4::POST_REFRESH_CODE as u8 * 0x55), 1)))
}

impl Pass {
    fn row(self, pattern: MonoPattern, y: usize) -> Row {
        let mut row = [0; INKPLATE5V2_ROW_BYTES];
        let pixels = &mut row[..PIXEL_BYTES];
        match self {
            Self::Uniform(code) => pixels.fill(code),
            Self::Gray { phase } if matches!(pattern, MonoPattern::ShadeBands | MonoPattern::ShadeBandsPaced) => {
                for (shade, band) in pixels.chunks_exact_mut(PIXEL_BYTES / 8).enumerate() {
                    band.fill(GRAY_DRIVE_BYTES[phase][shade * 0x11]);
                }
            }
            Self::Gray { phase } | Self::UniformBitmap { phase } => {
                let start = (y / 2) * GRAY_STRIDE;
                let image = if matches!(self, Self::UniformBitmap { .. }) {
                    &GRAY_CLEAN_IMAGE
                } else {
                    match pattern {
                        MonoPattern::Christmas => CHRISTMAS,
                        MonoPattern::ShadeBandsBitmap | MonoPattern::ShadeBandsBitmapClean => &GRAY_BANDS_IMAGE,
                        _ => GRAY_DEPARTURES,
                    }
                };
                let image_row = &image[start..start + GRAY_STRIDE];
                for (pixel, &shade_pair) in pixels.iter_mut().zip(image_row) {
                    *pixel = GRAY_DRIVE_BYTES[phase][usize::from(shade_pair)];
                }
            }
            Self::Draw { white } if pattern == MonoPattern::MonoBands => {
                for (band, bytes) in pixels.chunks_exact_mut(PIXEL_BYTES / 8).enumerate() {
                    bytes.fill(if band % 2 == 0 { 0x55 } else { white });
                }
            }
            Self::Draw { white } if pattern == MonoPattern::Departures => {
                let start = PBM_HEADER.len() + (y / 2) * DEMO_STRIDE;
                write_departure_pixels(pixels, &DEPARTURES[start..start + DEMO_STRIDE], white);
            }
            Self::Draw { white } => {
                let inverted = pattern == MonoPattern::InvertedCheckerboard;
                let left_is_black = (y < INKPLATE5V2_ROWS / 2) != inverted;
                let [left, right] = if left_is_black { [0x55, white] } else { [white, 0x55] };
                let (left_half, right_half) = pixels.split_at_mut(PIXEL_BYTES / 2);
                left_half.fill(left);
                right_half.fill(right);
            }
        }
        row
    }
}

// PBM stores black as 1, most significant bit first. Each source pixel
// becomes two adjacent 2-bit drive codes and is traced on two panel rows.
fn write_departure_pixels(pixels: &mut [u8], bitmap: &[u8], white: u8) {
    let white = white & 0x0f;
    let pairs = [white << 4 | white, white << 4 | 5, 0x50 | white, 0x55];
    let (groups, _) = pixels.as_chunks_mut::<4>();
    for (group, &byte) in groups.iter_mut().zip(bitmap) {
        *group = [6, 4, 2, 0].map(|shift| pairs[usize::from((byte >> shift) & 3)]);
    }
}

pub(super) fn profile_now_us() -> u64 {
    #[cfg(feature = "esp32")]
    { esp_hal::time::Instant::now().duration_since_epoch().as_micros() }
    // Host-only bus tests check sequencing, not timing.
    #[cfg(not(feature = "esp32"))]
    { 0 }
}

/// CPU-observed elapsed times accumulated across successful rows.
#[derive(Debug, Default)]
pub struct PhaseTiming {
    /// Sum over all sampled rows.
    pub total_us: u64,
    /// Maximum observed duration of this phase in a single row.
    pub max_us: u64,
}

impl PhaseTiming {
    fn record(&mut self, start: u64, end: u64) {
        let elapsed = end.saturating_sub(start);
        self.total_us += elapsed;
        self.max_us = self.max_us.max(elapsed);
    }
}

/// Timing breakdown for the completed dry-run rows.
#[derive(Debug, Default)]
pub struct MonoRowTiming {
    /// Number of successfully transmitted and latched rows.
    pub rows: usize,
    /// Copying the prepacked row and setting its DMA length.
    pub stage: PhaseTiming,
    /// Resetting TX, preparing DMA, and priming the FIFO.
    pub prime: PhaseTiming,
    /// From the SPH/CKV hook through the software observation of TX idle.
    pub tx: PhaseTiming,
    /// Returning the I2S and DMA buffer to the row transmitter.
    pub reclaim: PhaseTiming,
    /// SPH, CKV and LE row-end sequence.
    pub latch: PhaseTiming,
}

impl MonoRowTiming {
    pub(super) fn record_row(
        &mut self,
        [stage, prime, tx, idle, reclaimed]: [u64; 5],
        latch: u64,
        done: u64,
    ) {
        self.stage.record(stage, prime);
        self.prime.record(prime, tx);
        self.tx.record(tx, idle);
        self.reclaim.record(idle, reclaimed);
        self.latch.record(latch, done);
        self.rows += 1;
    }

    /// Sum of the measured row phases. Gaps and between-pass work are excluded.
    pub fn total_us(&self) -> u64 {
        self.stage.total_us + self.prime.total_us + self.tx.total_us
            + self.reclaim.total_us + self.latch.total_us
    }
}

/// Timing measured on the CPU around complete passes of the dry waveform.
#[derive(Debug)]
pub struct MonoDryTiming {
    /// Number of completed passes.
    pub passes: usize,
    /// Shortest pass, including vertical start and inter-pass delay.
    pub min_pass_us: u64,
    /// Longest pass.
    pub max_pass_us: u64,
    /// Total scan time, including between-pass checks.
    pub scan_us: u64,
    /// Breakdown of row execution time.
    pub row_timing: MonoRowTiming,
    /// Individual grayscale drawing frame times, excluding inter-frame rail checks.
    /// Zero for modes without a grayscale drawing phase.
    pub gray_phase_us: [u64; GRAY_PHASES],
    /// Number and min/max duration of cleaning frames using bitmap conversion.
    pub bitmap_clean_frames: usize,
    pub bitmap_clean_min_us: u64,
    pub bitmap_clean_max_us: u64,
    /// Optional explicit vendor-style scan trace; all logging after shutdown.
    pub vendor_trace: Option<VendorClearTrace>,
    /// Optional first-frame I2S, GPIO matrix, descriptor and data snapshot.
    pub vendor_registers: Option<[u32; 24]>,
}

/// CPU-observed diagnostics, not electrical measurements.
#[derive(Debug)]
pub struct VendorClearTrace {
    /// Live PMIC ENABLE,VADJ,VCOM1,VCOM2,UPSEQ0/1,DWNSEQ0/1,PG.
    pub pmic: [u8; 9],
    /// For each clear frame: gate-start duration, frame duration, gap since
    /// previous frame (including power checks). All in microseconds.
    pub frames: [[u64; 3]; 49],
    /// First four rows of first two frames, relative to frame start:
    /// start callback, EOF callback, latch complete (not physical edges).
    pub rows: [[[u64; 3]; 4]; 2],
}

type ScanResult<I, P, T> = Result<MonoDryTiming, Inkplate5v2BusError<I, P, T>>;

/// Report the scan and shutdown separately so a scan failure cannot hide
/// an unverified shutdown.
#[cfg(any(feature = "inkplate-mono-refresh", feature = "inkplate-direct-clear-powered"))]
pub struct MonoRefreshCheck<I, P, T> {
    /// Completed scan timing or the first preparation/scan failure.
    pub scan: ScanResult<I, P, T>,
    /// Power-off and pad-release result.
    pub shutdown: super::Inkplate5v2Result<I, P, T>,
}

// The logic-only 240 MHz run took 2.28 seconds. Bound an experimental
// energized run with margin for power checks. This is a diagnostic
// deadline, not a panel waveform specification.
#[cfg(any(feature = "inkplate-mono-refresh", feature = "inkplate-direct-clear-powered"))]
const POWERED_SCAN_BUDGET_US: u64 = 4_000_000;

impl<TX: Inkplate5v2Dma, I2C: I2c, DELAY: PowerDelay, P: Inkplate5v2ControlPin>
    Inkplate5v2Bus<TX, I2C, DELAY, P>
{
    /// Run one complete monochrome waveform with logic power only.
    /// The caller must arm the diagnostic and supervise it with a watchdog.
    pub fn check_mono_dry(&mut self) -> ScanResult<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        self.mono_row_timing = MonoRowTiming::default();
        let result = self.run_mono_dry();
        let shutdown = self.shutdown_panel();
        self.faulted = true;
        shutdown.and(result)
    }

    /// Exercise exactly the normal library clear waveform, without bias,
    /// OE, PCNT or per-row timing. The caller must arm a one-shot watchdog.
    #[cfg(feature = "inkplate-direct-clear-dry")]
    pub fn check_direct_clear_dry(&mut self) -> ScanResult<I2C::Error, P::Error, TX::Error> {
        self.run_direct_clear_dry(false)
    }

    /// The same logic-only clearing sequence, with CPU phase timestamps.
    /// No PCNT sampling or panel bias. Use only for locating overhead,
    /// not as the baseline for uninstrumented timing.
    #[cfg(feature = "inkplate-direct-clear-dry")]
    pub fn check_direct_clear_profile(&mut self) -> ScanResult<I2C::Error, P::Error, TX::Error> {
        self.run_direct_clear_dry(true)
    }

    #[cfg(feature = "inkplate-direct-clear-dry")]
    fn run_direct_clear_dry(&mut self, profile: bool) -> ScanResult<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        self.diagnostic_uninstrumented = !profile;
        self.release_sph_on_eof = true;
        self.mono_row_timing = MonoRowTiming::default();
        let result = self.prepare_logic_row_diagnostic().and_then(|()| {
            self.scan_passes(false, MonoPattern::Checkerboard, clear_passes())
        });
        let shutdown = self.shutdown_panel();
        self.faulted = true;
        shutdown.and(result)
    }

    /// One explicitly armed clear using the hardware-tested direct sender.
    /// No arbitrary image or powered bus is exposed. A watchdog must be
    /// active; both the scan and the verified shutdown are reported.
    #[cfg(feature = "inkplate-direct-clear-powered")]
    pub fn check_direct_clear_powered(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        self.run_direct_powered(MonoPattern::Checkerboard, clear_passes())
    }

    /// Show a fixed eight-shade image with the same direct transport.
    /// General framebuffer refresh and arbitrary waveform access remain
    /// locked. The caller must obtain explicit arming and run a watchdog.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_direct_grayscale_powered(&mut self, christmas: bool) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        let pattern = if christmas { MonoPattern::Christmas } else { MonoPattern::Grayscale };
        self.run_direct_powered(pattern, passes(pattern))
    }

    /// Display eight uniform bands without per-row image conversion, to
    /// separate gray-waveform behavior from variable row preparation time.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_direct_bands_powered(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        self.run_direct_powered(MonoPattern::ShadeBands, passes(MonoPattern::ShadeBands))
    }

    /// Same exact eight-shade bytes as the unpaced bands, but insert a
    /// fixed 45 us gap before subsequent rows of drawing frames only.
    /// This approaches the already observed ~62 ms image drawing frames
    /// without altering the source clock, pulse count, waveform or cleaning.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_direct_bands_paced(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        self.run_direct_powered(MonoPattern::ShadeBandsPaced, passes(MonoPattern::ShadeBandsPaced))
    }

    /// Same target and drive bytes as the prepacked bands, but use the
    /// same source bitmap lookup and every-second-row packing as Christmas.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_direct_bands_bitmap(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        self.run_direct_powered(MonoPattern::ShadeBandsBitmap, passes(MonoPattern::ShadeBandsBitmap))
    }

    /// Keep the successful bitmap drawing path and generate the last
    /// complete cleaning cycle through the same image lookup path.
    /// No extra frames, rail changes or increased scan deadline.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_direct_bands_bitmap_clean(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        self.run_direct_powered(MonoPattern::ShadeBandsBitmapClean, passes(MonoPattern::ShadeBandsBitmapClean))
    }

    /// Independent spatial control using the existing vendor mono sequence.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_direct_mono_bands(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        self.run_direct_powered(MonoPattern::MonoBands, passes(MonoPattern::MonoBands))
    }

    #[cfg(feature = "inkplate-direct-clear-powered")]
    fn run_direct_powered(&mut self, pattern: MonoPattern, sequence: impl Iterator<Item = (Pass, usize)>) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return MonoRefreshCheck {
                scan: Err(Inkplate5v2BusError::Faulted),
                shutdown: Err(Inkplate5v2BusError::Faulted),
            };
        }
        self.diagnostic_uninstrumented = true;
        self.release_sph_on_eof = true;
        self.mono_row_timing = MonoRowTiming::default();
        let scan = self.prepare_powered_refresh().and_then(|()| {
            self.scan_passes(true, pattern, sequence)
        });
        let shutdown = if self.power.state() == super::PowerState::Uninitialized {
            Ok(())
        } else {
            self.shutdown_inner(false, true)
        };
        self.faulted = true;
        MonoRefreshCheck { scan, shutdown }
    }

    fn run_mono_dry(&mut self) -> ScanResult<I2C::Error, P::Error, TX::Error> {
        self.prepare_logic_row_diagnostic()?;
        self.scan_mono(false, MonoPattern::Checkerboard)
    }

    /// Run one supervised, fixed-pattern refresh, then shut down the panel.
    /// The caller must obtain explicit operator arming and start a watchdog.
    /// This does not expose a powered bus or unlock the general display API.
    #[cfg(feature = "inkplate-mono-refresh")]
    pub fn check_mono_refresh(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        self.check_mono_pattern(MonoPattern::Checkerboard)
    }

    /// Show the selected fixed image using the supervised one-shot refresh.
    /// The caller must arm it explicitly and supervise it with a watchdog.
    #[cfg(feature = "inkplate-mono-refresh")]
    pub fn check_mono_pattern(
        &mut self,
        pattern: MonoPattern,
    ) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return MonoRefreshCheck {
                scan: Err(Inkplate5v2BusError::Faulted),
                shutdown: Err(Inkplate5v2BusError::Faulted),
            };
        }
        self.mono_row_timing = MonoRowTiming::default();
        let scan = self.run_mono_refresh(pattern);
        let shutdown = if self.power.state() == super::PowerState::Uninitialized {
            Ok(())
        } else {
            // Use the bias diagnostic's cleanup, including restoration of
            // the PWR_GOOD pull after the awake-off checks have passed.
            self.shutdown_inner(false, true)
        };
        self.faulted = true;
        MonoRefreshCheck { scan, shutdown }
    }

    /// Compare the same fixed bands on the patched HAL sender, with
    /// the row timing instrumentation disabled just as in the direct
    /// sender. Uses the caller-selected WS or BCK/EOF board route and
    /// the established one-shot power sequence and deadline.
    #[cfg(feature = "inkplate-mono-refresh")]
    pub fn check_hal_bands(&mut self, grayscale: bool) -> MonoRefreshCheck<I2C::Error, P::Error, TX::Error> {
        self.diagnostic_uninstrumented = true;
        self.check_mono_pattern(if grayscale { MonoPattern::ShadeBands } else { MonoPattern::MonoBands })
    }

    #[cfg(feature = "inkplate-mono-refresh")]
    fn run_mono_refresh(&mut self, pattern: MonoPattern) -> ScanResult<I2C::Error, P::Error, TX::Error> {
        self.prepare_powered_refresh()?;
        self.scan_mono(true, pattern)
    }

    fn verify_mono_power(&mut self, powered: bool) -> super::Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        if powered {
            self.power.verify_live_rails().map_err(Inkplate5v2BusError::Power)
        } else {
            self.power.verify_logic_ready(true).map_err(Inkplate5v2BusError::Power)?;
            Ok(())
        }
    }

    fn scan_mono(&mut self, powered: bool, pattern: MonoPattern) -> ScanResult<I2C::Error, P::Error, TX::Error> {
        self.scan_passes(powered, pattern, passes(pattern))
    }

    fn scan_passes(&mut self, powered: bool, pattern: MonoPattern, sequence: impl Iterator<Item = (Pass, usize)>) -> ScanResult<I2C::Error, P::Error, TX::Error> {
        let started = self.power.now_us();
        let mut timing = MonoDryTiming {
            passes: 0,
            min_pass_us: u64::MAX,
            max_pass_us: 0,
            scan_us: 0,
            row_timing: MonoRowTiming::default(),
            gray_phase_us: [0; GRAY_PHASES],
            bitmap_clean_frames: 0,
            bitmap_clean_min_us: u64::MAX,
            bitmap_clean_max_us: 0,
            vendor_trace: None,
            vendor_registers: None,
        };
        for (pass, repeat) in sequence {
            let varies_by_row = match pass {
                Pass::Uniform(_) => false,
                Pass::UniformBitmap { .. } => true,
                Pass::Draw { .. } => pattern == MonoPattern::Departures,
                Pass::Gray { .. } => !matches!(pattern, MonoPattern::ShadeBands | MonoPattern::ShadeBandsPaced),
            };
            let pack_row = |y| PackedMonoRow::new(&pass.row(pattern, y))
                .map_err(|_| Inkplate5v2BusError::RowLength);
            let templates = if varies_by_row {
                None
            } else {
                Some([pack_row(0)?, pack_row(INKPLATE5V2_ROWS / 2)?])
            };
            for _ in 0..repeat {
                self.verify_mono_power(powered)?;
                let start = self.power.now_us();
                self.start_frame_inner()?;
                let mut image_row = PackedMonoRow([0; INKPLATE5V2_ROW_BYTES]);
                for y in 0..INKPLATE5V2_ROWS {
                    // Match the previously exercised drawing cadence, not
                    // by adding powered frames or changing the LUT, but
                    // by inserting a bounded inter-row gap at the same
                    // point where image conversion normally runs. The
                    // preceding row has drained and been latched.
                    if y != 0 && pattern == MonoPattern::ShadeBandsPaced && matches!(pass, Pass::Gray { .. }) {
                        let mut signals = super::Signals { power: &mut self.power, pins: &mut self.pins, frame_latch: None };
                        super::Inkplate5v2Signals::busy_wait_us(&mut signals, 45);
                    }
                    #[cfg(any(feature = "inkplate-mono-refresh", feature = "inkplate-direct-clear-powered"))]
                    if powered && self.power.now_us().saturating_sub(started) >= POWERED_SCAN_BUDGET_US {
                        return Err(Inkplate5v2BusError::ScanTimedOut);
                    }
                    let row = if let Some(rows) = &templates {
                        &rows[usize::from(y >= INKPLATE5V2_ROWS / 2)]
                    } else {
                        if y % 2 == 0 {
                            image_row = pack_row(y)?;
                        }
                        &image_row
                    };
                    self.write_row_using(INKPLATE5V2_ROW_BYTES, |tx| tx.stage_packed_row(row))?;
                    self.next_row_inner()?;
                }
                self.end_frame_inner()?;
                let elapsed = self.power.now_us().saturating_sub(start);
                if let Pass::Gray { phase } = pass {
                    timing.gray_phase_us[phase] = elapsed;
                }
                if matches!(pass, Pass::UniformBitmap { .. }) {
                    timing.bitmap_clean_frames += 1;
                    timing.bitmap_clean_min_us = timing.bitmap_clean_min_us.min(elapsed);
                    timing.bitmap_clean_max_us = timing.bitmap_clean_max_us.max(elapsed);
                }
                timing.passes += 1;
                timing.min_pass_us = timing.min_pass_us.min(elapsed);
                timing.max_pass_us = timing.max_pass_us.max(elapsed);
                // Return SPV low for the logic-only power readback before the
                // next pass. It stays low in the final prepared state as well.
                if !powered {
                    self.power.set_spv(false).map_err(Inkplate5v2BusError::Power)?;
                }
            }
        }
        self.verify_mono_power(powered)?;
        timing.scan_us = self.power.now_us().saturating_sub(started);
        timing.row_timing = core::mem::take(&mut self.mono_row_timing);
        Ok(timing)
    }
}

// The concrete board transport retains exclusive ownership of I2S and
// DMA; the generic pin handles retain ownership of SPH, CKV and LE.
// Only the guarded, fixed clear sequence has an armed powered entry.
#[cfg(all(feature = "esp32", feature = "inkplate-direct-clear-dry"))]
impl<I2C: I2c, DELAY: PowerDelay, P: Inkplate5v2ControlPin>
    Inkplate5v2Bus<super::Inkplate5v2Tx, I2C, DELAY, P>
{
    /// Bias-off vendor-equivalent uniform scan experiment. No powered
    /// entry point. Caller must arm the existing watchdog.
    #[cfg(not(feature = "inkplate-direct-clear-powered"))]
    pub fn check_vendor_clear_dry(&mut self) -> ScanResult<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        self.run_vendor_clear_dry(false, false, || {}, || {})
    }

    /// The same scanner with conservative latch delays restored and four
    /// sampled rows at the beginning of the first frame. The callbacks
    /// are for bias-off pad counters only; no serial logging in the scan.
    #[cfg(not(feature = "inkplate-direct-clear-powered"))]
    pub fn check_vendor_clear_guarded_dry(
        &mut self,
        begin_capture: impl FnMut(),
        sample_row: impl FnMut(),
    ) -> ScanResult<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        self.run_vendor_clear_dry(true, false, begin_capture, sample_row)
    }

    /// Same guarded logic-only clear, without PCNT instrumentation.
    /// Snapshot static register and descriptor words before first TX.
    #[cfg(not(feature = "inkplate-direct-clear-powered"))]
    pub fn check_vendor_register_dry(&mut self) -> ScanResult<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        self.run_vendor_clear_dry(true, true, || {}, || {})
    }

    #[cfg(not(feature = "inkplate-direct-clear-powered"))]
    fn run_vendor_clear_dry(
        &mut self,
        guarded: bool,
        register_trace: bool,
        begin_capture: impl FnMut(),
        sample_row: impl FnMut(),
    ) -> ScanResult<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        self.diagnostic_uninstrumented = true;
        let result = self.prepare_logic_row_diagnostic().and_then(|()| self.scan_vendor_clear(false, guarded, false, false, register_trace, None, begin_capture, sample_row));
        let shutdown = self.shutdown_panel();
        self.faulted = true;
        shutdown.and(result)
    }

    /// Explicitly armed, guarded vendor-style clear. Same 49 fixed
    /// frames as the existing direct clear. Never exposes arbitrary
    /// waveforms or unguarded powered row timing.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_vendor_clear_powered(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        self.run_vendor_clear_powered(false, false, false)
    }

    /// Same guarded clear, with explicit CPU timing and live PMIC readbacks.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_vendor_clear_trace(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        self.run_vendor_clear_powered(true, false, false)
    }

    /// Same guarded trace; use the full between-frame verification's
    /// fresh output latch for the two SPV writes, without extra reads.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_vendor_clear_cached_spv(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        self.run_vendor_clear_powered(true, true, false)
    }

    /// Same cached-SPV clear, with a nominal 1 us low guard on each
    /// of the four vertical initialization CKV pulses.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn check_vendor_clear_gate_guard(&mut self) -> MonoRefreshCheck<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        self.run_vendor_clear_powered(true, true, true)
    }

    #[cfg(feature = "inkplate-direct-image-powered")]
    fn run_vendor_clear_powered(&mut self, trace: bool, cached_spv: bool, guard_gate: bool) -> MonoRefreshCheck<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        if self.faulted {
            return MonoRefreshCheck {
                scan: Err(Inkplate5v2BusError::Faulted),
                shutdown: Err(Inkplate5v2BusError::Faulted),
            };
        }
        self.diagnostic_uninstrumented = true;
        let scan = self.prepare_powered_refresh().and_then(|()| {
            let evidence = if trace {
                Some(VendorClearTrace {
                    pmic: self.power.trace_live_pmic().map_err(Inkplate5v2BusError::Power)?,
                    frames: [[0; 3]; 49],
                    rows: [[[0; 3]; 4]; 2],
                })
            } else {
                None
            };
            self.scan_vendor_clear(true, true, cached_spv, guard_gate, trace, evidence, || {}, || {})
        });
        let shutdown = if self.power.state() == super::PowerState::Uninitialized {
            Ok(())
        } else {
            self.shutdown_inner(false, true)
        };
        self.faulted = true;
        MonoRefreshCheck { scan, shutdown }
    }

    fn scan_vendor_clear(
        &mut self,
        powered: bool,
        guarded: bool,
        cached_spv: bool,
        guard_gate: bool,
        register_trace: bool,
        trace: Option<VendorClearTrace>,
        mut begin_capture: impl FnMut(),
        mut sample_row: impl FnMut(),
    ) -> ScanResult<I2C::Error, P::Error, <super::Inkplate5v2Tx as Inkplate5v2Dma>::Error> {
        use crate::i2s_parallel::reference_row::VendorEdge;
        use super::BoardRowStartError;
        // Never allow the unguarded experiment to run with bias.
        if (powered && !guarded) || (cached_spv && !powered) {
            return Err(Inkplate5v2BusError::Faulted);
        }
        let started = self.power.now_us();
        let mut timing = MonoDryTiming {
            passes: 0,
            min_pass_us: u64::MAX,
            max_pass_us: 0,
            scan_us: 0,
            row_timing: MonoRowTiming::default(),
            gray_phase_us: [0; GRAY_PHASES],
            bitmap_clean_frames: 0,
            bitmap_clean_min_us: u64::MAX,
            bitmap_clean_max_us: 0,
            vendor_trace: trace,
            vendor_registers: register_trace.then_some([0; 24]),
        };
        let mut previous_end = None;
        for (pass, repeat) in clear_passes() {
            let row = PackedMonoRow::new(&pass.row(MonoPattern::Checkerboard, 0))
                .map_err(|_| Inkplate5v2BusError::RowLength)?;
            for _ in 0..repeat {
                let frame_latch = if cached_spv {
                    Some(self.power.verify_live_rails_snapshot()
                        .map_err(Inkplate5v2BusError::Power)?.expander.output_port0)
                } else {
                    self.verify_mono_power(powered)?;
                    None
                };
                let start = self.power.now_us();
                // Bound the entire immutable frame as well as each DMA row.
                // Powered builds additionally retain the 4 s scan budget.
                // Include frame-start/staging work in the remaining budget.
                // One copy/descriptor per frame, not per physical row.
                self.tx.stage_packed_row(&row).map_err(Inkplate5v2BusError::Dma)?;
                let gate_start = self.power.now_us();
                self.start_frame_with_latch(frame_latch, guard_gate)?;
                let gate_end = self.power.now_us();
                let mut trace_row = 0usize;
                let frame = timing.passes;
                let trace_on = timing.vendor_trace.is_some() && frame < 2;
                let mut samples_left = if !powered && guarded && !register_trace && timing.passes == 0 { 4 } else { 0 };
                if samples_left != 0 {
                    begin_capture();
                }
                let frame_budget_us = 100_000u64;
                #[cfg(feature = "inkplate-direct-clear-powered")]
                let frame_budget_us = if powered {
                    let remaining = POWERED_SCAN_BUDGET_US.saturating_sub(self.power.now_us().saturating_sub(started));
                    if remaining == 0 {
                        return Err(Inkplate5v2BusError::ScanTimedOut);
                    }
                    frame_budget_us.min(remaining)
                } else {
                    frame_budget_us
                };
                let pins = &mut self.pins;
                let delay = esp_hal::delay::Delay::new();
                let snapshot = if frame == 0 { timing.vendor_registers.as_mut() } else { None };
                self.tx.tx.send_vendor_uniform_frame(esp_hal::time::Duration::from_micros(frame_budget_us), snapshot, |edge| {
                    match edge {
                        VendorEdge::Start => {
                            if trace_on && trace_row < 4 {
                                if let Some(t) = timing.vendor_trace.as_mut() {
                                    t.rows[frame][trace_row][0] = profile_now_us().saturating_sub(gate_start);
                                }
                            }
                            pins.sph.set_low()?;
                            pins.ckv.set_high()
                        }
                        VendorEdge::Eof => {
                            if trace_on && trace_row < 4 {
                                if let Some(t) = timing.vendor_trace.as_mut() {
                                    t.rows[frame][trace_row][1] = profile_now_us().saturating_sub(gate_start);
                                }
                            }
                            pins.sph.set_high()
                        },
                        VendorEdge::Latch => {
                            pins.ckv.set_low()?;
                            if guarded { delay.delay_micros(1); }
                            pins.le.set_high()?;
                            if guarded { delay.delay_micros(1); }
                            pins.le.set_low()?;
                            if guarded { delay.delay_micros(1); }
                            if trace_on && trace_row < 4 {
                                if let Some(t) = timing.vendor_trace.as_mut() {
                                    t.rows[frame][trace_row][2] = profile_now_us().saturating_sub(gate_start);
                                }
                                trace_row += 1;
                            }
                            if samples_left != 0 {
                                sample_row();
                                samples_left -= 1;
                            }
                            Ok(())
                        }
                    }
                }).map_err(|error| match error {
                    BoardRowStartError::Dma(error) => Inkplate5v2BusError::Dma(error),
                    BoardRowStartError::Control(error) => Inkplate5v2BusError::Gpio(error),
                })?;
                // Only mark all rows complete after successful bounded DMA.
                self.completed_rows = INKPLATE5V2_ROWS;
                self.end_frame_inner()?;
                let end = self.power.now_us();
                let elapsed = end.saturating_sub(start);
                if let Some(t) = timing.vendor_trace.as_mut() {
                    if let Some(slot) = t.frames.get_mut(frame) {
                        *slot = [gate_end.saturating_sub(gate_start),
                            end.saturating_sub(gate_start),
                            previous_end.map_or(0, |p| gate_start.saturating_sub(p))];
                    }
                }
                previous_end = Some(end);
                timing.passes += 1;
                timing.min_pass_us = timing.min_pass_us.min(elapsed);
                timing.max_pass_us = timing.max_pass_us.max(elapsed);
                if !powered {
                    self.power.set_spv(false).map_err(Inkplate5v2BusError::Power)?;
                }
            }
        }
        self.verify_mono_power(powered)?;
        timing.scan_us = self.power.now_us().saturating_sub(started);
        #[cfg(feature = "inkplate-direct-clear-powered")]
        if powered && timing.scan_us >= POWERED_SCAN_BUDGET_US {
            return Err(Inkplate5v2BusError::ScanTimedOut);
        }
        Ok(timing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepacked_mono_rows_have_the_expected_wire_layout() -> Result<(), crate::i2s_parallel::PackError> {
        let pass = Pass::Draw { white: 0xaa };
        let top = pass.row(MonoPattern::Checkerboard, 0);
        let bottom = pass.row(MonoPattern::Checkerboard, INKPLATE5V2_ROWS / 2);
        let top = PackedMonoRow::new(&top)?;
        let bottom = PackedMonoRow::new(&bottom)?;
        for (row, left, right) in [(top, 0xaa, 0x55), (bottom, 0x55, 0xaa)] {
            let bytes = row.as_bytes();
            assert_eq!(bytes[..160], [left; 160]);
            assert_eq!(bytes[160..320], [right; 160]);
            assert_eq!(bytes[320..], [0; 16]);
        }
        Ok(())
    }

    #[test]
    fn inverse_checkerboard_switches_every_field_in_both_drawing_phases() {
        for white in [0xff, 0xaa] {
            let pass = Pass::Draw { white };
            let top = pass.row(MonoPattern::InvertedCheckerboard, 0);
            let bottom = pass.row(MonoPattern::InvertedCheckerboard, INKPLATE5V2_ROWS - 1);
            assert_eq!([top[0], top[160], bottom[0], bottom[160]], [white, 0x55, 0x55, white]);
        }
    }

    #[test]
    fn demo_bitmap_preserves_black_white_and_pixel_order() {
        assert_eq!(&DEPARTURES[..PBM_HEADER.len()], PBM_HEADER);
        let mut bytes = [0; 4];
        write_departure_pixels(&mut bytes, &[0b10_00_01_11], 0xaa);
        assert_eq!(bytes, [0x5a, 0xaa, 0xa5, 0x55]);
        let pass = Pass::Draw { white: 0xff };
        let first = pass.row(MonoPattern::Departures, 0);
        assert_eq!(first, pass.row(MonoPattern::Departures, 1));
        assert_eq!(first[..PIXEL_BYTES], [0x55; PIXEL_BYTES]);
        let last = pass.row(MonoPattern::Departures, INKPLATE5V2_ROWS - 1);
        assert_eq!(last[..PIXEL_BYTES], [0xff; PIXEL_BYTES]);
        assert_eq!(last[PIXEL_BYTES..], [0; 16]);
    }

    #[cfg(feature = "inkplate-direct-clear-dry")]
    #[test]
    fn direct_clear_rows_match_core_uniform_waveform() {
        use epdpi::waveform::WaveformEngine;
        let expected = Ed052tc4::CLEAR_SEQUENCE.iter().copied()
            .chain(core::iter::once((Ed052tc4::POST_REFRESH_CODE, 1)));
        let mut actual = clear_passes();
        let mut frames = 0;
        for (code, repeat) in expected {
            let Some((pass, count)) = actual.next() else {
                panic!("missing clear pass");
            };
            assert_eq!(repeat, count);
            let mut reference = [0; INKPLATE5V2_ROW_BYTES];
            WaveformEngine::uniform_scanline::<Ed052tc4>(code, &mut reference);
            assert_eq!(pass.row(MonoPattern::Checkerboard, 0), reference);
            assert_eq!(pass.row(MonoPattern::Checkerboard, INKPLATE5V2_ROWS - 1), reference);
            frames += repeat;
        }
        assert!(actual.next().is_none());
        assert_eq!(frames, 49);
    }

    #[test]
    fn shade_bands_match_core_waveform_at_each_physical_level() {
        use epdpi::waveform::WaveformEngine;
        let mut gray4 = [0; Ed052tc4::FB_STRIDE_BYTES];
        for (shade, band) in gray4.chunks_exact_mut(Ed052tc4::FB_STRIDE_BYTES / 8).enumerate() {
            band.fill((shade * 0x22) as u8);
        }
        for phase in 0..GRAY_PHASES {
            let mut reference = [0; INKPLATE5V2_ROW_BYTES];
            WaveformEngine::gray_scanline::<Ed052tc4>(&gray4, phase, &mut reference);
            let pass = Pass::Gray { phase };
            assert_eq!(pass.row(MonoPattern::ShadeBands, 0), reference);
            assert_eq!(pass.row(MonoPattern::ShadeBands, INKPLATE5V2_ROWS - 1), reference);
            assert_eq!(pass.row(MonoPattern::ShadeBandsPaced, 0), reference);
            assert_eq!(pass.row(MonoPattern::ShadeBandsPaced, INKPLATE5V2_ROWS - 1), reference);
            for y in 0..INKPLATE5V2_ROWS {
                let bitmap = pass.row(MonoPattern::ShadeBandsBitmap, y);
                assert_eq!(bitmap, reference);
                assert_eq!(PackedMonoRow::new(&bitmap).unwrap().as_bytes(),
                    PackedMonoRow::new(&reference).unwrap().as_bytes());
            }
        }
        assert_eq!(passes(MonoPattern::ShadeBands).map(|(_, n)| n).sum::<usize>(), 58);
        assert_eq!(passes(MonoPattern::ShadeBandsPaced).map(|(_, n)| n).sum::<usize>(), 58);
        assert_eq!(passes(MonoPattern::ShadeBandsBitmap).map(|(_, n)| n).sum::<usize>(), 58);
        assert_eq!(passes(MonoPattern::MonoBands).map(|(_, n)| n).sum::<usize>(), 53);
    }

    #[test]
    fn bitmap_clean_preserves_every_waveform_frame_and_row() {
        let baseline = passes(MonoPattern::ShadeBandsBitmap);
        let candidate = passes(MonoPattern::ShadeBandsBitmapClean);
        let mut bitmap_frames = 0;
        let mut groups = 0;
        for ((expected, n), (actual, m)) in baseline.zip(candidate) {
            assert_eq!(n, m);
            if matches!(actual, Pass::UniformBitmap { .. }) {
                assert!((5..=7).contains(&groups));
                bitmap_frames += m;
            }
            for y in 0..INKPLATE5V2_ROWS {
                let reference = expected.row(MonoPattern::ShadeBandsBitmap, y);
                let row = actual.row(MonoPattern::ShadeBandsBitmapClean, y);
                assert_eq!(row, reference);
                assert_eq!(PackedMonoRow::new(&row).unwrap().as_bytes(),
                    PackedMonoRow::new(&reference).unwrap().as_bytes());
            }
            groups += 1;
        }
        assert_eq!(groups, 18);
        assert_eq!(bitmap_frames, 23);
    }

    #[test]
    fn grayscale_refresh_uses_all_nine_phases_and_finishes_with_skip() {
        assert_eq!(passes(MonoPattern::Grayscale).map(|(_, n)| n).sum::<usize>(), 58);
        for (phase, (pass, repeat)) in passes(MonoPattern::Grayscale).skip(8).take(9).enumerate() {
            assert!(matches!(pass, Pass::Gray { phase: actual } if actual == phase));
            assert_eq!(repeat, 1);
        }
        assert!(matches!(passes(MonoPattern::Grayscale).last(), Some((Pass::Uniform(0xff), 1))));
        assert_eq!(passes(MonoPattern::Departures).map(|(_, n)| n).sum::<usize>(), 53);
    }

    #[test]
    fn grayscale_byte_order_matches_the_core_waveform_engine_for_all_shades() {
        use epdpi::waveform::WaveformEngine;
        const SHADES: usize = 8;
        for (phase, drive_bytes) in GRAY_DRIVE_BYTES.iter().enumerate() {
            for left in 0..SHADES {
                for right in 0..SHADES {
                    let mut logical_row = [0; INKPLATE5V2_ROW_BYTES];
                    // Expand the two 3-bit shades into four logical Gray4 pixels.
                    let [left, right] = [left, right].map(|value| (value * 2) as u8);
                    let gray4 = [left << 4 | left, right << 4 | right];
                    WaveformEngine::gray_scanline::<Ed052tc4>(&gray4, phase, &mut logical_row);
                    let shade_pair = usize::from((left / 2) << 4 | (right / 2));
                    assert_eq!(drive_bytes[shade_pair], logical_row[0]);
                }
            }
            let pass = Pass::Gray { phase };
            let first = pass.row(MonoPattern::Grayscale, 0);
            assert_eq!(first, pass.row(MonoPattern::Grayscale, 1));
            assert_eq!(first[PIXEL_BYTES..], [0; 16]);
        }
    }

    #[test]
    fn christmas_image_uses_eight_shades_and_the_grayscale_recipe() {
        let mut shades = 0u16;
        for &pair in CHRISTMAS {
            shades |= (1 << (pair >> 4)) | (1 << (pair & 0x0f));
        }
        assert_eq!(shades, 0xff);
        assert_eq!(passes(MonoPattern::Christmas).map(|(_, n)| n).sum::<usize>(), 58);
        let pass = Pass::Gray { phase: 3 };
        let row = pass.row(MonoPattern::Christmas, 264);
        assert_eq!(row, pass.row(MonoPattern::Christmas, 265));
        assert_ne!(row, pass.row(MonoPattern::Grayscale, 264));
        assert_eq!(row[PIXEL_BYTES..], [0; 16]);
    }

    #[test]
    fn row_timing_aggregates_phases_without_counting_gaps() {
        let mut timing = MonoRowTiming::default();
        timing.record_row([10, 12, 15, 25, 26], 30, 34);
        timing.record_row([40, 41, 46, 58, 60], 61, 64);
        assert_eq!(timing.rows, 2);
        let phases = [&timing.stage, &timing.prime, &timing.tx, &timing.reclaim, &timing.latch];
        assert_eq!(phases.map(|phase| phase.total_us), [3, 8, 22, 3, 7]);
        assert_eq!(phases.map(|phase| phase.max_us), [2, 5, 12, 2, 4]);
        assert_eq!(timing.total_us(), 43);
    }

    #[test]
    fn monochrome_pattern_uses_both_vendor_drawing_passes() {
        let pass = Pass::Draw { white: 0xff };
        let top = pass.row(MonoPattern::Checkerboard, 0);
        let bottom = pass.row(MonoPattern::Checkerboard, INKPLATE5V2_ROWS / 2);
        assert_eq!([top[0], top[160], bottom[0], bottom[160]], [0x55, 0xff, 0xff, 0x55]);
        let pass = Pass::Draw { white: 0xaa };
        let top = pass.row(MonoPattern::Checkerboard, 0);
        let bottom = pass.row(MonoPattern::Checkerboard, INKPLATE5V2_ROWS / 2);
        assert_eq!([top[0], top[160], bottom[0], bottom[160]], [0x55, 0xaa, 0xaa, 0x55]);
        assert_eq!(top[320..], [0; 16]);
    }
}
