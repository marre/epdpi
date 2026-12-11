//! Exercise the public epdpi driver on the Inkplate 5 Gen 2.

use core::fmt::Debug;

use epdpi::{Ed052tc4, EpdDisplayBuilder, EpdFrameBuffer, EpdPanel, EpdParallelBus, RefreshMode};
use epdpi_esp::inkplate5v2_bus::FullRefreshTiming;
use esp_hal::{psram::Psram, time::Instant};
use esp_println::println;

const SOURCE_WIDTH: usize = 640;
const SOURCE_HEIGHT: usize = 360;
const SOURCE_STRIDE: usize = SOURCE_WIDTH / 2;
const CHRISTMAS: &[u8; SOURCE_STRIDE * SOURCE_HEIGHT] =
    include_bytes!("../../../epdpi-esp/assets/inkplate-christmas-gray.bin");

pub(super) fn log_scan_timing(timing: FullRefreshTiming) {
    println!(
        "Panel scan: {} frames; min/max={} / {} us; scan={} us (excludes ramp and shutdown).",
        timing.frames, timing.min_frame_us, timing.max_frame_us, timing.scan_us,
    );
    println!(
        "Refresh phases: logic={} us; bias={} us; shutdown={} us; frames={} us; between frames={} us.",
        timing.logic_prepare_us,
        timing.bias_prepare_us,
        timing.shutdown_us,
        timing.frame_total_us,
        timing.scan_us.saturating_sub(timing.frame_total_us),
    );
    println!(
        "Frame groups: uniform={} frames / {} us; image={} frames / {} us.",
        timing.uniform_frames,
        timing.uniform_frame_us,
        timing.frames.saturating_sub(timing.uniform_frames),
        timing.frame_total_us.saturating_sub(timing.uniform_frame_us),
    );
    #[cfg(feature = "library-refresh-profiled")]
    println!(
        "Uniform phases: rail check={} us; vertical start={} us; sender={} us; other={} us.",
        timing.uniform_rail_check_us,
        timing.uniform_gate_us,
        timing.uniform_sender_us,
        timing.uniform_frame_us
            .saturating_sub(timing.uniform_rail_check_us)
            .saturating_sub(timing.uniform_gate_us)
            .saturating_sub(timing.uniform_sender_us),
    );
    #[cfg(feature = "library-refresh-profiled")]
    println!(
        "Individual rows: count={}; prepare={} us; stage={} us; transport={} us; latch={} us.",
        timing.profiled_rows,
        timing.row_prepare_us,
        timing.row_stage_us,
        timing.row_transport_us,
        timing.row_latch_us,
    );
    #[cfg(not(feature = "library-refresh-profiled"))]
    println!("Individual-row profiling: DISABLED (frame timing and safety checks active).");
}

/// Artwork rendered through the public `EpdDisplay` API in the board example.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ExampleImage {
    Christmas,
    #[cfg(feature = "library-refresh")]
    Native,
}

impl ExampleImage {
    const fn name(self) -> &'static str {
        match self {
            Self::Christmas => "Christmas",
            #[cfg(feature = "library-refresh")]
            Self::Native => "native-resolution test chart",
        }
    }

    fn draw(self, fb: &mut EpdFrameBuffer<'_, Ed052tc4>) {
        let source = match self {
            Self::Christmas => CHRISTMAS,
            #[cfg(feature = "library-refresh")]
            Self::Native => {
                draw_native(fb);
                return;
            }
        };
        for (y, line) in source.chunks_exact(SOURCE_STRIDE).enumerate() {
            for (pair, &shades) in line.iter().enumerate() {
                let x = pair as u32 * 4;
                let y = y as u32 * 2;
                let left = (shades >> 4) * 2;
                let right = (shades & 0x0f) * 2;
                for dy in 0..2 {
                    fb.set_pixel(x, y + dy, left);
                    fb.set_pixel(x + 1, y + dy, left);
                    fb.set_pixel(x + 2, y + dy, right);
                    fb.set_pixel(x + 3, y + dy, right);
                }
            }
        }
    }
}

