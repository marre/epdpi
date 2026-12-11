#![no_std]
#![no_main]

//! CPU/PSRAM-only encoder benchmark. No panel GPIO, I2C, I2S or DMA setup.
use core::hint::black_box;

use epdpi::{Ed052tc4 as P, EpdPanel, waveform::GrayPass};
use epdpi_esp::i2s_parallel::{PackError, pack_i2s1_scanline, pack_inkplate5v2_scanline};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock, main, psram::Psram,
    time::{Duration, Instant},
    timer::timg::{MwdtStage, TimerGroup},
};
use esp_println::println;

esp_bootloader_esp_idf::esp_app_desc!();

const STRIDE: usize = P::FB_STRIDE_BYTES;
const PIXEL_BYTES: usize = P::SCANLINE_PIXEL_BYTES;
const LINE: usize = P::SCANLINE_BYTES;
const TRIALS: usize = 3;
const NAMES: [&str; 5] = ["legacy", "split", "unrolled", "physical-12bit", "production"];

// Freeze the original implementation to retain a meaningful baseline.
struct LegacyGrayPass {
    pairs: [u8; 256],
}

impl LegacyGrayPass {
    /// Build the same mapping as WaveformEngine::lut_scanline.
    fn new(lut: &[u8], passes: usize, pass: usize) -> Self {
        let mut codes = [0; 16];
        for (level, code) in codes.iter_mut().enumerate() {
            *code = lut.get(level * passes + pass).copied().unwrap_or(0);
        }
        let mut pairs = [0; 256];
        for (byte, pair) in pairs.iter_mut().enumerate() {
            *pair = (codes[byte >> 4] << 2) | codes[byte & 15];
        }
        Self { pairs }
    }

    /// Convert a full Gray4 row, preserving pixel order and zero padding.
    fn scanline<PANEL: EpdPanel>(&self, row: &[u8], out: &mut [u8]) {
        for (dst, src) in out.iter_mut().take(PANEL::SCANLINE_PIXEL_BYTES)
            .zip(row.chunks_exact(2))
        {
            *dst = (self.pairs[usize::from(src[0])] << 4)
                | self.pairs[usize::from(src[1])];
        }
        let end = PANEL::SCANLINE_BYTES.min(out.len());
        let start = PANEL::SCANLINE_PIXEL_BYTES.min(end);
        out[start..end].fill(0);
    }
}



struct Tables {
    high: [u8; 256],
    low: [u8; 256],
    physical: [u8; 4096],
}

impl Tables {
    fn new(pass: usize) -> Self {
        let code = |shade: usize| P::WAVEFORM_LUT[shade * P::PASSES + pass];
        let mut t = Self { high: [0; 256], low: [0; 256], physical: [0; 4096] };
        for b in 0..256 {
            let pair = (code(b >> 4) << 2) | code(b & 15);
            t.high[b] = pair << 4;
            t.low[b] = pair;
        }
        // Physical shades are logical levels 0/1, 2/3, etc.
        for (i, dst) in t.physical.iter_mut().enumerate() {
            *dst = (code(((i >> 9) & 7) * 2) << 6)
                | (code(((i >> 6) & 7) * 2) << 4)
                | (code(((i >> 3) & 7) * 2) << 2)
                | code((i & 7) * 2);
        }
        t
    }

    fn split(&self, row: &[u8], out: &mut [u8; LINE]) {
        for (dst, src) in out[..PIXEL_BYTES].iter_mut().zip(row.chunks_exact(2)) {
            *dst = self.high[usize::from(src[0])] | self.low[usize::from(src[1])];
        }
        out[PIXEL_BYTES..].fill(0);
    }

