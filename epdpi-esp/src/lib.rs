//! # `epdpi-esp`: ESP32 buses for `epdpi`
//!
//! Faster [`EpdParallelBus`](epdpi::EpdParallelBus) implementations for the `epdpi` e-paper
//! driver, kept out of the core crate so that crate never depends on a vendor HAL.
//!
//! The 16-gray waveforms are built for M5GFX's row data phase of 15.5 us (computed: 248 bytes
//! at 16 MHz). Bit-banging through `epdpi::GenericGpioBus` takes about 250 us, and even register
//! writes take about 62 us on an ESP32-S3, which squashes the gray ramp. These buses get closer:
//!
//! | Bus | Row data phase (248 bytes) | Needs |
//! | :--- | :--- | :--- |
//! | [`fast_bus::Esp32s3Bus`] | about 62 us | any ESP32-S3 HAL, no feature |
//! | `lcd_bus::LcdBus` | about 22 us measured | `esp32s3` feature, `esp-hal`. Blocking and async |
//! | `shift_reg_bus::ShiftRegBus` | set by the row time, 22 us by default | `esp32s3` feature, `esp-hal`. Blocking and async |
//! | `i2s_parallel::Esp32I2sTx` | depends on requested clock, not measured | `esp32` feature, `esp-hal`. Blocking and async |
//!
//! The 6.5 us that `LcdBus` takes over the computed 15.5 us is the `send()` setup, which was
//! not isolated. A whole `LcdBus` row, data phase and edges, takes about 117 us (computed,
//! not measured here), against about 91 us for M5GFX.
//!
//! # Wiring
//!
//! | Wiring of the control lines | Bus |
//! | :--- | :--- |
//! | CKV, LE, SPV, OE and PWR on plain GPIO (M5Stack PaperDIY) | `lcd_bus::LcdBus` |
//! | STV, latch, OE, mode and the panel rails behind a 74HC595 style shift register (LilyGo T5 4.7 S3 V2.4) | `shift_reg_bus::ShiftRegBus` |
//! | Anything else | your own [`EpdParallelBus`](epdpi::EpdParallelBus) |
//!
//! A bus fits one wiring: the edge sequence, the order of the panel rails and the row timing
//! differ between boards. `ShiftRegBus` uses [`shift_reg::ShiftReg`], which also runs on the
//! host.
//!
//! # Chips
//!
//! The `esp32s3` feature enables the hardware-tested LCD_CAM buses for the ESP32-S3.
//! The `esp32` feature enables classic ESP32 I2S1 parallel DMA via [`i2s_parallel`].
//! The board-specific [`inkplate5v2_bus`] module has hardware-tested blocking
//! full refreshes on Inkplate 5 Gen 2. Use `esp32,inkplate-direct-full-refresh`
//! with explicit `with_full_refresh()` authorization and a caller watchdog.
//! The generic I2S transmitter alone does not control panel power or gate timing.
//! See the board example for the complete, stock-HAL setup.
//!
//! # `esp-hal` version
//!
//! `esp-hal` types appear in the public API (`Output`, `I8080`, the DMA types), so this crate
//! follows `esp-hal` closely. Applications must use the same Git revision of `esp-hal`
//! as this crate because its public API uses HAL types.
//!
//! # Cargo features
//!
//! - `blocking` (default): blocking API, forwarded to `epdpi`.
//! - `esp32s3`: enables `esp-hal`, `lcd_bus` and `shift_reg_bus`.
//! - `esp32`: enables `esp-hal` and the classic ESP32 I2S1 transmitter.
//! - `inkplate-direct-full-refresh`: opt-in blocking Inkplate full-refresh path (with `esp32` on hardware).
//!
//! ```toml
//! epdpi = "0.3"
//! epdpi-esp = { version = "0.3", features = ["esp32s3"] }
//! ```
#![no_std]
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod fast_bus;
pub mod i2s_parallel;
pub mod inkplate5v2_power;
pub mod inkplate5v2_timing;
pub mod inkplate5v2_bus;
pub mod shift_reg;

#[cfg(feature = "esp32s3")]
#[cfg_attr(docsrs, doc(cfg(feature = "esp32s3")))]
pub mod lcd_bus;

#[cfg(feature = "esp32s3")]
#[cfg_attr(docsrs, doc(cfg(feature = "esp32s3")))]
pub mod shift_reg_bus;

/// Prose-only stand-in for docs.rs, which cannot build the `esp32s3` feature. The real module
/// is above, with the same text.
#[cfg(all(docsrs, not(feature = "esp32s3")))]
#[doc = include_str!("../docs/lcd_bus.md")]
pub mod lcd_bus {}

/// Prose-only stand-in for docs.rs, as for `lcd_bus`.
#[cfg(all(docsrs, not(feature = "esp32s3")))]
#[doc = include_str!("../docs/shift_reg_bus.md")]
pub mod shift_reg_bus {}
