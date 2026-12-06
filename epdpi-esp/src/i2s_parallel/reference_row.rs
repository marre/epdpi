//! Logic-only comparison with the Soldered Inkplate 5 Gen 2 I2S sender.
//!
//! Register sequence from InkplateLibrary 11.2.2, UtilI2S.cpp. The board
//! transport exclusively owns I2S1 and its DMA channel throughout this test.

use core::sync::atomic::{Ordering, fence};

use esp_hal::{
    dma::{DmaError, DmaTxBuf, DmaTxBuffer},
    peripherals::I2S1,
    time::{Duration, Instant},
};

use super::I2sTxError;
use crate::inkplate5v2_bus::BoardRowStartError;

pub(crate) fn configure() {
    let regs = I2S1::regs();
    regs.conf().modify(|_, w| {
        w.tx_mono().clear_bit();
        w.tx_right_first().clear_bit()
    });
    regs.fifo_conf().modify(|_, w| unsafe { w.tx_data_num().bits(1) });
    regs.conf1().modify(|_, w| w.tx_stop_en().clear_bit());
}

pub(crate) fn stop() {
    let regs = I2S1::regs();
    regs.conf().modify(|_, w| w.tx_start().clear_bit());
    regs.out_link().modify(|_, w| {
        w.outlink_stop().set_bit();
        w.outlink_start().clear_bit()
    });
    regs.lc_conf().modify(|_, w| w.out_rst().set_bit());
    regs.lc_conf().modify(|_, w| w.out_rst().clear_bit());
    fence(Ordering::SeqCst);
}

pub(crate) fn send<E>(
    buffer: &mut DmaTxBuf,
    before_start: impl FnOnce() -> Result<(), E>,
    on_eof: impl FnOnce() -> Result<(), E>,
) -> Result<(), BoardRowStartError<I2sTxError, E>> {
    let regs = I2S1::regs();
    let descriptor = buffer.prepare().start as u32;

    // Stop DMA and TX and reset the FIFO, DMA and transmitter for this row.
    regs.out_link().modify(|_, w| w.outlink_stop().set_bit());
    regs.out_link().modify(|_, w| w.outlink_start().clear_bit());
    regs.conf().modify(|_, w| w.tx_start().clear_bit());
    regs.conf().modify(|_, w| w.tx_fifo_reset().set_bit());
    regs.conf().modify(|_, w| w.tx_fifo_reset().clear_bit());
    regs.lc_conf().modify(|_, w| w.out_rst().set_bit());
    regs.lc_conf().modify(|_, w| w.out_rst().clear_bit());
    regs.conf().modify(|_, w| w.tx_reset().set_bit());
    regs.conf().modify(|_, w| w.tx_reset().clear_bit());

    let pending = regs.int_raw().read().bits();
    regs.int_clr().write(|w| unsafe { w.bits(pending) });
    // The aligned Inkplate descriptor is prepared before this point. Use
    // bursts and disable automatic write-back as in Soldered's sender.
    regs.lc_conf().write(|w| {
        w.out_data_burst_en().set_bit();
        w.outdscr_burst_en().set_bit()
    });
    regs.out_link().modify(|_, w| unsafe { w.outlink_addr().bits(descriptor & 0x000f_ffff) });
    let started = Instant::now();
    fence(Ordering::SeqCst);
    regs.out_link().modify(|_, w| w.outlink_start().set_bit());
    if let Err(error) = before_start() {
        stop();
        return Err(BoardRowStartError::Control(error));
    }
    regs.conf().modify(|_, w| w.tx_start().set_bit());

    // Read the hardware status in short bursts to keep the timer read
    // off most polls. A failed transfer always stops TX and resets DMA.
    loop {
        for _ in 0..32 {
            let status = regs.int_raw().read();
            if status.out_dscr_err().bit_is_set() {
                stop();
                return Err(BoardRowStartError::Dma(I2sTxError::Dma(DmaError::DescriptorError)));
            }
            if status.out_total_eof().bit_is_set() {
                let result = on_eof();
                let pending = regs.int_raw().read().bits();
                regs.int_clr().write(|w| unsafe { w.bits(pending) });
                regs.out_link().modify(|_, w| w.outlink_stop().set_bit());
                regs.out_link().modify(|_, w| w.outlink_start().clear_bit());
                // EOF means the DMA has finished reading the row. The
                // I2S shift register can still hold samples for the latch.
                fence(Ordering::SeqCst);
                if result.is_err() {
                    stop();
                }
                return result.map_err(BoardRowStartError::Control);
            }
        }
        if started.elapsed() >= Duration::from_millis(25) {
            stop();
            return Err(BoardRowStartError::Dma(I2sTxError::TimedOut));
        }
    }
}
