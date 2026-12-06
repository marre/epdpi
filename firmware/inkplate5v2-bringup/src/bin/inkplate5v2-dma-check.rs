#![no_std]
#![no_main]

use epdpi_esp::i2s_parallel::Esp32I2sTx;
use esp_backtrace as _;
use esp_hal::{
    dma_tx_buffer,
    gpio::NoPin,
    i2s::parallel::{I2sParallel, TxEightBits},
    main,
    rtc_cntl::SocResetReason,
    system::reset_reason,
    time::{Duration, Instant, Rate},
    timer::timg::{MwdtStage, TimerGroup},
};
use esp_println::println;

esp_bootloader_esp_idf::esp_app_desc!();

const ROW_BYTES: usize = 336;
const ROW_COUNT: usize = 100;

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    println!("Inkplate 5 Gen 2 / epdpi: ISOLATED I2S1 DMA CHECK");
    println!("I2S clock/data unrouted; no panel GPIO or power control writes.");

    let reason = reset_reason();
    if reason != Some(SocResetReason::ChipPowerOn) {
        println!("DMA test halted after reset: {reason:?}. No automatic retry.");
        halt();
    }

    let buffer = match dma_tx_buffer!(ROW_BYTES) {
        Ok(buffer) => buffer,
        Err(error) => {
            println!("FAIL: DMA buffer allocation: {error:?}");
            halt();
        }
    };
    let mut watchdog = TimerGroup::new(peripherals.TIMG0).wdt;
    watchdog.set_timeout(MwdtStage::Stage0, Duration::from_millis(1000));
    println!("Starting I2S1 setup and {ROW_COUNT} rows of {ROW_BYTES} bytes.");
    watchdog.enable();
    watchdog.feed();

    let parallel = I2sParallel::new(
        peripherals.I2S1,
        peripherals.DMA_I2S1,
        Rate::from_mhz(16),
        TxEightBits::new(NoPin, NoPin, NoPin, NoPin, NoPin, NoPin, NoPin, NoPin),
        NoPin,
    );
    let mut tx = Esp32I2sTx::new(parallel, buffer);
    let mut row = [0; ROW_BYTES];
    row[..320].fill(0x5a);
    let mut longest_us = 0;
    for index in 1..=ROW_COUNT {
        println!("DMA row {index}/{ROW_COUNT}");
        watchdog.feed();
        let start = Instant::now();
        if let Err(error) = tx.send_inkplate5v2_scanline(&row) {
            watchdog.disable();
            println!("FAIL: DMA row {index}/{ROW_COUNT}: {error:?}");
            halt();
        }
        longest_us = longest_us.max(start.elapsed().as_micros());
    }
    drop(tx);
    watchdog.disable();
    println!("PASS: {ROW_COUNT}/{ROW_COUNT} isolated I2S1 DMA rows; max={longest_us} us.");
    halt();
}

fn halt() -> ! {
    loop {
        core::hint::spin_loop();
    }
}
