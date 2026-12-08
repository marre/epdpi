//! Inkplate 5 Gen 2 board composition: classic ESP32 I2S1, direct
//! GPIO controls, PCAL6416A gate signals and TPS65186 rails.
//!
//! # Bring-up lock
//!
//! Ordinary construction leaves panel power locked: `set_power(true)` returns
//! `HardwareNotValidated` before any panel signals are clocked. The
//! underlying PMIC controller's high-voltage `enable` remains crate-private.
//! Use `esp32,inkplate-direct-full-refresh` and explicit `with_full_refresh()`
//! for the hardware-tested blocking full-refresh path, with the stock pinned
//! esp-hal. The legacy `inkplate-full-refresh` feature alone is retained for
//! patched-HAL comparisons. The caller must provide boot preflight, exclusive
//! peripherals, bounded I2C operations and a watchdog as in the board example.
//!
//! `prepare_low_voltage()` is a separate, explicit operation that sets
//! CKV/SPH/LE idle levels, reads PMIC standby registers with off indicators
//! verified and configures PCAL Port 1's GPIO0 clock enable. This
//! changes real low-voltage GPIO output states, so it is **not read-only**.
//! The safer first diagnostic is `power().inspect_expander()`.
//!
//! The three ESP32 control pins are LE GPIO2, CKV GPIO32, SPH GPIO33.
//! SPV lives on expander Port 0 bit 2. DMA uses I2S1, GPIO0 CL and data
//! GPIO4/5/18/19/23/25/26/27, supplied in a preconfigured transmitter.
//! The same I2C owner sequences SPV and PMIC, preventing conflicting writes.
//!
//! The CKV/SPV/SPH/LE microsecond delays call `esp_hal::delay::Delay`,
//! whose elapsed-time loop **busy-waits** on classic ESP32 in blocking
//! and async builds alike. Host builds use a no-op delay for simulated
//! hardware. The direct full-refresh path is blocking only; the four
//! explicit CKV low guards have successful optical validation, not
//! instrumented measurements of panel-side pulse widths.
//!
//! Failure in a signal or DMA transfer latches a bus fault and prevents
//! further scanning. It makes a best-effort power shutdown. Software
//! cancellation/reset can still interrupt cleanup. The caller must verify
//! off-state and follow the board recovery procedure. Optical validation
//! does not establish physical rail voltages or electrical safety margins.

use embedded_hal::digital::OutputPin;
#[cfg(feature = "blocking")]
use embedded_hal::i2c::I2c;
#[cfg(not(feature = "blocking"))]
use embedded_hal_async::i2c::I2c;

use epdpi::EpdParallelBus;
use crate::inkplate5v2_power::{ExpanderSnapshot, Inkplate5v2Power, PowerDelay, PowerError, PowerState};
use crate::inkplate5v2_timing::{self as timing, Inkplate5v2Signals};

/// Bytes in one ED052TC4 row including Soldered's trailing clock bytes.
pub const INKPLATE5V2_ROW_BYTES: usize = 336;
/// Physical ED052TC4 gate rows, exactly one row advance per scanline.
pub const INKPLATE5V2_ROWS: usize = 720;

#[cfg(feature = "inkplate-mono-dry")]
mod mono_diagnostic;
#[cfg(feature = "inkplate-mono-dry")]
pub use mono_diagnostic::{MonoDryTiming, MonoPattern, MonoRowTiming, PackedMonoRow, PhaseTiming};
#[cfg(any(feature = "inkplate-mono-refresh", feature = "inkplate-direct-clear-powered"))]
pub use mono_diagnostic::MonoRefreshCheck;
#[cfg(feature = "inkplate-mono-dry")]
use mono_diagnostic::profile_now_us;

/// Failure while preparing a row or switching its control pins.
#[cfg(feature = "inkplate-prepared-start")]
#[derive(Debug)]
pub enum BoardRowStartError<Dma, Control> {
    /// DMA setup, startup or completion failed.
    Dma(Dma),
    /// The row controls could not be set before TX.
    Control(Control),
}

/// Control callbacks for an immutable repeated-row DMA frame.
#[cfg(feature = "inkplate-direct-full-refresh")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatedFrameEdge {
    /// DMA link started, assert SPH and CKV before TX.
    Start,
    /// DMA EOF, release SPH.
    Eof,
    /// Link stopped, lower CKV and pulse LE with the required guards.
    Latch,
}

/// Transmit the Soldered ED052TC4 row layout via classic ESP32 I2S1.
/// The caller configures the 8-bit data GPIO, GPIO0 clock and DMA channel.
#[allow(async_fn_in_trait)]
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
pub trait Inkplate5v2Dma {
    type Error;
    /// Route owned clock/data GPIOs to I2S after the off-state preflight.
    fn arm_pins(&mut self) -> Result<(), Self::Error>;
    /// Disconnect I2S from the clock/data pads and drive them low.
    /// Must work even if the DMA transfer or its resources were lost.
    fn quiesce_pins(&mut self) -> Result<(), Self::Error>;
    /// Disable output drive and pulls on all clock/data GPIOs.
    fn release_pins(&mut self) -> Result<(), Self::Error>;
    /// Pack and size DMA data without changing GPIO or starting a transfer.
    /// Must complete *before* asserting SPH.
    fn prepare_vendor_row(&mut self, data: &[u8]) -> Result<(), Self::Error>;
    /// Stage a previously packed monochrome diagnostic row in the DMA buffer.
    #[cfg(feature = "inkplate-mono-dry")]
    fn stage_packed_row(&mut self, row: &PackedMonoRow) -> Result<(), Self::Error>;
    /// Transmit the already prepared row. Returns after DMA completion.
    async fn send_prepared_row(&mut self) -> Result<(), Self::Error>;

    /// Establish the row controls immediately before starting TX, then
    /// optionally notify at DMA EOF and again when TX becomes idle.
    #[cfg(feature = "inkplate-prepared-start")]
    fn send_prepared_with_start<E>(
        &mut self,
        before_start: impl FnOnce() -> Result<(), E>,
        on_dma_eof: Option<impl FnOnce() -> Result<(), E>>,
        on_idle: impl FnOnce(),
    ) -> Result<(), BoardRowStartError<Self::Error, E>>;

    /// Optionally transmit one complete 720-row immutable frame.
    /// Return Ok(false) only without touching the transport or invoking
    /// callbacks. On success every row must have completed its three
    /// callbacks in order; DMA must be stopped before returning.
    /// The frame budget is a hard limit on the scanner, in microseconds.
    #[cfg(feature = "inkplate-direct-full-refresh")]
    fn try_send_repeated_frame<E>(
        &mut self,
        _row: &[u8],
        _budget_us: u64,
        _edge: impl FnMut(RepeatedFrameEdge) -> Result<(), E>,
    ) -> Result<bool, BoardRowStartError<Self::Error, E>> {
        Ok(false)
    }
}

/// Direct control pin with explicitly reversible output drive.
pub trait Inkplate5v2ControlPin: OutputPin {
    /// Enable output drive at the requested initial level.
    fn arm_output(&mut self, high: bool) -> Result<(), Self::Error>;
    /// Disable output drive and internal pulls.
    fn release_output(&mut self) -> Result<(), Self::Error>;
}

