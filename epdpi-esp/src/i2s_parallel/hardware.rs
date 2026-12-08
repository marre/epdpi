//! Hardware implementation of the classic ESP32 I2S1 DMA transmitter.

#[cfg(not(feature = "blocking"))]
use esp_hal::Async;
#[cfg(feature = "blocking")]
use esp_hal::Blocking;
use esp_hal::dma::{DmaError, DmaTxBuf};
use esp_hal::i2s::parallel::I2sParallel;
use esp_hal::i2s::parallel::I2sParallelTransfer;
#[cfg(all(feature = "inkplate-prepared-start", not(feature = "inkplate-direct-i2s")))]
use esp_hal::i2s::parallel::I2sParallelStartError;
use esp_hal::time::{Duration, Instant};

use super::{PackError, pack_i2s1_scanline, pack_inkplate5v2_scanline};

#[cfg(feature = "blocking")]
type Mode = Blocking;
#[cfg(not(feature = "blocking"))]
type Mode = Async;

type Parallel = I2sParallel<'static, Mode>;
type RowTransfer = I2sParallelTransfer<'static, DmaTxBuf, Mode>;
type SendResult<E> = Result<RowTransfer, (E, Parallel, DmaTxBuf)>;

/// Errors encountered preparing or transmitting a scanline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum I2sTxError {
    /// Invalid input length or DMA buffer capacity.
    Pack(PackError),
    /// Peripheral or DMA rejected the transfer.
    Dma(DmaError),
    /// Resources were lost during a previous unexpected failure.
    Lost,
    /// A scanline has not been prepared for transmission.
    Unprepared,
    /// DMA transmission did not reach HAL's completed/idle state within
    /// the bounded row budget. The transmitter is no longer reusable.
    TimedOut,
    /// Deadline expired while priming DMA or the TX FIFO.
    #[cfg(feature = "inkplate-prepared-start")]
    StartTimedOut,
}

/// DMA-backed 8-bit parallel data transmitter for the original ESP32.
///
/// This is a transport helper, not a complete e-paper bus. The owner must
/// implement SPH/CKV/LE/SPV timing and safe panel power sequencing. The I2S
/// clock and data pins must be configured to match the board before use.
///
/// The caller builds the I2S peripheral with `I2sParallel::new`, using
/// I2S1 and DMA_I2S1, and supplies a DMA-capable buffer. Its capacity must
/// cover a full scanline plus any trailing padding clocks. Prefer a length
/// that is a multiple of four bytes.
pub struct Esp32I2sTx {
    i2s: Option<I2sParallel<'static, Mode>>,
    buffer: Option<DmaTxBuf>,
    /// True only after the next DMA row was fully packed and sized.
    prepared: bool,
    #[cfg(feature = "inkplate-full-refresh")]
    last_inkplate_row: Option<[u8; crate::inkplate5v2_bus::INKPLATE5V2_ROW_BYTES]>,
}

impl Esp32I2sTx {
    /// Wrap an already configured I2S1 peripheral and DMA transmit buffer.
    pub fn new(i2s: I2sParallel<'static, Mode>, buffer: DmaTxBuf) -> Self {
        Self {
            i2s: Some(i2s),
            buffer: Some(buffer),
            prepared: false,
            #[cfg(feature = "inkplate-full-refresh")]
            last_inkplate_row: None,
        }
    }

    /// Invalidate a prepared row on board shutdown.
    pub(crate) fn discard_prepared(&mut self) {
        self.prepared = false;
    }

    /// Release the underlying peripherals after stopping transmission.
    pub fn release(self) -> (Option<I2sParallel<'static, Mode>>, Option<DmaTxBuf>) {
        (self.i2s, self.buffer)
    }
}

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
impl Esp32I2sTx {
    /// Send one complete scanline, preserving the logical on-wire byte order.
    ///
    /// The caller is responsible for taking SPH low/high and holding CKV at
    /// the appropriate level for the entire transfer. This method returns
    /// after DMA has completed. For accurate pulse timing, account for
    /// startup and await overhead, then validate on a logic analyzer.
    pub async fn send_scanline(&mut self, line: &[u8]) -> Result<(), I2sTxError> {
        self.send_with_packer(line, pack_i2s1_scanline).await
    }

    /// Send a 336-byte ED052TC4 row using the Soldered Inkplate 5V2 DMA
    /// pixel ordering. This is a transmitter only, not a board power driver.
    /// Do not call during physical bring-up before GPIO timing is verified.
    pub async fn send_inkplate5v2_scanline(&mut self, line: &[u8]) -> Result<(), I2sTxError> {
        self.send_with_packer(line, pack_inkplate5v2_scanline).await
    }

