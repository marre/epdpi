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

// Only the one-row diagnostic has exclusive ownership of the PCNT units.
// Read the counters without printing, pausing, or clearing them mid-row.
#[cfg(all(feature = "inkplate-direct-i2s", not(feature = "inkplate-direct-i2s-fast")))]
use core::sync::atomic::AtomicU32;
#[cfg(all(feature = "inkplate-direct-i2s", not(feature = "inkplate-direct-i2s-fast")))]
static PROBE_COUNTS: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];

#[cfg(all(feature = "inkplate-direct-i2s", not(feature = "inkplate-direct-i2s-fast")))]
#[inline(always)]
fn probe_counts() -> u32 {
    let regs = esp_hal::peripherals::PCNT::regs();
    let cl = regs.u_cnt(0).read().bits() & 0xffff;
    let sph_low = regs.u_cnt(1).read().bits() & 0xffff;
    cl | (sph_low << 16)
}

#[cfg(all(feature = "inkplate-direct-i2s", not(feature = "inkplate-direct-i2s-fast")))]
pub(super) fn read_probe_counts() -> [(u16, u16); 5] {
    PROBE_COUNTS.each_ref().map(|sample| {
        let value = sample.load(Ordering::Relaxed);
        (value as u16, (value >> 16) as u16)
    })
}

use super::I2sTxError;
use crate::inkplate5v2_bus::BoardRowStartError;

#[cfg(not(feature = "inkplate-direct-i2s"))]
pub(crate) fn configure() {
    let regs = I2S1::regs();
    regs.conf().modify(|_, w| {
        w.tx_mono().clear_bit();
        w.tx_right_first().clear_bit()
    });
    regs.fifo_conf().modify(|_, w| unsafe { w.tx_data_num().bits(1) });
    regs.conf1().modify(|_, w| w.tx_stop_en().clear_bit());
}

