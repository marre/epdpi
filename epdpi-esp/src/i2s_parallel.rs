//! Classic ESP32 8-bit parallel data transmitter using I2S1 DMA.
//!
//! The ESP32-S3 uses LCD_CAM, but the original ESP32 has an I2S1 parallel
//! transmitter. With `esp-hal` 1.1 its `I2sParallel` driver can send 8-bit
//! parallel bytes and a clock using DMA.
//!
//! The hardware moves four consecutive DMA bytes in the order [2, 3, 0, 1].
//! [`pack_i2s1_scanline`] compensates for this before DMA so the panel sees
//! bytes in their original order. The packing helper has no chip dependency
//! and is tested on the host with and without the blocking feature.
//!
//! On a classic ESP32 `I2sParallel::new` must be configured with I2S1,
//! `DMA_I2S1`, `TxEightBits`, the desired clock frequency, and a clock pin.
//! This crate does not own those pins; the caller creates the HAL peripheral.
//! For example, the Soldered Inkplate 5V2 board wiring is:
//!
//! | Signal | GPIO |
//! |---|---:|
//! | CL (I2S clock) | 0 |
//! | D0..D7 | 4, 5, 18, 19, 23, 25, 26, 27 |
//!
//! The board's SPH, CKV, LE, SPV, OE, PMIC, expander and power-good checks
//! are **not** handled here. These must be added in a board-specific
//! `EpdParallelBus` implementation, with the manufacturer's power sequence
//! and timing. Do not attach the panel or power up its voltage rails until
//! that support has been verified.
//!
//! ESP HAL documentation:
//! <https://docs.espressif.com/projects/rust/esp-hal/1.1.0/esp32/esp_hal/i2s/parallel/index.html>

/// Invalid scanline for the classic ESP32 I2S1 DMA packing format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PackError {
    /// DMA must not be started on a zero-length transfer.
    Empty,
    /// A scanline must be padded to whole four-byte DMA words.
    NotWordAligned,
    /// The supplied DMA buffer cannot fit the line.
    TooLong,
    /// This board requires exactly 320 pixel bytes and 16 trailing clocks.
    WrongInkplateScanlineLength,
}

/// Convert logical on-wire scanline bytes into classic ESP32 I2S1 DMA order.
///
/// The peripheral emits every 4-byte DMA word in the order [2, 3, 0, 1].
/// Swapping the two 16-bit halves here compensates for that behavior.
/// The returned byte count must be used to set the DMA transfer length.
/// Bytes after the returned length in `output` are left unchanged.
pub fn pack_i2s1_scanline(input: &[u8], output: &mut [u8]) -> Result<usize, PackError> {
    if input.is_empty() {
        return Err(PackError::Empty);
    }
    if !input.len().is_multiple_of(4) {
        return Err(PackError::NotWordAligned);
    }
    if input.len() > output.len() {
        return Err(PackError::TooLong);
    }
    let (src_words, _) = input.as_chunks::<4>();
    let (dst_words, _) = output[..input.len()].as_chunks_mut::<4>();
    for (src, dst) in src_words.iter().zip(dst_words) {
        dst.copy_from_slice(&[src[2], src[3], src[0], src[1]]);
    }
    Ok(input.len())
}


/// Pixels encoded in one byte of the ED052TC4 scanline use four 2-bit codes.
/// The Soldered driver reads its framebuffer from right to left, including
/// within each pixel pair. This flips their order without changing the code.
const fn reverse_drive_codes(value: u8) -> u8 {
    ((value & 0x03) << 6)
        | ((value & 0x0c) << 2)
        | ((value & 0x30) >> 2)
        | ((value & 0xc0) >> 6)
}

