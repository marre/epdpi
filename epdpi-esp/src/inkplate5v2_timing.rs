//! Host-testable control signal timing for Soldered Inkplate 5 Gen 2.
//!
//! Reference: Inkplate5V2Driver.cpp::vscan_start, vscan_end and
//! UtilI2S.cpp::sendDataI2S. The intended caller must keep OE inactive
//! until TPS65186 PGOOD is verified, and deassert OE when any operation
//! fails. This is a **signal sequencing primitive**, not a board driver.
//!
//! Nominal microsecond delays in this module do not include PCAL6416A
//! I2C transaction time, HAL overhead, or the DMA transfer. Only a logic
//! analyzer can establish whether the physical edges match the reference.
//!
//! Every `busy_wait_us` call is **synchronous busy waiting**. Even the async
//! signal variant never awaits a timer. Only SPV I2C transactions and DMA
//! may yield; real pin-to-pin timing still needs physical verification.

/// The four panel controls involved in frame and row scan sequencing.
/// CKV, SPH and LE are ESP32 direct GPIO; SPV is on PCAL6416A Port 0.
#[allow(async_fn_in_trait)]
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
pub trait Inkplate5v2Signals {
    /// GPIO or I2C failure.
    type Error;
    /// Source latch signal, directly connected to ESP32 GPIO2.
    async fn set_le(&mut self, high: bool) -> Result<(), Self::Error>;
    /// Gate clock signal, directly connected to ESP32 GPIO32.
    async fn set_ckv(&mut self, high: bool) -> Result<(), Self::Error>;
    /// Source start signal, directly connected to ESP32 GPIO33.
    async fn set_sph(&mut self, high: bool) -> Result<(), Self::Error>;
    /// Gate start signal, expander Port 0 bit 2.
    async fn set_spv(&mut self, high: bool) -> Result<(), Self::Error>;
    /// **Synchronous busy wait**, even when the surrounding signal API is
    /// async. This must not yield to an executor or schedule a timer.
    /// Busy waits are best effort: interrupts and I2C calls still add time.
    fn busy_wait_us(&mut self, us: u32);
}

/// Drive the direct pins to the idle levels used in Soldered's `einkOn()`.
/// This does not energize rails or configure the I2S clock/data pins.
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
pub async fn idle_before_power<S: Inkplate5v2Signals>(
    pins: &mut S,
) -> Result<(), S::Error> {
    pins.set_le(false).await?;
    // All direct inputs low until the logic supply is enabled.
    pins.set_sph(false).await?;
    pins.set_ckv(false).await?;
    Ok(())
}

/// Vertical scan start. Call once per pass, only after the board
/// driver has independently verified panel power.
///
/// ED052TC4 v2.0 section 6-5 specifies CKV low and high pulse widths
/// of at least 0.5 us. The vendor inserts delayMicroseconds(0) before
/// the four rising edges, which still incurs timer-read overhead.
/// Never depend on incidental GPIO, compiler or timer overhead:
/// explicitly request 1 us for each of the four low pulses. This
/// fixed an optical clear failure on the Inkplate 5 Gen 2 (16b0d20).
/// Actual panel-side pulse widths have not been measured.
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
pub async fn frame_start<S: Inkplate5v2Signals>(
    pins: &mut S,
) -> Result<(), S::Error> {
    pins.set_ckv(true).await?;
    pins.busy_wait_us(7);
    pins.set_spv(false).await?;
    pins.busy_wait_us(10);
    pins.set_ckv(false).await?;
    pins.busy_wait_us(1);
    pins.set_ckv(true).await?;
    pins.busy_wait_us(8);
    pins.set_spv(true).await?;
    pins.busy_wait_us(10);
    pins.set_ckv(false).await?;
    pins.busy_wait_us(1);
    pins.set_ckv(true).await?;
    pins.busy_wait_us(18);
    pins.set_ckv(false).await?;
    pins.busy_wait_us(1);
    pins.set_ckv(true).await?;
    pins.busy_wait_us(18);
    pins.set_ckv(false).await?;
    pins.busy_wait_us(1);
    pins.set_ckv(true).await
}

/// Direct controls immediately before starting the I2S DMA transfer.
/// The caller must start DMA only **after** SPH low and CKV high.
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
#[cfg_attr(feature = "inkplate-direct-i2s-fast", inline(always))]
pub async fn row_start<S: Inkplate5v2Signals>(
    pins: &mut S,
) -> Result<(), S::Error> {
    pins.set_sph(false).await?;
    pins.set_ckv(true).await
}

/// Direct controls immediately after DMA has finished. Mirrors
/// `sendDataI2S()` SPH high followed by `vscan_end()` CKV low, LE pulse.
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
#[cfg_attr(feature = "inkplate-direct-i2s-fast", inline(always))]
pub async fn row_end<S: Inkplate5v2Signals>(
    pins: &mut S,
) -> Result<(), S::Error> {
    pins.set_sph(true).await?;
    pins.set_ckv(false).await?;
    // ED052TC4 specifies XLE turn-on delay, at least 300 ns XLE high,
    // and an off delay before the next row. GPIO writes alone cannot
    // establish these minima. One microsecond gives a conservative
    // software-side margin without requiring cycle-accurate calibration.
    pins.busy_wait_us(1);
    pins.set_le(true).await?;
    pins.busy_wait_us(1);
    pins.set_le(false).await?;
    pins.busy_wait_us(1);
    Ok(())
}

/// Vendor inter-pass settle delay following the final row latch.
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
pub async fn frame_end<S: Inkplate5v2Signals>(pins: &mut S) {
    pins.busy_wait_us(230);
}

#[cfg(test)]
mod tests;
