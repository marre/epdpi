//! Render the existing Christmas image through the public epdpi driver.

use core::fmt::Debug;

use epdpi::{Ed052tc4, EpdDisplayBuilder, EpdFrameBuffer, EpdPanel, EpdParallelBus, RefreshMode};
use esp_hal::{psram::Psram, time::Instant};
use esp_println::println;

const SOURCE_WIDTH: usize = 640;
const SOURCE_HEIGHT: usize = 360;
const SOURCE_STRIDE: usize = SOURCE_WIDTH / 2;
const CHRISTMAS: &[u8; SOURCE_STRIDE * SOURCE_HEIGHT] =
    include_bytes!("../../../epdpi-esp/assets/inkplate-christmas-gray.bin");
const GRAYSCALE_TEST: &[u8; SOURCE_STRIDE * SOURCE_HEIGHT] =
    include_bytes!("../../../epdpi-esp/assets/inkplate-departures-gray.bin");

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

pub(super) fn image_buffers(
    psram: &mut Psram,
    image: ExampleImage,
) -> Option<(EpdFrameBuffer<'_, Ed052tc4>, &mut [u8])> {
    let (ptr, capacity) = psram.raw_parts();
    let required = 2 * Ed052tc4::FB_BYTES;
    if ptr.is_null() || capacity < required {
        return None;
    }
    // SAFETY: this firmware assigns the PSRAM mapping exclusively to these
    // two buffers. The capacity was checked and no allocator uses this range.
    // Initialize every byte before creating references, which borrow Psram.
    let bytes = unsafe {
        ptr.write_bytes(0xff, required);
        core::slice::from_raw_parts_mut(ptr, required)
    };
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

pub(super) fn refresh_image<B: EpdParallelBus>(
    bus: B,
    frame: EpdFrameBuffer<'_, Ed052tc4>,
    previous: &mut [u8],
    image: ExampleImage,
) -> Option<(B, bool)>
where
    B::Error: Debug,
{
    let mut scanline = [0; Ed052tc4::SCANLINE_BYTES];
    let mut display = match EpdDisplayBuilder::<Ed052tc4>::new().build(bus, previous, &mut scanline) {
        Ok(display) => display,
        Err(error) => {
            println!("EpdDisplay setup failed: {error:?}");
            return None;
        }
    };

    let start = Instant::now();
    // Quality16 performs the complete panel-specific conditioning and draws
    // all eight physical shades. Its driver updates the previous buffer.
    let passed = match display.refresh(&frame, RefreshMode::Quality16) {
        Ok(()) => {
            println!("EpdDisplay {} refresh completed in {} us.", image.name(), start.elapsed().as_micros());
            true
        }
        Err(error) => {
            println!("EpdDisplay::refresh failed: {error:?}");
            false
        }
    };
    Some((display.release(), passed))
}