// Soldered InkplateLibrary 11.2.2 UtilI2S::I2SInit (LGPL-3.0).
// The HAL still owns/enables I2S1 and its DMA channel. Override its parallel
// data-path configuration with the vendor profile while the pads are detached.
// Preserve the HAL clock-enable bit and FIFO power domain.
#[cfg(feature = "inkplate-direct-i2s")]
pub(crate) fn configure() {
    stop();
    let regs = I2S1::regs();
    regs.conf().modify(|_, w| {
        w.rx_fifo_reset().set_bit();
        w.tx_fifo_reset().set_bit()
    });
    regs.conf().modify(|_, w| {
        w.rx_fifo_reset().clear_bit();
        w.tx_fifo_reset().clear_bit()
    });
    regs.lc_conf().modify(|_, w| {
        w.in_rst().set_bit();
        w.out_rst().set_bit()
    });
    regs.lc_conf().modify(|_, w| {
        w.in_rst().clear_bit();
        w.out_rst().clear_bit()
    });
    regs.conf().modify(|_, w| {
        w.rx_reset().set_bit();
        w.tx_reset().set_bit()
    });
    regs.conf().write(|w| unsafe { w.bits(0) });
    regs.conf2().write(|w| {
        w.lcd_en().set_bit();
        w.lcd_tx_wrx2_en().set_bit();
        w.lcd_tx_sdx2_en().clear_bit()
    });
    regs.sample_rate_conf().write(|w| unsafe {
        w.rx_bits_mod().bits(8);
        w.tx_bits_mod().bits(8);
        w.rx_bck_div_num().bits(2);
        w.tx_bck_div_num().bits(2)
    });
    // 160 MHz PLL / 5 / 2 = 16 MHz BCK. The vendor defaults to divider 5.
    regs.clkm_conf().modify(|_, w| unsafe {
        w.clka_ena().clear_bit();
        w.clkm_div_b().bits(0);
        w.clkm_div_a().bits(1);
        w.clkm_div_num().bits(5)
    });
    regs.fifo_conf().write(|w| unsafe {
        w.rx_fifo_mod_force_en().set_bit();
        w.tx_fifo_mod_force_en().set_bit();
        w.rx_fifo_mod().bits(0);
        w.tx_fifo_mod().bits(1);
        w.rx_data_num().bits(1);
        w.tx_data_num().bits(1);
        w.dscr_en().set_bit()
    });
    // PAC write() starts from the register reset value (0x89), not zero.
    // The vendor starts from zero and sets only TX PCM bypass (0x08).
    regs.conf1().write(|w| unsafe {
        w.bits(0);
        w.tx_pcm_bypass().set_bit();
        // Unlike the vendor profile, request automatic TX stop in this
        // separate logic-only experiment. All other settings stay fixed.
        w.tx_stop_en().bit(cfg!(feature = "inkplate-direct-i2s-stop"))
    });
    regs.conf_chan().write(|w| unsafe {
        w.tx_chan_mod().bits(1);
        w.rx_chan_mod().bits(1)
    });
    regs.timing().write(|w| unsafe { w.bits(0) });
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

// Match the vendor's instruction-RAM hot path without changing the
// register profile or GPIO latch delays. The fast probe omits the
// counter reads and stores from the measured build.
#[cfg_attr(feature = "inkplate-direct-i2s-fast", esp_hal::ram)]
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
    #[cfg(not(feature = "inkplate-direct-i2s"))]
    regs.lc_conf().write(|w| {
        w.out_data_burst_en().set_bit();
        w.outdscr_burst_en().set_bit()
    });
    // The vendor assigns LC_CONF, not a read/modify/write, and leaves
    // OUT_EOF_MODE (bit 8) clear. PAC write() otherwise retains its
    // reset default of 1, giving 0xB00 rather than the vendor's 0xA00.
    #[cfg(feature = "inkplate-direct-i2s")]
    regs.lc_conf().write(|w| unsafe {
        w.bits(0);
        w.out_data_burst_en().set_bit();
        w.outdscr_burst_en().set_bit()
    });
    regs.out_link().modify(|_, w| unsafe { w.outlink_addr().bits(descriptor & 0x000f_ffff) });
    let started = Instant::now();
    fence(Ordering::SeqCst);
    #[cfg(all(feature = "inkplate-direct-i2s", not(feature = "inkplate-direct-i2s-fast")))]
    let before_dma = probe_counts();
    regs.out_link().modify(|_, w| w.outlink_start().set_bit());
    if let Err(error) = before_start() {
        stop();
        return Err(BoardRowStartError::Control(error));
    }
    #[cfg(all(feature = "inkplate-direct-i2s", not(feature = "inkplate-direct-i2s-fast")))]
    let before_tx = probe_counts();
    regs.conf().modify(|_, w| w.tx_start().set_bit());

    // Read the hardware status in short bursts to keep the timer read
    // off most polls. A failed transfer always stops TX and resets DMA.
    // The timer read is deliberately outside the inner loop. In the
    // fast logic-only build, check less often to avoid a timer call in
    // the typical short transfer, but retain the same 25 ms deadline.
    #[cfg(feature = "inkplate-direct-i2s-fast")]
    const POLLS_PER_CHECK: usize = 256;
    #[cfg(not(feature = "inkplate-direct-i2s-fast"))]
    const POLLS_PER_CHECK: usize = 32;
    loop {
        for _ in 0..POLLS_PER_CHECK {
            let status = regs.int_raw().read();
            if status.out_dscr_err().bit_is_set() {
                stop();
                return Err(BoardRowStartError::Dma(I2sTxError::Dma(DmaError::DescriptorError)));
            }
            if status.out_total_eof().bit_is_set() {
                #[cfg(all(feature = "inkplate-direct-i2s", not(feature = "inkplate-direct-i2s-fast")))]
                let at_eof = probe_counts();
                let result = on_eof();
                #[cfg(all(feature = "inkplate-direct-i2s", not(feature = "inkplate-direct-i2s-fast")))]
                let after_sph = probe_counts();
                let pending = regs.int_raw().read().bits();
                regs.int_clr().write(|w| unsafe { w.bits(pending) });
                regs.out_link().modify(|_, w| w.outlink_stop().set_bit());
                regs.out_link().modify(|_, w| w.outlink_start().clear_bit());
                #[cfg(all(feature = "inkplate-direct-i2s", not(feature = "inkplate-direct-i2s-fast")))]
                {
                    let after_dma = probe_counts();
                    for (slot, sample) in PROBE_COUNTS.iter().zip([
                        before_dma, before_tx, at_eof, after_sph, after_dma,
                    ]) {
                        slot.store(sample, Ordering::Relaxed);
                    }
                }
                // EOF means the DMA has finished reading the row. The
                // I2S shift register can still hold samples for the latch.
                fence(Ordering::SeqCst);
                if result.is_err() {
                    stop();
                    return result.map_err(BoardRowStartError::Control);
                }
                // EOF releases SPH promptly. With automatic stop enabled,
                // wait for the remaining samples to drain before latching
                // or reusing the DMA buffer on the next row.
                #[cfg(feature = "inkplate-direct-i2s-stop")]
                {
                    while regs.state().read().tx_idle().bit_is_clear() {
                        if started.elapsed() >= Duration::from_millis(25) {
                            stop();
                            return Err(BoardRowStartError::Dma(I2sTxError::TimedOut));
                        }
                    }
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


/// The three control edges in Soldered's row sender. The callback owns the
/// actual pins; this module owns only I2S and its DMA buffer.
#[cfg(any(feature = "inkplate-direct-clear-dry", feature = "inkplate-direct-full-refresh"))]
#[derive(Clone, Copy)]
pub(crate) enum VendorEdge {
    Start,
    Eof,
    Latch,
}

/// Prepare the immutable uniform row and DMA descriptor once
/// for all 720 rows of this frame. No automatic stop: match Soldered's
/// EOF, SPH release, link stop, CKV fall, LE pulse ordering. A bounded
/// poll and explicit stop on return remain mandatory. Never read or
/// rewrite the buffer until TX and DMA have been stopped.
#[cfg(any(feature = "inkplate-direct-clear-dry", feature = "inkplate-direct-full-refresh"))]
#[esp_hal::ram]
pub(crate) fn vendor_uniform_frame<E>(
    buffer: &mut DmaTxBuf,
    frame_budget: Duration,
    snapshot: Option<&mut [u32; 24]>,
    mut edge: impl FnMut(VendorEdge) -> Result<(), E>,
) -> Result<(), BoardRowStartError<I2sTxError, E>> {
    stop();
    let regs = I2S1::regs();
    regs.conf1().modify(|_, w| w.tx_stop_en().clear_bit());
    let prepared = buffer.prepare();
    let descriptor = prepared.start as u32 & 0x000f_ffff;
    // Only the explicit trace asks for this snapshot. DMA is stopped,
    // the prepared descriptor is owned by this buffer, and no link has
    // been started. Read the actual classic ESP32 control word.
    if let Some(words) = snapshot {
        let gpio = esp_hal::peripherals::GPIO::regs();
        words[..8].copy_from_slice(&[
            regs.conf().read().bits(), regs.conf2().read().bits(),
            regs.sample_rate_conf().read().bits(), regs.clkm_conf().read().bits(),
            regs.fifo_conf().read().bits(), regs.conf1().read().bits(),
            regs.conf_chan().read().bits(), regs.timing().read().bits(),
        ]);
        for (index, pin) in [0, 4, 5, 18, 19, 23, 25, 26, 27, 2, 32, 33].into_iter().enumerate() {
            words[8 + index] = gpio.func_out_sel_cfg(pin).read().bits();
        }
        // SAFETY: prepare() returned a valid aligned DMA descriptor
        // in this live buffer. DMA was stopped above and is not started
        // until after this snapshot; we read only its first u32.
        words[20] = unsafe { core::ptr::read_volatile(prepared.start.cast::<u32>()) };
        let bytes = buffer.as_mut_slice();
        for (slot, offset) in words[21..].iter_mut().zip([0, 316, 332]) {
            if let Some(chunk) = bytes.get(offset..offset + 4)
                && let Ok(raw) = <[u8; 4]>::try_from(chunk) {
                *slot = u32::from_le_bytes(raw);
            }
        }
    }
    // The descriptor is immutable during the frame; LC_CONF below
    // disables automatic descriptor writeback, as in the vendor driver.
    fence(Ordering::SeqCst);
    let frame_started = Instant::now();
    let result = (|| {
        for _ in 0..crate::inkplate5v2_bus::INKPLATE5V2_ROWS {
            if frame_started.elapsed() >= frame_budget {
                return Err(BoardRowStartError::Dma(I2sTxError::TimedOut));
            }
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
            regs.lc_conf().write(|w| unsafe {
                w.bits(0);
                w.out_data_burst_en().set_bit();
                w.outdscr_burst_en().set_bit()
            });
            regs.out_link().modify(|_, w| unsafe { w.outlink_addr().bits(descriptor) });
            let started = Instant::now();
            regs.out_link().modify(|_, w| w.outlink_start().set_bit());
            edge(VendorEdge::Start).map_err(BoardRowStartError::Control)?;
            regs.conf().modify(|_, w| w.tx_start().set_bit());
            'eof: loop {
                for _ in 0..256 {
                    let status = regs.int_raw().read();
                    if status.out_dscr_err().bit_is_set() {
                        return Err(BoardRowStartError::Dma(I2sTxError::Dma(DmaError::DescriptorError)));
                    }
                    if status.out_total_eof().bit_is_set() {
                        break 'eof;
                    }
                }
                if started.elapsed() >= Duration::from_millis(25)
                    || frame_started.elapsed() >= frame_budget {
                    return Err(BoardRowStartError::Dma(I2sTxError::TimedOut));
                }
            }
            edge(VendorEdge::Eof).map_err(BoardRowStartError::Control)?;
            let pending = regs.int_raw().read().bits();
            regs.int_clr().write(|w| unsafe { w.bits(pending) });
            regs.out_link().modify(|_, w| w.outlink_stop().set_bit());
            regs.out_link().modify(|_, w| w.outlink_start().clear_bit());
            edge(VendorEdge::Latch).map_err(BoardRowStartError::Control)?;
        }
        if frame_started.elapsed() >= frame_budget {
            return Err(BoardRowStartError::Dma(I2sTxError::TimedOut));
        }
        Ok(())
    })();
    // Unlike Soldered, stop at the frame boundary before allowing the
    // caller to change the buffer. This also handles every error path.
    stop();
    regs.conf1().modify(|_, w| w.tx_stop_en().set_bit());
    result
}