#[cfg(feature = "esp32")]
impl Inkplate5v2ControlPin for esp_hal::gpio::Flex<'_> {
    fn arm_output(&mut self, high: bool) -> Result<(), Self::Error> {
        use esp_hal::gpio::{Level, OutputConfig};
        self.set_output_enable(false);
        self.set_level(if high { Level::High } else { Level::Low });
        self.apply_output_config(&OutputConfig::default());
        self.set_output_enable(true);
        Ok(())
    }
    fn release_output(&mut self) -> Result<(), Self::Error> {
        use esp_hal::gpio::InputConfig;
        self.set_output_enable(false);
        self.apply_input_config(&InputConfig::default());
        self.set_input_enable(true);
        Ok(())
    }
}

/// Inkplate-specific ESP32 I2S transport with retained, exclusive pin handles.
/// The generic HAL transmitter remains reusable for other boards.
#[cfg(feature = "esp32")]
pub struct Inkplate5v2Tx {
    tx: crate::i2s_parallel::Esp32I2sTx,
    // D0..D7, then CL. These handles are never passed into the HAL I2S
    // constructor. It receives NoPin placeholders instead.
    pins: [esp_hal::gpio::AnyPin<'static>; 9],
    clock_signal: esp_hal::gpio::OutputSignal,
    vendor_pad_drive: bool,
    #[cfg(feature = "inkplate-clock-probe")]
    probe_inputs: bool,
    #[cfg(feature = "inkplate-clock-probe")]
    reference_row: bool,
    armed: bool,
}

#[cfg(feature = "esp32")]
impl Inkplate5v2Tx {
    /// Create the I2S peripheral with no connected pads. GPIO ownership is
    /// retained for disconnection after DMA failure as well as normal off.
    pub fn new(
        i2s: esp_hal::peripherals::I2S1<'static>,
        channel: esp_hal::peripherals::DMA_I2S1<'static>,
        buffer: esp_hal::dma::DmaTxBuf,
        pins: [esp_hal::gpio::AnyPin<'static>; 9],
    ) -> Self {
        use esp_hal::{gpio::NoPin, i2s::parallel::{I2sParallel, TxEightBits}, time::Rate};
        let parallel = I2sParallel::new(
            i2s, channel, Rate::from_mhz(16),
            TxEightBits::new(NoPin, NoPin, NoPin, NoPin, NoPin, NoPin, NoPin, NoPin),
            NoPin,
        );
        #[cfg(not(feature = "blocking"))]
        let parallel = parallel.into_async();
        Self {
            tx: crate::i2s_parallel::Esp32I2sTx::new(parallel, buffer),
            pins,
            clock_signal: if cfg!(any(feature = "inkplate-direct-clear-powered", feature = "inkplate-direct-full-refresh")) {
                esp_hal::gpio::OutputSignal::I2S1O_BCK
            } else {
                esp_hal::gpio::OutputSignal::I2S1O_WS
            },
            vendor_pad_drive: false,
            #[cfg(feature = "inkplate-clock-probe")]
            probe_inputs: false,
            #[cfg(feature = "inkplate-clock-probe")]
            reference_row: cfg!(any(feature = "inkplate-direct-clear-powered", feature = "inkplate-direct-full-refresh")),
            armed: false,
        }
    }

    /// Match Soldered's IO_MUX FUN_DRV=3 setting on the nine I2S
    /// output pads. Only applies when the board arms the pixel pins;
    /// does not alter the direct LE/CKV/SPH controls, clock frequency,
    /// waveform, rail configuration, or high-Z shutdown.
    #[cfg(feature = "inkplate-direct-image-powered")]
    pub fn with_vendor_pad_drive(mut self) -> Self {
        self.vendor_pad_drive = true;
        self
    }

    /// Select Soldered's I2S1 BCK route for a controlled clock comparison.
    ///
    /// Call before handing the transport to the board bus. This changes
    /// which signal will be routed when the bus arms the pins. It keeps
    /// the same I2S configuration and does not drive the pin immediately.
    #[cfg(any(feature = "inkplate-full-refresh", feature = "inkplate-clock-probe"))]
    pub fn with_vendor_bck(mut self) -> Self {
        self.clock_signal = esp_hal::gpio::OutputSignal::I2S1O_BCK;
        self
    }

    /// Also route CL, D0 and D1 pad inputs to PCNT for the logic-only probe.
    #[cfg(feature = "inkplate-clock-probe")]
    pub fn with_clock_probe_inputs(mut self) -> Self {
        self.probe_inputs = true;
        self
    }

    /// Use the Soldered-style I2S FIFO and row sequence for the logic probe.
    /// Requires the bus to release SPH at DMA EOF.
    #[cfg(feature = "inkplate-clock-probe")]
    pub fn with_reference_row(mut self) -> Self {
        self.reference_row = true;
        self.with_vendor_bck()
    }
}

#[cfg(feature = "esp32")]
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
impl Inkplate5v2Dma for Inkplate5v2Tx {
    type Error = crate::i2s_parallel::I2sTxError;

    fn arm_pins(&mut self) -> Result<(), Self::Error> {
        use esp_hal::gpio::{DriveStrength, Flex, OutputConfig, OutputSignal};
        #[cfg(feature = "inkplate-clock-probe")]
        if self.reference_row {
            crate::i2s_parallel::reference_row::configure();
        }
        // Match esp-hal I2S1's 8-bit data_out_signal() and keep all nine
        // routes under the board bus's arm and shutdown ownership.
        let signals = [
            OutputSignal::I2S1O_DATA_0, OutputSignal::I2S1O_DATA_1,
            OutputSignal::I2S1O_DATA_2, OutputSignal::I2S1O_DATA_3,
            OutputSignal::I2S1O_DATA_4, OutputSignal::I2S1O_DATA_5,
            OutputSignal::I2S1O_DATA_6, OutputSignal::I2S1O_DATA_7,
            self.clock_signal,
        ];
        let output_config = if self.vendor_pad_drive {
            OutputConfig::default().with_drive_strength(DriveStrength::_40mA)
        } else {
            OutputConfig::default()
        };
        for (pin, signal) in self.pins.iter_mut().zip(signals) {
            let mut gpio = Flex::new(pin.reborrow());
            gpio.set_low();
            gpio.apply_output_config(&output_config);
            gpio.set_output_enable(true);
            signal.connect_to(&gpio);
            #[cfg(feature = "inkplate-clock-probe")]
            if self.probe_inputs {
                use esp_hal::gpio::InputSignal;
                let routes: &[InputSignal] = if signal == self.clock_signal {
                    &[
                        InputSignal::PCNT0_SIG_CH0,
                        InputSignal::PCNT1_SIG_CH0,
                        InputSignal::PCNT2_SIG_CH0,
                        InputSignal::PCNT3_SIG_CH0,
                    ]
                } else if signal == OutputSignal::I2S1O_DATA_0 {
                    &[InputSignal::PCNT2_CTRL_CH0]
                } else if signal == OutputSignal::I2S1O_DATA_1 {
                    &[InputSignal::PCNT3_CTRL_CH0]
                } else {
                    &[]
                };
                if !routes.is_empty() {
                    gpio.set_input_enable(true);
                    for &route in routes {
                        route.connect_to(&gpio);
                    }
                }
            }
        }
        self.armed = true;
        Ok(())
    }