/// Deliberately use independent pixels on every row and column, rather
/// than expanding the 640x360 artwork. Include a grayscale ramp, 1/2/4
/// pixel line pairs, checkerboards and asymmetric registration marks.
#[cfg(feature = "library-refresh")]
fn draw_native(fb: &mut EpdFrameBuffer<'_, Ed052tc4>) {
    for y in 0..Ed052tc4::HEIGHT {
        for x in 0..Ed052tc4::WIDTH {
            let shade = match y {
                0..=79 => (x / 160) as u8 * 2,
                80..=279 => {
                    let pitch = if x < 640 { 1 } else if x < 960 { 2 } else { 4 };
                    if (x / pitch) % 2 == 0 { 0 } else { 15 }
                }
                280..=479 => {
                    let pitch = if x < 640 { 1 } else if x < 960 { 2 } else { 4 };
                    if (y / pitch) % 2 == 0 { 0 } else { 15 }
                }
                480..=639 => {
                    let pitch = if x < 640 { 1 } else if x < 960 { 2 } else { 4 };
                    if ((x / pitch) + (y / pitch)) % 2 == 0 { 0 } else { 15 }
                }
                _ => {
                    if x < 32 || (x >= 1216 && y >= 680) || (y == 700 && x < 640) {
                        0
                    } else { 15 }
                }
            };
            fb.set_pixel(x, y, shade);
        }
    }
}

fn white_psram(psram: &mut Psram, required: usize) -> Option<(&mut [u8], usize)> {
    let (ptr, capacity) = psram.raw_parts();
    if ptr.is_null() || capacity < required {
        return None;
    }
    // SAFETY: this firmware assigns this PSRAM range exclusively to the display
    // buffers. The capacity was checked and no allocator uses this range.
    // Initialize every byte before creating references, which borrow Psram.
    let bytes = unsafe {
        ptr.write_bytes(0xff, required);
        core::slice::from_raw_parts_mut(ptr, required)
    };
    Some((bytes, capacity))
}

pub(super) fn image_buffers(
    psram: &mut Psram,
    image: ExampleImage,
) -> Option<(EpdFrameBuffer<'_, Ed052tc4>, &mut [u8])> {
    let (bytes, capacity) = white_psram(psram, 2 * Ed052tc4::FB_BYTES)?;
    let (frame, previous) = bytes.split_at_mut(Ed052tc4::FB_BYTES);
    let mut fb = EpdFrameBuffer::<Ed052tc4>::new(frame).ok()?;
    image.draw(&mut fb);
    println!("{} drawn into EPDPi Gray4 framebuffer; PSRAM capacity={capacity} bytes.", image.name());
    Some((fb, previous))
}

pub(super) fn update_panel<P: EpdPanel, B: EpdParallelBus>(
    bus: B,
    frame: Option<&EpdFrameBuffer<'_, P>>,
    previous: &mut [u8],
) -> Option<(B, bool)>
where
    B::Error: Debug,
{
    let mut scanline = [0; Ed052tc4::SCANLINE_BYTES];
    let mut display = match EpdDisplayBuilder::<P>::new().build(bus, previous, &mut scanline) {
        Ok(display) => display,
        Err(error) => {
            println!("EpdDisplay setup failed: {error:?}");
            return None;
        }
    };

    let start = Instant::now();
    let (operation, result) = match frame {
        Some(frame) => ("refresh", display.refresh(frame, RefreshMode::Quality16)),
        None => ("clear", display.clear()),
    };
    let passed = match result {
        Ok(()) => {
            println!("EpdDisplay::{operation} completed in {} us.", start.elapsed().as_micros());
            true
        }
        Err(error) => {
            println!("EpdDisplay::{operation} failed: {error:?}");
            false
        }
    };
    Some((display.release(), passed))
}