    /// Prepare the Inkplate's DMA buffer before changing SPH or CKV.
    /// No DMA transfer starts here; the caller can still fail safely.
    pub(crate) fn prepare_inkplate5v2_scanline(
        &mut self,
        line: &[u8],
    ) -> Result<(), I2sTxError> {
        #[cfg(feature = "inkplate-full-refresh")]
        if self.i2s.is_some() && self.buffer.is_some()
            && self.last_inkplate_row.as_ref().is_some_and(|last| last.as_slice() == line)
        {
            // The returned TX buffer still holds this row. DMA re-prepares
            // its descriptors at the next start, even when the bytes match.
            self.prepared = true;
            return Ok(());
        }
        self.prepare_with_packer(line, pack_inkplate5v2_scanline)?;
        #[cfg(feature = "inkplate-full-refresh")]
        { self.last_inkplate_row = line.try_into().ok(); }
        Ok(())
    }

    /// Start a previously prepared row. DMA setup and start still happen
    /// after SPH/CKV: a HAL-level prepared transfer is not yet available.
    pub(crate) async fn send_prepared_inkplate5v2_scanline(
        &mut self,
    ) -> Result<(), I2sTxError> {
        self.send_prepared().await
    }

    #[cfg(feature = "inkplate-mono-dry")]
    pub(crate) fn stage_packed_inkplate_row(
        &mut self,
        packed: &crate::inkplate5v2_bus::PackedMonoRow,
    ) -> Result<(), I2sTxError> {
        self.prepare_buffer(|buffer| {
            let bytes = packed.as_bytes();
            buffer.get_mut(..bytes.len()).ok_or(PackError::TooLong)?.copy_from_slice(bytes);
            Ok(bytes.len())
        })
    }

    fn prepare_with_packer(
        &mut self,
        line: &[u8],
        packer: fn(&[u8], &mut [u8]) -> Result<usize, PackError>,
    ) -> Result<(), I2sTxError> {
        self.prepare_buffer(|buffer| packer(line, buffer))
    }

    fn prepare_buffer(
        &mut self,
        fill: impl FnOnce(&mut [u8]) -> Result<usize, PackError>,
    ) -> Result<(), I2sTxError> {
        // A failed prepare must never leave the previous row armed.
        self.prepared = false;
        #[cfg(feature = "inkplate-full-refresh")]
        { self.last_inkplate_row = None; }
        if self.i2s.is_none() {
            return Err(I2sTxError::Lost);
        }
        let Some(buffer) = self.buffer.as_mut() else {
            return Err(I2sTxError::Lost);
        };
        let len = fill(buffer.as_mut_slice()).map_err(I2sTxError::Pack)?;
        buffer.set_length(len);
        self.prepared = true;
        Ok(())
    }

    async fn send_with_packer(
        &mut self,
        line: &[u8],
        packer: fn(&[u8], &mut [u8]) -> Result<usize, PackError>,
    ) -> Result<(), I2sTxError> {
        self.prepare_with_packer(line, packer)?;
        self.send_prepared().await
    }

    async fn send_prepared(&mut self) -> Result<(), I2sTxError> {
        self.send_prepared_using(
            Parallel::send, I2sTxError::Dma, core::convert::identity,
            None::<fn() -> Result<(), I2sTxError>>, || {},
        )
    }

    #[cfg(all(feature = "inkplate-prepared-start", not(feature = "inkplate-direct-i2s")))]
    pub(crate) fn send_prepared_with_start<E>(
        &mut self,
        before_start: impl FnOnce() -> Result<(), E>,
        on_dma_eof: Option<impl FnOnce() -> Result<(), E>>,
        on_idle: impl FnOnce(),
    ) -> Result<(), crate::inkplate5v2_bus::BoardRowStartError<I2sTxError, E>> {
        use crate::inkplate5v2_bus::BoardRowStartError;
        self.send_prepared_using(
            |i2s, buffer| i2s.send_with_start(buffer, Duration::from_millis(1), before_start),
            |error| match error {
                I2sParallelStartError::Dma(error) => BoardRowStartError::Dma(I2sTxError::Dma(error)),
                I2sParallelStartError::Timeout => BoardRowStartError::Dma(I2sTxError::StartTimedOut),
                I2sParallelStartError::BeforeStart(error) => BoardRowStartError::Control(error),
            },
            BoardRowStartError::Dma,
            on_dma_eof.map(|f| move || f().map_err(BoardRowStartError::Control)),
            on_idle,
        )
    }