    fn quiesce_pins(&mut self) -> Result<(), Self::Error> {
        use esp_hal::gpio::{Flex, OutputConfig};
        self.armed = false;
        self.tx.discard_prepared();
        #[cfg(feature = "inkplate-clock-probe")]
        if self.reference_row {
            crate::i2s_parallel::reference_row::stop();
        }
        // Flex::new() disables output and resets GPIO matrix and IO MUX,
        // including the peripheral-controlled output selection. Merely
        // setting a GPIO latch or dropping I2sParallel is insufficient.
        // Disconnect CL first, so subsequent data changes cannot be clocked.
        for pin in self.pins.iter_mut().rev() {
            let mut gpio = Flex::new(pin.reborrow());
            gpio.set_low();
            gpio.apply_output_config(&OutputConfig::default());
            gpio.set_output_enable(true);
        }
        Ok(())
    }

    fn release_pins(&mut self) -> Result<(), Self::Error> {
        use esp_hal::gpio::{Flex, InputConfig};
        self.armed = false;
        self.tx.discard_prepared();
        for pin in self.pins.iter_mut().rev() {
            let mut gpio = Flex::new(pin.reborrow());
            gpio.apply_input_config(&InputConfig::default());
            gpio.set_input_enable(true);
        }
        Ok(())
    }

    fn prepare_vendor_row(&mut self, data: &[u8]) -> Result<(), Self::Error> {
        if !self.armed {
            return Err(Self::Error::Unprepared);
        }
        self.tx.prepare_inkplate5v2_scanline(data)
    }

    #[cfg(feature = "inkplate-mono-dry")]
    fn stage_packed_row(&mut self, row: &PackedMonoRow) -> Result<(), Self::Error> {
        if !self.armed {
            return Err(Self::Error::Unprepared);
        }
        self.tx.stage_packed_inkplate_row(row)
    }

    async fn send_prepared_row(&mut self) -> Result<(), Self::Error> {
        if !self.armed {
            return Err(Self::Error::Unprepared);
        }
        #[cfg(not(feature = "inkplate-direct-i2s"))]
        { self.tx.send_prepared_inkplate5v2_scanline().await }
        #[cfg(feature = "inkplate-direct-i2s")]
        { Err(Self::Error::Unprepared) }
    }

    #[cfg(feature = "inkplate-prepared-start")]
    fn send_prepared_with_start<E>(
        &mut self,
        before_start: impl FnOnce() -> Result<(), E>,
        on_dma_eof: Option<impl FnOnce() -> Result<(), E>>,
        on_idle: impl FnOnce(),
    ) -> Result<(), BoardRowStartError<Self::Error, E>> {
        if !self.armed {
            return Err(BoardRowStartError::Dma(Self::Error::Unprepared));
        }
        #[cfg(feature = "inkplate-clock-probe")]
        if self.reference_row {
            self.tx.send_reference_row(before_start, on_dma_eof)?;
            // Only the automatic-stop sender guarantees TX idle here.
            #[cfg(feature = "inkplate-direct-i2s-stop")]
            on_idle();
            return Ok(());
        }
        #[cfg(not(feature = "inkplate-direct-i2s"))]
        { self.tx.send_prepared_with_start(before_start, on_dma_eof, on_idle) }
        #[cfg(feature = "inkplate-direct-i2s")]
        {
            // No fallback to a HAL transaction in the unpatched probe.
            let _ = (before_start, on_dma_eof, on_idle);
            Err(BoardRowStartError::Dma(Self::Error::Unprepared))
        }
    }