/// Convert an ED052TC4 *logical* left-to-right scanline to Soldered's
/// Inkplate 5 Gen 2 I2S1 DMA byte layout.
///
/// Exactly 320 drive-code bytes encode 1280 pixels; 16 trailing bytes clock
/// through the row without representing pixels. Soldered's `display3b()`
/// reads pixel data backwards, swaps the pixels within each pair through
/// `GLUT`, and stores each four-byte DMA group at offsets 2,3,0,1.
/// This helper reproduces that layout from the core crate's forward scanline.
/// It does **not** change the reusable `pack_i2s1_scanline` format.
///
/// The resulting DMA layout is covered by an independently transcribed
/// Soldered reference algorithm in host tests. Physical I2S FIFO/clock
/// behavior (including `tx_right_first`) still requires a logic analyzer.
pub fn pack_inkplate5v2_scanline(
    logical: &[u8],
    dma: &mut [u8],
) -> Result<usize, PackError> {
    const PIXEL_BYTES: usize = 320;
    const ROW_BYTES: usize = 336;
    if logical.len() != ROW_BYTES {
        return Err(PackError::WrongInkplateScanlineLength);
    }
    if dma.len() < ROW_BYTES {
        return Err(PackError::TooLong);
    }

    for i in 0..(PIXEL_BYTES / 4) {
        let base = i * 4;
        let src = PIXEL_BYTES - 1 - base;
        // Peripheral emits each four-byte DMA group in [2,3,0,1] order
        // under esp-hal 1.1. Match Soldered's source's [2,3,0,1] layout.
        dma[base] = reverse_drive_codes(logical[src - 2]);
        dma[base + 1] = reverse_drive_codes(logical[src - 3]);
        dma[base + 2] = reverse_drive_codes(logical[src]);
        dma[base + 3] = reverse_drive_codes(logical[src - 1]);
    }
    // Use deterministic zero padding in normal rows; the vendor also
    // works with zero padding. The HAL still swaps the trailing words. Keep the helper correct for
    // nonzero test patterns as well as production zero padding.
    pack_i2s1_scanline(
        &logical[PIXEL_BYTES..ROW_BYTES],
        &mut dma[PIXEL_BYTES..ROW_BYTES],
    )?;
    Ok(ROW_BYTES)
}

// Generate the table from the existing scalar definition, rather than
// maintaining a second literal mapping.
const fn drive_reverse_table() -> [u8; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < table.len() {
        table[i] = reverse_drive_codes(i as u8);
        i += 1;
    }
    table
}

static DRIVE_REVERSE: [u8; 256] = drive_reverse_table();

/// Experimental standalone Inkplate packer using a reversal lookup table.
/// Same input, output, validation and padding contract as the normal packer.
/// No dependency on framebuffer or waveform encoding.
#[doc(hidden)]
pub fn pack_inkplate5v2_lookup(logical: &[u8], dma: &mut [u8]) -> Result<usize, PackError> {
    pack_inkplate5v2_words(logical, dma, |src| {
        [
            DRIVE_REVERSE[usize::from(src[1])],
            DRIVE_REVERSE[usize::from(src[0])],
            DRIVE_REVERSE[usize::from(src[3])],
            DRIVE_REVERSE[usize::from(src[2])],
        ]
    })
}

/// Experimental standalone Inkplate packer using four-byte bit operations.
/// Explicit byte conversion is portable and makes no alignment assumption.
#[doc(hidden)]
pub fn pack_inkplate5v2_bitwise(logical: &[u8], dma: &mut [u8]) -> Result<usize, PackError> {
    pack_inkplate5v2_words(logical, dma, |src| {
        let word = u32::from_le_bytes(*src);
        // Reverse four 2-bit drive codes in each byte, then swap adjacent
        // bytes to obtain the I2S word's [1, 0, 3, 2] source ordering.
        let word = ((word & 0x3333_3333) << 2) | ((word & 0xcccc_cccc) >> 2);
        let word = ((word & 0x0f0f_0f0f) << 4) | ((word & 0xf0f0_f0f0) >> 4);
        let word = ((word & 0x00ff_00ff) << 8) | ((word & 0xff00_ff00) >> 8);
        word.to_le_bytes()
    })
}