    fn unrolled(&self, row: &[u8], out: &mut [u8; LINE]) {
        for (dst, src) in out[..PIXEL_BYTES].chunks_exact_mut(4).zip(row.chunks_exact(8)) {
            dst[0] = self.high[usize::from(src[0])] | self.low[usize::from(src[1])];
            dst[1] = self.high[usize::from(src[2])] | self.low[usize::from(src[3])];
            dst[2] = self.high[usize::from(src[4])] | self.low[usize::from(src[5])];
            dst[3] = self.high[usize::from(src[6])] | self.low[usize::from(src[7])];
        }
        out[PIXEL_BYTES..].fill(0);
    }

    fn physical(&self, row: &[u8], out: &mut [u8; LINE]) {
        fn compress(b: u8) -> usize {
            usize::from(((b & 0xe0) >> 2) | ((b & 0x0e) >> 1))
        }
        for (dst, src) in out[..PIXEL_BYTES].iter_mut().zip(row.chunks_exact(2)) {
            *dst = self.physical[(compress(src[0]) << 6) | compress(src[1])];
        }
        out[PIXEL_BYTES..].fill(0);
    }
}

fn time_rows(fb: &[u8], mut encode: impl FnMut(&[u8], &mut [u8; LINE])) -> u64 {
    let mut out = [0; LINE];
    let start = Instant::now();
    for row in fb.chunks_exact(STRIDE) {
        encode(black_box(row), &mut out);
        // Keep every row's stores observable to the optimizer.
        black_box(&out);
    }
    start.elapsed().as_micros()
}

fn two_stage(
    gray: &GrayPass,
    row: &[u8],
    out: &mut [u8; LINE],
    pack: impl FnOnce(&[u8], &mut [u8]) -> Result<usize, PackError>,
) {
    let mut logical = [0; LINE];
    gray.scanline::<P>(row, &mut logical);
    assert_eq!(pack(&logical, out), Ok(LINE));
}

// Frozen scalar packer for comparing the production lookup implementation.
const fn reverse_drive_codes(value: u8) -> u8 {
    ((value & 0x03) << 6)
        | ((value & 0x0c) << 2)
        | ((value & 0x30) >> 2)
        | ((value & 0xc0) >> 6)
}