    #[cfg(feature = "inkplate-direct-full-refresh")]
    fn try_send_repeated_frame<E>(
        &mut self,
        row: &[u8],
        budget_us: u64,
        mut edge: impl FnMut(RepeatedFrameEdge) -> Result<(), E>,
    ) -> Result<bool, BoardRowStartError<Self::Error, E>> {
        use crate::i2s_parallel::reference_row::VendorEdge;
        if !self.reference_row {
            return Ok(false);
        }
        self.prepare_vendor_row(row).map_err(BoardRowStartError::Dma)?;
        self.tx.send_vendor_uniform_frame(
            esp_hal::time::Duration::from_micros(budget_us),
            None,
            |event| edge(match event {
                VendorEdge::Start => RepeatedFrameEdge::Start,
                VendorEdge::Eof => RepeatedFrameEdge::Eof,
                VendorEdge::Latch => RepeatedFrameEdge::Latch,
            }),
        )?;
        Ok(true)
    }
}

/// Direct ESP32 pins. Caller supplies exclusive handles with reversible drive.
/// These are independent from the expander pin SPV.
pub struct Inkplate5v2DirectPins<P> {
    pub le: P,
    pub ckv: P,
    pub sph: P,
}

/// Board bus errors. A hardware fault does not imply the PMIC rails are off.
#[derive(Debug)]
#[non_exhaustive]
pub enum Inkplate5v2BusError<I2C, GPIO, DMA> {
    /// PCAL6416A / TPS65186 I2C operation failed.
    Power(PowerError<I2C>),
    /// ESP32 control pin failure.
    Gpio(GPIO),
    /// DMA failure.
    Dma(DMA),
    /// Row size must be exactly 336 bytes.
    RowLength,
    /// An incorrect number of physical rows was requested in the frame.
    FrameRowCount { expected: usize, actual: usize },
    /// Attempted a frame operation without verified power.
    NotPowered,
    /// A previous error leaves the board state uncertain.
    Faulted,
    /// A refresh power session is already active.
    #[cfg(feature = "inkplate-full-refresh")]
    AlreadyPowered,
    /// The diagnostic or full refresh exceeded its time budget.
    #[cfg(any(feature = "inkplate-mono-refresh", feature = "inkplate-full-refresh", feature = "inkplate-direct-clear-powered"))]
    ScanTimedOut,
    /// Physical driver enable is locked pending hardware validation.
    HardwareNotValidated,
}

/// Compact result alias for an operation that may fail in I2C, GPIO or DMA.
pub type Inkplate5v2Result<I2cError, PinError, DmaError> =
    Result<(), Inkplate5v2BusError<I2cError, PinError, DmaError>>;

#[cfg(feature = "inkplate-bias-diagnostic")]
type PanelBiasResult<I2cError, PinError, DmaError> =
    Result<crate::inkplate5v2_power::PanelBiasSnapshot, Inkplate5v2BusError<I2cError, PinError, DmaError>>;

/// Ramp result and shutdown result are kept even when both operations fail.
#[cfg(feature = "inkplate-bias-diagnostic")]
pub struct PanelBiasCheck<I2cError, PinError, DmaError> {
    pub ramp: PanelBiasResult<I2cError, PinError, DmaError>,
    pub shutdown: Inkplate5v2Result<I2cError, PinError, DmaError>,
}

/// Timing of the most recent full-refresh scan, measured at frame boundaries.
#[cfg(feature = "inkplate-full-refresh")]
#[derive(Clone, Copy, Debug, Default)]
pub struct FullRefreshTiming {
    /// Number of successfully completed frames.
    pub frames: usize,
    /// Time from bias-ready to the last completed frame, excluding shutdown.
    pub scan_us: u64,
    /// Shortest completed frame, including its power check and settling gap.
    pub min_frame_us: u64,
    /// Longest completed frame, in microseconds.
    pub max_frame_us: u64,
    scan_start_us: u64,
    frame_start_us: u64,
}

/// Shared state machine for the board. Does not silently initialize or
/// energize the panel in its constructor.
pub struct Inkplate5v2Bus<TX, I2C, DELAY, P> {
    tx: TX,
    power: Inkplate5v2Power<I2C, DELAY>,
    pins: Inkplate5v2DirectPins<P>,
    faulted: bool,
    io_released: bool,
    pads_armed: bool,
    pads_release_pending: bool,
    frame_open: bool,
    row_pending: bool,
    completed_rows: usize,
    #[cfg(feature = "inkplate-full-refresh")]
    full_refresh_enabled: bool,
    #[cfg(feature = "inkplate-full-refresh")]
    scan_deadline_us: Option<u64>,
    #[cfg(feature = "inkplate-full-refresh")]
    full_refresh_timing: FullRefreshTiming,
    #[cfg(any(feature = "inkplate-full-refresh", feature = "inkplate-clock-probe"))]
    release_sph_on_eof: bool,
    #[cfg(feature = "inkplate-mono-dry")]
    mono_row_timing: MonoRowTiming,
    #[cfg(feature = "inkplate-mono-dry")]
    mono_row_stamps: [u64; 5],
    #[cfg(feature = "inkplate-mono-dry")]
    diagnostic_uninstrumented: bool,
}

impl<TX, I2C, DELAY, P> Inkplate5v2Bus<TX, I2C, DELAY, P> {
    /// Construct from an I2S1 DMA transmitter, shared PMIC/expander I2C
    /// owner and the three control pins. No GPIO operations happen here.
    pub fn new(
        tx: TX,
        power: Inkplate5v2Power<I2C, DELAY>,
        pins: Inkplate5v2DirectPins<P>,
    ) -> Self {
        Self {
            tx,
            power,
            pins,
            faulted: false,
            io_released: false,
            pads_armed: false,
            pads_release_pending: false,
            frame_open: false,
            row_pending: false,
            completed_rows: 0,
            #[cfg(feature = "inkplate-full-refresh")]
            full_refresh_enabled: false,
            #[cfg(feature = "inkplate-full-refresh")]
            scan_deadline_us: None,
            #[cfg(feature = "inkplate-full-refresh")]
            full_refresh_timing: FullRefreshTiming::default(),
            #[cfg(any(feature = "inkplate-full-refresh", feature = "inkplate-clock-probe"))]
            release_sph_on_eof: false,
            #[cfg(feature = "inkplate-mono-dry")]
            mono_row_timing: MonoRowTiming::default(),
            #[cfg(feature = "inkplate-mono-dry")]
            mono_row_stamps: [0; 5],
            #[cfg(feature = "inkplate-mono-dry")]
            diagnostic_uninstrumented: false,
        }
    }

    /// Opt in to powered full refreshes through the normal `EpdParallelBus` API.
    ///
    /// Call after the board's boot preflight, with the tested prepared-start
    /// HAL or the opt-in direct I2S transport. The caller must supervise
    /// the operation with a watchdog and provide exclusive control of the
    /// board's peripherals. Direct framebuffer integration still requires
    /// hardware validation.
    #[cfg(feature = "inkplate-full-refresh")]
    pub fn with_full_refresh(mut self) -> Self {
        self.full_refresh_enabled = true;
        #[cfg(feature = "inkplate-direct-full-refresh")]
        { self.release_sph_on_eof = true; }
        self
    }

    /// Return the most recent scan timing, available after panel shutdown.
    #[cfg(feature = "inkplate-full-refresh")]
    pub fn full_refresh_timing(&self) -> FullRefreshTiming {
        self.full_refresh_timing
    }

    /// Opt in to releasing source start at DMA EOF, as the vendor does.
    /// The latch still waits for TX idle before advancing the panel row.
    #[cfg(any(feature = "inkplate-full-refresh", feature = "inkplate-clock-probe"))]
    pub fn with_eof_source_start(mut self) -> Self {
        self.release_sph_on_eof = true;
        self
    }

    #[cfg(feature = "inkplate-mono-dry")]
    fn profile_diagnostic_rows(&self) -> bool {
        if self.diagnostic_uninstrumented { return false; }
        #[cfg(feature = "inkplate-full-refresh")]
        { self.scan_deadline_us.is_none() }
        #[cfg(not(feature = "inkplate-full-refresh"))]
        { true }
    }

    /// Access the PMIC / expander for read-only inspection.
    pub fn power(&mut self) -> &mut Inkplate5v2Power<I2C, DELAY> {
        &mut self.power
    }