    #[cfg(feature = "inkplate-clock-probe")]
    pub(crate) fn send_reference_row<E>(
        &mut self,
        before_start: impl FnOnce() -> Result<(), E>,
        on_dma_eof: Option<impl FnOnce() -> Result<(), E>>,
    ) -> Result<(), crate::inkplate5v2_bus::BoardRowStartError<I2sTxError, E>> {
        use crate::inkplate5v2_bus::BoardRowStartError;
        if !core::mem::take(&mut self.prepared) {
            return Err(BoardRowStartError::Dma(I2sTxError::Unprepared));
        }
        let Some(on_eof) = on_dma_eof else {
            return Err(BoardRowStartError::Dma(I2sTxError::Unprepared));
        };
        let Some(buffer) = self.buffer.as_mut() else {
            return Err(BoardRowStartError::Dma(I2sTxError::Lost));
        };
        super::reference_row::send(buffer, before_start, on_eof)
    }

    /// One immutable uniform frame using the vendor EOF/latch path.
    #[cfg(any(feature = "inkplate-direct-clear-dry", feature = "inkplate-direct-full-refresh"))]
    pub(crate) fn send_vendor_uniform_frame<E>(
        &mut self,
        frame_budget: Duration,
        snapshot: Option<&mut [u32; 24]>,
        edge: impl FnMut(super::reference_row::VendorEdge) -> Result<(), E>,
    ) -> Result<(), crate::inkplate5v2_bus::BoardRowStartError<I2sTxError, E>> {
        use crate::inkplate5v2_bus::BoardRowStartError;
        if !core::mem::take(&mut self.prepared) {
            return Err(BoardRowStartError::Dma(I2sTxError::Unprepared));
        }
        let Some(buffer) = self.buffer.as_mut() else {
            return Err(BoardRowStartError::Dma(I2sTxError::Lost));
        };
        super::reference_row::vendor_uniform_frame(buffer, frame_budget, snapshot, edge)
    }

    fn send_prepared_using<StartError, Error>(
        &mut self,
        send: impl FnOnce(Parallel, DmaTxBuf) -> SendResult<StartError>,
        map_start: impl FnOnce(StartError) -> Error,
        map_error: impl FnOnce(I2sTxError) -> Error,
        #[allow(unused_mut)] mut on_dma_eof: Option<impl FnOnce() -> Result<(), Error>>,
        on_idle: impl FnOnce(),
    ) -> Result<(), Error> {
        if !self.prepared {
            return Err(map_error(I2sTxError::Unprepared));
        }
        // Consume the armed row exactly once, including when DMA fails.
        self.prepared = false;
        let Some(i2s) = self.i2s.take() else {
            return Err(map_error(I2sTxError::Lost));
        };
        let Some(buffer) = self.buffer.take() else {
            self.i2s = Some(i2s);
            return Err(map_error(I2sTxError::Lost));
        };

        match send(i2s, buffer) {
            Ok(transfer) => {
                // The HAL's transfer.wait() and async wait_for_done()
                // are unbounded. Never wait indefinitely for a stalled
                // panel scanline. The transfer's Drop stops TX/DMA if the
                // deadline is exceeded and the entire bus latches a fault.
                // The HAL's *send()* start path itself still has internal
                // unbounded waits; that limitation is documented and must
                // be addressed before enabling HV on a real panel.
                let start = Instant::now();
                loop {
                    #[cfg(all(feature = "inkplate-prepared-start", not(feature = "inkplate-direct-i2s")))]
                    if on_dma_eof.is_some() && transfer.is_dma_done()
                        && let Some(callback) = on_dma_eof.take()
                        && let Err(error) = callback()
                    {
                        drop(transfer);
                        return Err(error);
                    }
                    if on_dma_eof.is_none() && transfer.is_done() {
                        break;
                    }
                    if start.elapsed() >= Duration::from_millis(25) {
                        drop(transfer);
                        return Err(map_error(I2sTxError::TimedOut));
                    }
                    core::hint::spin_loop();
                }
                on_idle();
                let (i2s, buffer) = transfer.wait();
                self.i2s = Some(i2s);
                self.buffer = Some(buffer);
                Ok(())
            }
            Err((error, i2s, buffer)) => {
                self.i2s = Some(i2s);
                self.buffer = Some(buffer);
                Err(map_start(error))
            }
        }
    }
}