fn pack_scalar(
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

fn halt() -> ! {
    loop { core::hint::spin_loop(); }
}

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::_240MHz));
    println!("Inkplate 5 Gen 2: CPU/PSRAM ENCODER BENCHMARK");
    println!("No panel GPIO, I2C, I2S or DMA setup. Panel power is not requested.");
    let mut psram = Psram::new(peripherals.PSRAM, Default::default());
    let (ptr, capacity) = psram.raw_parts();
    if ptr.is_null() || capacity < P::FB_BYTES {
        println!("FAIL: insufficient PSRAM: {capacity} bytes");
        halt();
    }
    // SAFETY: this standalone firmware exclusively owns the first framebuffer
    // worth of PSRAM, with no allocator. Initialize before borrowing as a slice.
    let fb = unsafe {
        ptr.write_bytes(0, P::FB_BYTES);
        core::slice::from_raw_parts_mut(ptr, P::FB_BYTES)
    };
    // First 65,536 four-pixel combinations are exhaustive. Remaining
    // pairs are deterministic pseudo-random data.
    let mut seed = 0x1234_5678u32;
    for (i, pair) in fb.chunks_exact_mut(2).enumerate() {
        let value = if i < 65536 { i as u16 } else {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u16
        };
        pair.copy_from_slice(&value.to_le_bytes());
    }
    println!("PSRAM capacity={capacity}; source={} bytes; rows={}; passes={}; trials={TRIALS}",
        P::FB_BYTES, P::HEIGHT, P::PASSES);
    let mut watchdog = TimerGroup::new(peripherals.TIMG0).wdt;
    watchdog.set_timeout(MwdtStage::Stage0, Duration::from_millis(10000));
    watchdog.enable();

    // Validate all pixels and all padding bytes in every phase before timing.
    for pass in 0..P::PASSES {
        watchdog.feed();
        let gray = LegacyGrayPass::new(P::WAVEFORM_LUT, P::PASSES, pass);
        let production = GrayPass::new(P::WAVEFORM_LUT, P::PASSES, pass);
        let tables = Tables::new(pass);
        for (y, row) in fb.chunks_exact(STRIDE).enumerate() {
            let mut reference = [0xa5; LINE];
            let mut candidate = [0x5a; LINE];
            gray.scanline::<P>(row, &mut reference);
            for (name, variant) in NAMES.iter().enumerate().skip(1) {
                candidate.fill(0x5a);
                match name {
                    1 => tables.split(row, &mut candidate),
                    2 => tables.unrolled(row, &mut candidate),
                    3 => tables.physical(row, &mut candidate),
                    _ => production.scanline::<P>(row, &mut candidate),
                }
                if candidate != reference {
                    watchdog.disable();
                    println!("FAIL: {variant}, phase={pass}, row={y}");
                    halt();
                }
            }
        }
    }
    println!("PASS: all candidates match legacy encoder across all phases and rows.");

    for trial in 0..TRIALS {
        let mut totals = [0u64; NAMES.len()];
        let mut setup_us = 0u64;
        for pass in 0..P::PASSES {
            watchdog.feed();
            let start = Instant::now();
            let gray = LegacyGrayPass::new(P::WAVEFORM_LUT, P::PASSES, pass);
            let production = GrayPass::new(P::WAVEFORM_LUT, P::PASSES, pass);
            let tables = Tables::new(pass);
            black_box(&gray);
            black_box(&production);
            black_box(&tables);
            setup_us += start.elapsed().as_micros();
            // Rotate the order to reduce systematic cache/order bias.
            for offset in 0..NAMES.len() {
                let index = (trial + pass + offset) % NAMES.len();
                totals[index] += match index {
                    0 => time_rows(fb, |r, o| gray.scanline::<P>(r, o)),
                    1 => time_rows(fb, |r, o| tables.split(r, o)),
                    2 => time_rows(fb, |r, o| tables.unrolled(r, o)),
                    3 => time_rows(fb, |r, o| tables.physical(r, o)),
                    _ => time_rows(fb, |r, o| production.scanline::<P>(r, o)),
                };
            }
        }
        println!("Trial {}: legacy={} us; split={} us; unrolled={} us; physical-12bit={} us; production={} us; combined table setup={} us.",
            trial + 1, totals[0], totals[1], totals[2], totals[3], totals[4], setup_us);
    }
    // Retain a baseline without exposing experimental packers in the library.
    for pass in 0..P::PASSES {
        watchdog.feed();
        let gray = GrayPass::new(P::WAVEFORM_LUT, P::PASSES, pass);
        for (y, row) in fb.chunks_exact(STRIDE).enumerate() {
            let mut reference = [0xa5; LINE];
            let mut candidate = [0x5a; LINE];
            two_stage(&gray, row, &mut reference, pack_scalar);
            two_stage(&gray, row, &mut candidate, pack_inkplate5v2_scanline);
            if candidate != reference {
                watchdog.disable();
                println!("FAIL: production DMA layout, phase={pass}, row={y}");
                halt();
            }
        }
    }
    println!("PASS: production DMA layout matches legacy scalar packing.");
    for trial in 0..TRIALS {
        let mut totals = [0u64; 2];
        for pass in 0..P::PASSES {
            watchdog.feed();
            let gray = GrayPass::new(P::WAVEFORM_LUT, P::PASSES, pass);
            for offset in 0..2 {
                let index = (trial + pass + offset) % 2;
                totals[index] += match index {
                    0 => time_rows(fb, |r, o| two_stage(&gray, r, o, pack_scalar)),
                    _ => time_rows(fb, |r, o| two_stage(&gray, r, o, pack_inkplate5v2_scanline)),
                };
            }
        }
        println!("DMA layout trial {}: legacy scalar={} us; production lookup={} us.",
            trial + 1, totals[0], totals[1]);
    }
    watchdog.disable();
    println!("PASS: encoder benchmark complete; no panel power requested.");
    halt();
}