    /// Return the constituent devices, without changing hardware state.
    /// Do not call this while a DMA transfer or power sequence is active.
    pub fn release(self) -> (TX, Inkplate5v2Power<I2C, DELAY>, Inkplate5v2DirectPins<P>) {
        (self.tx, self.power, self.pins)
    }
}

/// Borrowed view over the direct pins and the expander signal owned by
/// the PMIC controller. No independent I2C access is possible.
struct Signals<'a, I2C, DELAY, P> {
    power: &'a mut Inkplate5v2Power<I2C, DELAY>,
    pins: &'a mut Inkplate5v2DirectPins<P>,
    // Only the explicit cached-SPV diagnostic supplies a fresh latch.
    frame_latch: Option<u8>,
}

#[allow(async_fn_in_trait)]
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
impl<I2C: I2c, DELAY: PowerDelay, P: Inkplate5v2ControlPin> Inkplate5v2Signals
    for Signals<'_, I2C, DELAY, P>
{
    type Error = Inkplate5v2BusError<I2C::Error, P::Error, ()>;

    #[cfg_attr(feature = "inkplate-direct-i2s-fast", inline(always))]
    async fn set_le(&mut self, high: bool) -> Result<(), Self::Error> {
        let pin = &mut self.pins.le;
        if high { pin.set_high() } else { pin.set_low() }.map_err(Inkplate5v2BusError::Gpio)
    }
    #[cfg_attr(feature = "inkplate-direct-i2s-fast", inline(always))]
    async fn set_ckv(&mut self, high: bool) -> Result<(), Self::Error> {
        let pin = &mut self.pins.ckv;
        if high { pin.set_high() } else { pin.set_low() }.map_err(Inkplate5v2BusError::Gpio)
    }
    #[cfg_attr(feature = "inkplate-direct-i2s-fast", inline(always))]
    async fn set_sph(&mut self, high: bool) -> Result<(), Self::Error> {
        let pin = &mut self.pins.sph;
        if high { pin.set_high() } else { pin.set_low() }.map_err(Inkplate5v2BusError::Gpio)
    }
    async fn set_spv(&mut self, high: bool) -> Result<(), Self::Error> {
        let result = if let Some(latch) = self.frame_latch.as_mut() {
            self.power.set_spv_from_frame_latch(latch, high).await
        } else {
            self.power.set_spv(high).await
        };
        result.map_err(Inkplate5v2BusError::Power)
    }
    fn busy_wait_us(&mut self, us: u32) {
        #[cfg(feature = "esp32")]
        {
            // Directly invoke the HAL's elapsed-time busy loop. Never await
            // an async timer or yield between time-critical GPIO transitions.
            esp_hal::delay::Delay::new().delay_micros(us);
        }
        #[cfg(not(feature = "esp32"))]
        {
            // Host-only simulation cannot activate HV (set_power(true) is
            // locked), so no real frame runs. Fake signal tests separately
            // record and verify the requested minimum delays.
            let _ = us;
        }
    }
}

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
impl<TX: Inkplate5v2Dma, I2C: I2c, DELAY: PowerDelay, P: Inkplate5v2ControlPin>
    Inkplate5v2Bus<TX, I2C, DELAY, P>
{
    /// Low-voltage preparation, **not** a read-only diagnostic.
    /// Does not enable high-voltage rails, source outputs or send DMA data.
    pub async fn prepare_low_voltage(
        &mut self,
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        self.faulted = true;
        let result = self.prepare_sequence(true).await;
        if result.is_ok() {
            self.faulted = false;
        } else if self.pads_release_pending {
            let _ = self.shutdown(true).await;
        }
        result
    }

    async fn prepare_sequence(
        &mut self,
        route_i2s: bool,
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        // Fail closed before driving any direct panel pins. On a repeat
        // cycle, verify the released GPIO configuration and rearm only
        // while PMIC controls are still low.
        if self.io_released {
            self.power.rearm_panel_controls().await.map_err(Inkplate5v2BusError::Power)?;
            self.io_released = false;
        } else {
            self.power.preflight_low_voltage().await.map_err(Inkplate5v2BusError::Power)?;
            self.power.initialize().await.map_err(Inkplate5v2BusError::Power)?;
        }
        self.pads_armed = true;
        self.pads_release_pending = true;
        self.pins.le.arm_output(false).map_err(Inkplate5v2BusError::Gpio)?;
        self.pins.ckv.arm_output(false).map_err(Inkplate5v2BusError::Gpio)?;
        self.pins.sph.arm_output(false).map_err(Inkplate5v2BusError::Gpio)?;
        {
            let mut s = Signals { power: &mut self.power, pins: &mut self.pins, frame_latch: None };
            timing::idle_before_power(&mut s).await.map_err(|e| match e {
                Inkplate5v2BusError::Power(e) => Inkplate5v2BusError::Power(e),
                Inkplate5v2BusError::Gpio(e) => Inkplate5v2BusError::Gpio(e),
                _ => Inkplate5v2BusError::Faulted,
            })?;
        }
        if route_i2s {
            self.tx.arm_pins().map_err(Inkplate5v2BusError::Dma)?;
        } else {
            // Drive CL/data low as plain GPIO. Keep them disconnected from I2S.
            self.tx.quiesce_pins().map_err(Inkplate5v2BusError::Dma)?;
        }
        self.power.configure_clock_gate().await.map_err(Inkplate5v2BusError::Power)?;
        self.io_released = false;
        Ok(())
    }

    /// Run one supervised bias check and immediately request shutdown.
    ///
    /// The caller must obtain explicit operator arming first. This operation
    /// keeps OE low, clocks no data and never exposes a powered bus to callers.
    /// A failed shutdown is indeterminate and requires board-level recovery.
    #[cfg(feature = "inkplate-bias-diagnostic")]
    pub async fn check_panel_bias(&mut self) -> PanelBiasCheck<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return PanelBiasCheck {
                ramp: Err(Inkplate5v2BusError::Faulted),
                shutdown: Err(Inkplate5v2BusError::Faulted),
            };
        }
        let ramp = self.check_panel_bias_ramp().await;
        let shutdown = if self.power.state() == PowerState::Uninitialized {
            Ok(())
        } else {
            self.shutdown_inner(false, true).await
        };
        self.faulted = true;
        PanelBiasCheck { ramp, shutdown }
    }

    #[cfg(feature = "inkplate-bias-diagnostic")]
    async fn check_panel_bias_ramp(
        &mut self,
    ) -> PanelBiasResult<I2C::Error, P::Error, TX::Error> {
        self.prepare_sequence(false).await?;
        self.power.enable_logic_supply().await.map_err(Inkplate5v2BusError::Power)?;
        self.power.prepare_bias_power_good().await.map_err(Inkplate5v2BusError::Power)?;
        self.pins.sph.set_high().map_err(Inkplate5v2BusError::Gpio)?;
        self.power.ramp_after_logic(false).await.map_err(Inkplate5v2BusError::Power)
    }

    /// Transmit and latch one row with the panel logic supply enabled.
    /// OE, PWRUP, VCOM, GMOD and SPV remain low. The caller must arm the
    /// diagnostic before entering and provide a watchdog around HAL startup.
    #[cfg(feature = "inkplate-row-diagnostic")]
    pub async fn check_board_row(
        &mut self,
        data: &[u8; INKPLATE5V2_ROW_BYTES],
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        self.check_board_row_with_latch(data, || {}).await
    }

    /// Run the logic-only probe and call `after_latch` before shutdown.
    #[cfg(feature = "inkplate-clock-probe")]
    pub fn check_board_row_captured(
        &mut self,
        data: &[u8; INKPLATE5V2_ROW_BYTES],
        after_latch: impl FnOnce(),
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        self.check_board_row_with_latch(data, after_latch)
    }

    /// Exercise 32 logic-only transfers using four repeating row patterns.
    /// No vertical frame start, OE or bias request is permitted. The callback
    /// runs after each completed latch, before the next row is prepared.
    /// The caller must provide a watchdog, as for the one-row diagnostic.
    #[cfg(feature = "inkplate-direct-i2s-stop")]
    pub fn check_board_rows_captured(
        &mut self,
        data: &[[u8; INKPLATE5V2_ROW_BYTES]; 4],
        mut after_latch: impl FnMut(usize),
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        let result = (|| {
            self.prepare_logic_row_diagnostic()?;
            for index in 0..32 {
                self.transmit_row(|tx| tx.prepare_vendor_row(&data[index % 4]))?;
                self.latch_row()?;
                after_latch(index);
                self.power.verify_logic_ready(true).map_err(Inkplate5v2BusError::Power)?;
            }
            Ok(())
        })();
        let shutdown = self.shutdown_panel();
        self.faulted = true;
        shutdown.and(result)
    }

    /// Run one complete, bounded 720-row frame with logic supply only.
    /// OE, GMOD, PWRUP and VCOM stay low. SPV is toggled by the ordinary
    /// frame sequencer and returned low before verifying logic power.
    /// The caller must arm the diagnostic and supervise it with a watchdog.
    /// The returned time includes capture callback overhead and frame settle.
    #[cfg(feature = "inkplate-direct-i2s-stop")]
    pub fn check_board_frame_captured(
        &mut self,
        data: &[[u8; INKPLATE5V2_ROW_BYTES]; 4],
        mut after_latch: impl FnMut(usize),
    ) -> Result<u64, Inkplate5v2BusError<I2C::Error, P::Error, TX::Error>> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        let result = (|| {
            self.prepare_logic_row_diagnostic()?;
            self.power.verify_logic_ready(true).map_err(Inkplate5v2BusError::Power)?;
            let started = self.power.now_us();
            self.start_frame_inner()?;
            for index in 0..INKPLATE5V2_ROWS {
                self.write_row_inner(&data[index % 4])?;
                self.next_row_inner()?;
                after_latch(index);
            }
            self.end_frame_inner()?;
            let elapsed = self.power.now_us().saturating_sub(started);
            self.power.set_spv(false).map_err(Inkplate5v2BusError::Power)?;
            self.power.verify_logic_ready(true).map_err(Inkplate5v2BusError::Power)?;
            Ok(elapsed)
        })();
        let shutdown = self.shutdown_panel();
        self.faulted = true;
        shutdown.and(result)
    }

    #[cfg(feature = "inkplate-row-diagnostic")]
    async fn check_board_row_with_latch(
        &mut self,
        data: &[u8; INKPLATE5V2_ROW_BYTES],
        after_latch: impl FnOnce(),
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        let row = self.check_board_row_inner(data, after_latch).await;
        let shutdown = self.shutdown_panel().await;
        self.faulted = true;
        shutdown.and(row)
    }

    #[cfg(feature = "inkplate-row-diagnostic")]
    async fn check_board_row_inner(
        &mut self,
        data: &[u8; INKPLATE5V2_ROW_BYTES],
        after_latch: impl FnOnce(),
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        self.prepare_logic_row_diagnostic().await?;
        self.transmit_row(|tx| tx.prepare_vendor_row(data)).await?;
        self.latch_row().await?;
        after_latch();
        self.power.verify_logic_ready(true).await.map_err(Inkplate5v2BusError::Power)?;
        Ok(())
    }

    #[cfg(feature = "inkplate-row-diagnostic")]
    async fn prepare_logic_row_diagnostic(
        &mut self,
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        self.prepare_sequence(false).await?;
        self.power.enable_logic_supply().await.map_err(Inkplate5v2BusError::Power)?;
        self.tx.arm_pins().map_err(Inkplate5v2BusError::Dma)?;
        self.pins.sph.set_high().map_err(Inkplate5v2BusError::Gpio)
    }

    #[cfg(any(feature = "inkplate-mono-refresh", feature = "inkplate-full-refresh", feature = "inkplate-direct-clear-powered"))]
    async fn prepare_powered_refresh(&mut self) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        self.prepare_logic_row_diagnostic().await?;
        self.power.prepare_bias_power_good().await.map_err(Inkplate5v2BusError::Power)?;
        self.power.ramp_after_logic(true).await.map_err(Inkplate5v2BusError::Power)?;
        Ok(())
    }

    #[cfg(feature = "inkplate-full-refresh")]
    async fn begin_full_refresh(&mut self) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        if self.scan_deadline_us.is_some() {
            return Err(Inkplate5v2BusError::AlreadyPowered);
        }
        self.full_refresh_timing = FullRefreshTiming::default();
        if let Err(error) = self.prepare_powered_refresh().await {
            if self.power.state() != PowerState::Uninitialized {
                self.emergency_off().await;
            }
            return Err(error);
        }
        // Give the general framebuffer path extra margin over the 2.85 s
        // fixed-image run. This bounds the operation, not the waveform.
        let start = self.power.now_us();
        self.scan_deadline_us = Some(start.saturating_add(6_000_000));
        self.full_refresh_timing.scan_start_us = start;
        Ok(())
    }

    /// Shut down prepared panel GPIOs and request PMIC off. This is also
    /// available to the HV-locked low-voltage diagnostic firmware.
    pub async fn shutdown_panel(&mut self) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        self.set_power(false).await
    }

    /// Non-driving snapshot. Does not require or establish an initialized
    /// board; no GPIO values are modified.
    pub async fn inspect(
        &mut self,
    ) -> Result<ExpanderSnapshot, PowerError<I2C::Error>> {
        self.power.inspect_expander().await
    }

    fn signal_error(
        e: Inkplate5v2BusError<I2C::Error, P::Error, ()>,
    ) -> Inkplate5v2BusError<I2C::Error, P::Error, TX::Error> {
        match e {
            Inkplate5v2BusError::Power(e) => Inkplate5v2BusError::Power(e),
            Inkplate5v2BusError::Gpio(e) => Inkplate5v2BusError::Gpio(e),
            _ => Inkplate5v2BusError::Faulted,
        }
    }

    async fn emergency_off(&mut self) {
        let _ = self.shutdown(true).await;
    }

    // One ordering for ordinary and emergency shutdown. Mark the bus
    // unusable before the first await so a cancelled future cannot resume
    // scanning. A healthy ordinary shutdown restores reusability.
    async fn shutdown(
        &mut self,
        emergency: bool,
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        #[cfg(feature = "inkplate-full-refresh")]
        let restore_pgood = self.full_refresh_enabled;
        #[cfg(not(feature = "inkplate-full-refresh"))]
        let restore_pgood = false;
        self.shutdown_inner(emergency, restore_pgood).await
    }

    async fn shutdown_inner(
        &mut self,
        emergency: bool,
        #[cfg_attr(not(feature = "inkplate-bias-diagnostic"), allow(unused_variables))]
        bias_check: bool,
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        #[cfg(feature = "inkplate-full-refresh")]
        { self.scan_deadline_us = None; }
        let previously_faulted = self.faulted;
        self.faulted = true;
        if self.io_released {
            self.release_direct_pads()?;
            self.power.verify_released_controls().await.map_err(Inkplate5v2BusError::Power)?;
            if emergency || previously_faulted {
                return Err(Inkplate5v2BusError::Faulted);
            }
            self.faulted = false;
            return Ok(());
        }
        let gate = self.power.quiesce_panel().await;
        let low = self.quiesce_direct_pads();
        // Even an OE or direct GPIO failure must not skip PMIC shutdown.
        #[cfg(feature = "inkplate-bias-diagnostic")]
        let off = if bias_check {
            self.power.disable_after_bias_check().await
        } else {
            self.power.disable().await
        };
        #[cfg(not(feature = "inkplate-bias-diagnostic"))]
        let off = self.power.disable().await;
        // Always remove direct pad drive, even if PMIC status is uncertain.
        // Keep expander OE/GMOD/SPV driven low on uncertain rail shutdown.
        let direct_z = self.release_direct_pads();
        let expander_z = if off.is_ok() && self.power.state() == PowerState::Idle {
            self.power.release_panel_controls().await
        } else {
            Ok(())
        };
        self.frame_open = false;
        self.row_pending = false;
        self.completed_rows = 0;
        // Record a successfully released state even if quiescing reported
        // an earlier error. A retry must not drive the pins again.
        self.io_released = off.is_ok()
            && expander_z.is_ok()
            && self.power.state() == PowerState::Idle;
        gate.map_err(Inkplate5v2BusError::Power)?;
        low?;
        off.map_err(Inkplate5v2BusError::Power)?;
        direct_z?;
        expander_z.map_err(Inkplate5v2BusError::Power)?;
        if emergency || previously_faulted || self.power.state() == PowerState::Faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        self.faulted = false;
        Ok(())
    }

    // Once this is attempted, never drive the pads low again on a retry.
    // A cancelled shutdown may leave them low, so release remains pending.
    fn quiesce_direct_pads(&mut self) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        if !self.pads_armed {
            return Ok(());
        }
        self.pads_armed = false;
        let dma = self.tx.quiesce_pins();
        let mut first_gpio_error = None;
        for pin in [&mut self.pins.sph, &mut self.pins.ckv, &mut self.pins.le] {
            if let Err(error) = pin.set_low()
                && first_gpio_error.is_none()
            {
                first_gpio_error = Some(error);
            }
        }
        dma.map_err(Inkplate5v2BusError::Dma)?;
        if let Some(error) = first_gpio_error {
            return Err(Inkplate5v2BusError::Gpio(error));
        }
        Ok(())
    }

    fn release_direct_pads(&mut self) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        if !self.pads_release_pending {
            return Ok(());
        }
        let dma = self.tx.release_pins();
        let mut first_gpio_error = None;
        for pin in [&mut self.pins.le, &mut self.pins.ckv, &mut self.pins.sph] {
            if let Err(error) = pin.release_output()
                && first_gpio_error.is_none()
            {
                first_gpio_error = Some(error);
            }
        }
        dma.map_err(Inkplate5v2BusError::Dma)?;
        if let Some(error) = first_gpio_error {
            return Err(Inkplate5v2BusError::Gpio(error));
        }
        self.pads_release_pending = false;
        Ok(())
    }

    async fn require_ready(
        &mut self,
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        if self.io_released || self.power.state() != PowerState::On {
            return Err(Inkplate5v2BusError::NotPowered);
        }
        #[cfg(feature = "inkplate-full-refresh")]
        if self.scan_deadline_us.is_some_and(|deadline| self.power.now_us() >= deadline) {
            self.emergency_off().await;
            return Err(Inkplate5v2BusError::ScanTimedOut);
        }
        Ok(())
    }

    async fn start_frame_inner(&mut self)
        -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error>
    {
        self.start_frame_with_latch(None).await
    }

    async fn start_frame_with_latch(&mut self, frame_latch: Option<u8>)
        -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error>
    {
        if self.frame_open || self.row_pending {
            return Err(Inkplate5v2BusError::Faulted);
        }
        let mut s = Signals { power: &mut self.power, pins: &mut self.pins, frame_latch };
        timing::frame_start(&mut s).await.map_err(Self::signal_error)?;
        self.frame_open = true;
        self.completed_rows = 0;
        Ok(())
    }

    async fn write_row_inner(&mut self, data: &[u8])
        -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error>
    {
        self.write_row_using(data.len(), |tx| tx.prepare_vendor_row(data)).await
    }

    async fn write_row_using(
        &mut self,
        len: usize,
        stage: impl FnOnce(&mut TX) -> Result<(), TX::Error>,
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        if !self.frame_open || self.row_pending {
            return Err(Inkplate5v2BusError::Faulted);
        }
        if self.completed_rows >= INKPLATE5V2_ROWS {
            return Err(Inkplate5v2BusError::FrameRowCount {
                expected: INKPLATE5V2_ROWS,
                actual: self.completed_rows + 1,
            });
        }
        if len != INKPLATE5V2_ROW_BYTES {
            return Err(Inkplate5v2BusError::RowLength);
        }
        self.transmit_row(stage).await?;
        self.row_pending = true;
        Ok(())
    }

    async fn transmit_row(
        &mut self,
        stage: impl FnOnce(&mut TX) -> Result<(), TX::Error>,
    ) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        // Fill and size the DMA buffer while SPH is still high.
        #[cfg(feature = "inkplate-mono-dry")]
        let profile = self.profile_diagnostic_rows();
        #[cfg(feature = "inkplate-mono-dry")]
        let stage_start = if profile { profile_now_us() } else { 0 };
        stage(&mut self.tx).map_err(Inkplate5v2BusError::Dma)?;
        #[cfg(feature = "inkplate-mono-dry")]
        let priming_start = if profile { profile_now_us() } else { 0 };
        #[cfg(any(feature = "inkplate-full-refresh", feature = "inkplate-clock-probe"))]
        let release_on_eof = self.release_sph_on_eof;
        #[cfg(all(
            feature = "inkplate-prepared-start",
            not(any(feature = "inkplate-full-refresh", feature = "inkplate-clock-probe")),
        ))]
        let release_on_eof = false;
        #[cfg(not(feature = "inkplate-prepared-start"))]
        let mut signals = Signals { power: &mut self.power, pins: &mut self.pins, frame_latch: None };
        #[cfg(not(feature = "inkplate-prepared-start"))]
        {
            timing::row_start(&mut signals).await.map_err(Self::signal_error)?;
            self.tx.send_prepared_row().await.map_err(Inkplate5v2BusError::Dma)
        }
        #[cfg(feature = "inkplate-prepared-start")]
        {
            // These synchronous callbacks borrow the controls sequentially.
            let signals = core::cell::RefCell::new(Signals { power: &mut self.power, pins: &mut self.pins, frame_latch: None });
            #[cfg(feature = "inkplate-mono-dry")]
            let (mut before_tx, mut idle) = (0, 0);
            let result = self.tx.send_prepared_with_start(
                || {
                    #[cfg(feature = "inkplate-mono-dry")]
                    if profile { before_tx = profile_now_us(); }
                    timing::row_start(&mut *signals.borrow_mut())
                },
                release_on_eof.then_some(|| signals.borrow_mut().set_sph(true)),
                || {
                    #[cfg(feature = "inkplate-mono-dry")]
                    if profile { idle = profile_now_us(); }
                },
            );
            match result {
                Ok(()) => {
                    #[cfg(feature = "inkplate-mono-dry")]
                    if profile {
                        let reclaimed = profile_now_us();
                        self.mono_row_stamps = [stage_start, priming_start, before_tx, idle, reclaimed];
                    }
                    Ok(())
                }
                Err(BoardRowStartError::Dma(error)) => Err(Inkplate5v2BusError::Dma(error)),
                Err(BoardRowStartError::Control(error)) => Err(Self::signal_error(error)),
            }
        }
    }

    async fn latch_row(&mut self) -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error> {
        let mut s = Signals { power: &mut self.power, pins: &mut self.pins, frame_latch: None };
        timing::row_end(&mut s).await.map_err(Self::signal_error)
    }

    async fn next_row_inner(&mut self)
        -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error>
    {
        if !self.frame_open || !self.row_pending {
            return Err(Inkplate5v2BusError::Faulted);
        }
        #[cfg(feature = "inkplate-mono-dry")]
        let profile = self.profile_diagnostic_rows();
        #[cfg(feature = "inkplate-mono-dry")]
        let latch_start = if profile { profile_now_us() } else { 0 };
        self.latch_row().await?;
        #[cfg(feature = "inkplate-mono-dry")]
        if profile {
            self.mono_row_timing.record_row(
                self.mono_row_stamps,
                latch_start,
                profile_now_us(),
            );
        }
        self.row_pending = false;
        self.completed_rows += 1;
        Ok(())
    }

    async fn end_frame_inner(&mut self)
        -> Inkplate5v2Result<I2C::Error, P::Error, TX::Error>
    {
        if !self.frame_open || self.row_pending {
            return Err(Inkplate5v2BusError::Faulted);
        }
        if self.completed_rows != INKPLATE5V2_ROWS {
            return Err(Inkplate5v2BusError::FrameRowCount {
                expected: INKPLATE5V2_ROWS,
                actual: self.completed_rows,
            });
        }
        let mut s = Signals { power: &mut self.power, pins: &mut self.pins, frame_latch: None };
        timing::frame_end(&mut s).await;
        self.frame_open = false;
        Ok(())
    }
}

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
impl<TX: Inkplate5v2Dma, I2C: I2c, DELAY: PowerDelay, P: Inkplate5v2ControlPin>
    EpdParallelBus for Inkplate5v2Bus<TX, I2C, DELAY, P>
{
    type Error = Inkplate5v2BusError<I2C::Error, P::Error, TX::Error>;

    async fn set_power(&mut self, on: bool) -> Result<(), Self::Error> {
        if on {
            #[cfg(feature = "inkplate-full-refresh")]
            if self.full_refresh_enabled {
                return self.begin_full_refresh().await;
            }
            return Err(Inkplate5v2BusError::HardwareNotValidated);
        }
        if self.power.state() == PowerState::Uninitialized {
            return if self.faulted { Err(Inkplate5v2BusError::Faulted) } else { Ok(()) };
        }
        self.shutdown(false).await
    }

    async fn start_frame(&mut self) -> Result<(), Self::Error> {
        self.require_ready().await?;
        #[cfg(feature = "inkplate-full-refresh")]
        if self.scan_deadline_us.is_some() {
            self.full_refresh_timing.frame_start_us = self.power.now_us();
        }
        // PowerState::On is only a cached fact from the initial ramp. Check
        // both PGOOD sources and the actual output latches before *each*
        // vertical scan; do not drive another frame after rails disappear.
        let health = self.power.verify_live_rails().await.map_err(Inkplate5v2BusError::Power);
        if health.is_err() {
            self.emergency_off().await;
            return health;
        }
        let result = self.start_frame_inner().await;
        if result.is_err() { self.emergency_off().await; }
        result
    }

    #[cfg(feature = "inkplate-direct-full-refresh")]
    async fn write_repeated_frame(&mut self, data: &[u8], rows: usize) -> Result<(), Self::Error> {
        self.require_ready().await?;
        // Never start an incomplete or oversized physical frame.
        if rows != INKPLATE5V2_ROWS || data.len() != INKPLATE5V2_ROW_BYTES {
            let error = if rows != INKPLATE5V2_ROWS {
                Inkplate5v2BusError::FrameRowCount {
                    expected: INKPLATE5V2_ROWS, actual: rows,
                }
            } else {
                Inkplate5v2BusError::RowLength
            };
            self.emergency_off().await;
            return Err(error);
        }
        // Preserve the public frame entry point, including live-rail
        // checks, corrected vertical initialization, and frame timing.
        self.start_frame().await?;
        self.require_ready().await?;
        let budget_us = self.scan_deadline_us.map_or(100_000, |deadline|
            deadline.saturating_sub(self.power.now_us()).min(100_000));
        if budget_us == 0 {
            self.emergency_off().await;
            return Err(Inkplate5v2BusError::ScanTimedOut);
        }

        let mut completed = 0usize;
        let mut signals = Signals {
            power: &mut self.power, pins: &mut self.pins, frame_latch: None,
        };
        let result = self.tx.try_send_repeated_frame(data, budget_us, |edge| {
            match edge {
                RepeatedFrameEdge::Start => timing::row_start(&mut signals),
                RepeatedFrameEdge::Eof => signals.set_sph(true),
                RepeatedFrameEdge::Latch => {
                    // Same three 1 us guards as the validated vendor
                    // clear, without the redundant second SPH write.
                    signals.set_ckv(false)?;
                    signals.busy_wait_us(1);
                    signals.set_le(true)?;
                    signals.busy_wait_us(1);
                    signals.set_le(false)?;
                    signals.busy_wait_us(1);
                    completed += 1;
                    Ok(())
                }
            }
        }).map_err(|error| match error {
            BoardRowStartError::Dma(error) => Inkplate5v2BusError::Dma(error),
            BoardRowStartError::Control(error) => Self::signal_error(error),
        });
        match result {
            Ok(true) if completed == rows => {
                self.completed_rows = completed;
            }
            Ok(false) if completed == 0 => {
                // Optional hook unsupported: keep ordinary semantics.
                for _ in 0..rows {
                    self.write_scanline(data).await?;
                    self.next_row().await?;
                }
            }
            Ok(_) => {
                self.emergency_off().await;
                return Err(Inkplate5v2BusError::FrameRowCount {
                    expected: rows, actual: completed,
                });
            }
            Err(error) => {
                self.emergency_off().await;
                return Err(error);
            }
        }
        // Checks the overall deadline again, verifies the completed row
        // count, settles the frame and records the existing timing fields.
        self.end_frame().await
    }

    async fn write_scanline(&mut self, data: &[u8]) -> Result<(), Self::Error> {
        self.require_ready().await?;
        let result = self.write_row_inner(data).await;
        if result.is_err() { self.emergency_off().await; }
        result
    }

    async fn next_row(&mut self) -> Result<(), Self::Error> {
        self.require_ready().await?;
        let result = self.next_row_inner().await;
        if result.is_err() { self.emergency_off().await; }
        result
    }

    async fn end_frame(&mut self) -> Result<(), Self::Error> {
        self.require_ready().await?;
        let result = self.end_frame_inner().await;
        if result.is_err() { self.emergency_off().await; }
        #[cfg(feature = "inkplate-full-refresh")]
        if result.is_ok() && self.scan_deadline_us.is_some() {
            let now = self.power.now_us();
            let timing = &mut self.full_refresh_timing;
            let frame_us = now.saturating_sub(timing.frame_start_us);
            timing.min_frame_us = if timing.frames == 0 {
                frame_us
            } else {
                timing.min_frame_us.min(frame_us)
            };
            timing.max_frame_us = timing.max_frame_us.max(frame_us);
            timing.scan_us = now.saturating_sub(timing.scan_start_us);
            timing.frames += 1;
        }
        result
    }
}

#[cfg(test)]
mod tests;