fn pack_inkplate5v2_words(
    logical: &[u8],
    dma: &mut [u8],
    transform: impl Fn(&[u8; 4]) -> [u8; 4],
) -> Result<usize, PackError> {
    const PIXEL_BYTES: usize = 320;
    const ROW_BYTES: usize = 336;
    if logical.len() != ROW_BYTES {
        return Err(PackError::WrongInkplateScanlineLength);
    }
    if dma.len() < ROW_BYTES {
        return Err(PackError::TooLong);
    }
    let (src, _) = logical[..PIXEL_BYTES].as_chunks::<4>();
    let (dst, _) = dma[..PIXEL_BYTES].as_chunks_mut::<4>();
    for (src, dst) in src.iter().rev().zip(dst) {
        *dst = transform(src);
    }
    pack_i2s1_scanline(
        &logical[PIXEL_BYTES..ROW_BYTES],
        &mut dma[PIXEL_BYTES..ROW_BYTES],
    )?;
    Ok(ROW_BYTES)
}

/// Precomputed ED052TC4 grayscale encoder for the Inkplate I2S1 DMA layout.
///
/// Combines the logical Gray4 waveform conversion and board-specific packing.
/// Builds reversed two-pixel codes once per phase, then visits groups of
/// eight framebuffer bytes from right to left. The output is already in
/// DMA memory order, not logical scanline order. Does not touch hardware.
#[doc(hidden)]
pub struct InkplateGrayDmaPass {
    high: [u8; 256],
    low: [u8; 256],
}

impl InkplateGrayDmaPass {
    /// Prepare one phase from the ED052TC4 waveform table.
    pub fn new(pass: usize) -> Self {
        use epdpi::{Ed052tc4 as P, EpdPanel};
        let mut codes = [0; 16];
        for (shade, code) in codes.iter_mut().enumerate() {
            *code = P::WAVEFORM_LUT.get(shade * P::PASSES + pass).copied().unwrap_or(0);
        }
        let mut high = [0; 256];
        let mut low = [0; 256];
        for (byte, (hi, lo)) in high.iter_mut().zip(low.iter_mut()).enumerate() {
            // Reverse the two pixel codes within each source byte.
            let pair = (codes[byte & 15] << 2) | codes[byte >> 4];
            *hi = pair << 4;
            *lo = pair;
        }
        Self { high, low }
    }

    /// Encode one native Gray4 framebuffer row directly into packed DMA bytes.
    ///
    /// The fixed input and output lengths describe the ED052TC4 only.
    /// The final 16 clock bytes are zero, as for the normal grayscale path.
    /// This does not start DMA, size descriptors or implement panel timing.
    pub fn encode_row(&self, row: &[u8; 640], dma: &mut [u8; 336]) {
        let (src, _) = row.as_chunks::<8>();
        let (dst, _) = dma[..320].as_chunks_mut::<4>();
        for (src, dst) in src.iter().rev().zip(dst) {
            // Reverse logical pixel order and exchange I2S word halves in
            // the same operation. Pair order is 1, 0, 3, 2 in each source group.
            dst[0] = self.high[usize::from(src[3])] | self.low[usize::from(src[2])];
            dst[1] = self.high[usize::from(src[1])] | self.low[usize::from(src[0])];
            dst[2] = self.high[usize::from(src[7])] | self.low[usize::from(src[6])];
            dst[3] = self.high[usize::from(src[5])] | self.low[usize::from(src[4])];
        }
        dma[320..].fill(0);
    }
}

#[cfg(feature = "esp32")]
mod hardware;
#[cfg(feature = "esp32")]
pub use hardware::{Esp32I2sTx, I2sTxError};

#[cfg(all(feature = "esp32", feature = "inkplate-scan"))]
pub(crate) mod reference_row;

// Bias-only and scanning diagnostics are separate modes. Full refresh
// deliberately includes the shared bias preparation and shutdown code.
#[cfg(all(feature = "inkplate-scan", feature = "inkplate-bias-diagnostic", not(feature = "inkplate-full-refresh")))]
compile_error!("Select the logic-only scan or bias diagnostic, or inkplate-full-refresh.");
