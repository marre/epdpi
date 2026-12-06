//! Exercise the public epdpi driver on the Inkplate 5 Gen 2.

use core::fmt::Debug;

use epdpi::{Ed052tc4, EpdDisplayBuilder, EpdFrameBuffer, EpdPanel, EpdParallelBus, RefreshMode};
use epdpi_esp::inkplate5v2_bus::FullRefreshTiming;
#[cfg(feature = "comparison-refresh")]
use epdpi::DriveCode;
use esp_hal::{psram::Psram, time::Instant};
use esp_println::println;

const SOURCE_WIDTH: usize = 640;
const SOURCE_HEIGHT: usize = 360;
const SOURCE_STRIDE: usize = SOURCE_WIDTH / 2;
const CHRISTMAS: &[u8; SOURCE_STRIDE * SOURCE_HEIGHT] =
    include_bytes!("../../../epdpi-esp/assets/inkplate-christmas-gray.bin");
const GRAYSCALE_TEST: &[u8; SOURCE_STRIDE * SOURCE_HEIGHT] =
    include_bytes!("../../../epdpi-esp/assets/inkplate-departures-gray.bin");

pub(super) fn log_scan_timing(timing: FullRefreshTiming) {
    println!(
        "Panel scan: {} frames; min/max={} / {} us; scan={} us (excludes ramp and shutdown).",
        timing.frames, timing.min_frame_us, timing.max_frame_us, timing.scan_us,
    );
}

/// Artwork rendered through the public `EpdDisplay` API in the board example.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ExampleImage {
    Christmas,
    GrayscaleTest,
}

impl ExampleImage {
    const fn name(self) -> &'static str {
        match self {
            Self::Christmas => "Christmas",
            Self::GrayscaleTest => "grayscale test image",
        }
    }

    const fn source(self) -> &'static [u8; SOURCE_STRIDE * SOURCE_HEIGHT] {
        match self {
            Self::Christmas => CHRISTMAS,
            Self::GrayscaleTest => GRAYSCALE_TEST,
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

#[cfg(feature = "comparison-refresh")]
pub(super) fn clear_buffer(psram: &mut Psram) -> Option<&mut [u8]> {
    white_psram(psram, Ed052tc4::FB_BYTES).map(|(bytes, _)| bytes)
}

// Diagnostic-only profile. Run one cycle of Soldered's Inkplate 5V2
// burnInClean(), then the normal discharge pass and verified power-off.
#[cfg(feature = "comparison-refresh")]
pub(super) struct RecoveryClear;

#[cfg(feature = "comparison-refresh")]
impl EpdPanel for RecoveryClear {
    const WIDTH: u32 = Ed052tc4::WIDTH;
    const HEIGHT: u32 = Ed052tc4::HEIGHT;
    const COLOR_MODE: epdpi::ColorMode = Ed052tc4::COLOR_MODE;
    const LINE_PADDING: usize = Ed052tc4::LINE_PADDING;
    const WAVEFORM_LUT: &'static [u8] = Ed052tc4::WAVEFORM_LUT;
    const POST_REFRESH_CODE: DriveCode = Ed052tc4::POST_REFRESH_CODE;
    const CLEAR_SEQUENCE: &'static [(DriveCode, usize)] = &[
        (DriveCode::Darken, 21),
        (DriveCode::Hold, 1),
        (DriveCode::Lighten, 12),
        (DriveCode::Hold, 1),
        (DriveCode::Darken, 21),
        (DriveCode::Hold, 1),
        (DriveCode::Lighten, 12),
        (DriveCode::Hold, 1),
    ];
}

pub(super) fn image_buffers(
    psram: &mut Psram,
    image: ExampleImage,
) -> Option<(EpdFrameBuffer<'_, Ed052tc4>, &mut [u8])> {
    let (bytes, capacity) = white_psram(psram, 2 * Ed052tc4::FB_BYTES)?;
    let (frame, previous) = bytes.split_at_mut(Ed052tc4::FB_BYTES);
    let mut fb = EpdFrameBuffer::<Ed052tc4>::new(frame).ok()?;
    for (y, line) in image.source().chunks_exact(SOURCE_STRIDE).enumerate() {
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
