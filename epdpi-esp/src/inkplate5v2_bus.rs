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
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    extern crate std;

    use super::*;
    use core::convert::Infallible;
    use embedded_hal::digital::ErrorType as PinErrorType;
    use embedded_hal::i2c::{ErrorType as I2cErrorType, Error as I2cError, ErrorKind, Operation};
    use std::vec::Vec;
    use std::rc::Rc;
    use std::cell::{Cell, RefCell};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct BusFault;
    impl I2cError for BusFault {
        fn kind(&self) -> ErrorKind { ErrorKind::Other }
    }

    struct FakeI2c {
        regs0: [u8; 0x50],
        pmic_enable: u8,
        pmic_registers: [u8; 17],
        writes: Vec<(u8, u8, u8)>,
        rails_ready: Rc<Cell<bool>>,
        physical_pgood: Rc<Cell<Option<bool>>>,
        pgood_requires_pullup: bool,
        pgood_disconnected: bool,
        pgood_releases_in_sleep: bool,
        standby_reads: Rc<Cell<usize>>,
        factory_vcom1: Rc<Cell<u8>>,
        trace: Option<Rc<RefCell<Vec<&'static str>>>>,
    }
    impl FakeI2c {
        fn fresh() -> Self {
            let mut x = Self {
                regs0: [0; 0x50],
                pmic_enable: 0,
                pmic_registers: [0; 17],
                writes: Vec::new(),
                rails_ready: Rc::new(Cell::new(false)),
                physical_pgood: Rc::new(Cell::new(None)),
                pgood_requires_pullup: false,
                pgood_disconnected: false,
                pgood_releases_in_sleep: false,
                standby_reads: Rc::new(Cell::new(0)),
                factory_vcom1: Rc::new(Cell::new(0xfc)),
                trace: None,
            };
            // All 16 expander pins are inputs at power-on.
            x.regs0[6] = 0xff;
            x.regs0[7] = 0xff;
            x.regs0[2] = 0xff;
            x.regs0[3] = 0xff;
            x.rails_ready.set(true);
            x
        }
    }
    impl I2cErrorType for FakeI2c { type Error = BusFault; }

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    impl I2c for FakeI2c {
        async fn transaction(
            &mut self,
            addr: u8,
            operations: &mut [Operation<'_>],
        ) -> Result<(), BusFault> {
            if addr == 0x48 && self.regs0[2] & !self.regs0[6] & 0x08 == 0 {
                return Err(BusFault);
            }
            let mut register = 0;
            for op in operations {
                match op {
                    Operation::Write(b) => {
                        if let Some((&first, values)) = b.split_first() {
                            register = first;
                            for &v in values {
                                self.writes.push((addr, register, v));
                                if let Some(trace) = &self.trace {
                                    let previous = self.regs0[2];
                                    let event = match (addr, register) {
                                        (0x20, 2) if previous & 1 != 0 && v & 1 == 0 => "oe-low",
                                        (0x20, 2) if previous & 0x20 != 0 && v & 0x20 == 0 => "vcom-low",
                                        (0x20, 2) if previous & 0x10 != 0 && v & 0x10 == 0 => "pwrup-low",
                                        (0x20, 2) if previous & 8 != 0 && v & 8 == 0 => "wakeup-low",
                                        (0x20, 3) if v & 1 == 0 => "clock-gate-off",
                                        (0x20, 6) if v & 7 == 7 => "expander-high-z",
                                        _ => "other-write",
                                    };
                                    trace.borrow_mut().push(event);
                                }
                                if addr == 0x20 && register < 0x50 {
                                    self.regs0[usize::from(register)] = v;
                                    if self.regs0[2] & !self.regs0[6] & 0x08 == 0 {
                                        self.pmic_enable = 0;
                                        self.pmic_registers = [0; 17];
                                    }
                                }
                                if addr == 0x48 {
                                    self.pmic_registers[usize::from(register)] = v;
                                    if register == 0x01 {
                                        self.pmic_enable = v;
                                    }
                                }
                                register += 1;
                            }
                        }
                    }
                    Operation::Read(b) => for byte in b.iter_mut() {
                        *byte = if addr == 0x20 && register == 0x00 {
                            // The board routes physical PMIC PGOOD to P0.7.
                            // Simulate that wire separately from status 0x0F.
                            let powered = self.pmic_enable == 0x20
                                && self.regs0[2] & 0x10 != 0
                                && self.rails_ready.get();
                            let pullup = self.regs0[0x46] & self.regs0[0x48] & 0x80 != 0;
                            let asleep = self.regs0[2] & !self.regs0[6] & 0x08 == 0;
                            let physical = self.physical_pgood.get().unwrap_or(
                                (powered || self.pgood_disconnected || (asleep && self.pgood_releases_in_sleep))
                                    && (!self.pgood_requires_pullup || pullup),
                            );
                            (self.regs0[0] & !0x80) | (self.regs0[2] & !self.regs0[6] & 0x3f)
                                | if physical { 0x80 } else { 0 }
                        } else if addr == 0x20 && register == 0x01 {
                            self.regs0[1] | (self.regs0[3] & !self.regs0[7])
                        } else if addr == 0x20 && register < 0x50 {
                            self.regs0[usize::from(register)]
                        } else if addr == 0x48 && register == 0x0f
                            && self.pmic_enable == 0x20
                            && self.regs0[2] & 0x10 != 0
                            && self.rails_ready.get()
                        {
                            0xfa // The fake supplies all rails when the PMIC is enabled.
                        } else if addr == 0x48 && register == 0x01 {
                            let controls = self.regs0[2] & !self.regs0[6];
                            self.pmic_enable
                                | if controls & 0x10 != 0 { 0x0f } else { 0 }
                                | if controls & 0x20 != 0 { 0x10 } else { 0 }
                        } else if addr == 0x48 && register == 0x10 {
                            self.standby_reads.set(self.standby_reads.get() + 1);
                            0x66
                        } else if addr == 0x48 && register == 0x03 {
                            self.factory_vcom1.get()
                        } else if addr == 0x48 && register < 17 && register != 0x0f {
                            self.pmic_registers[usize::from(register)]
                        } else {
                            0
                        };
                        register += 1;
                    },
                }
            }
            Ok(())
        }
    }

    #[cfg(feature = "blocking")]
    use embedded_hal::delay::DelayNs;
    #[cfg(not(feature = "blocking"))]
    use embedded_hal_async::delay::DelayNs;

    #[derive(Default)]
    struct FakeDelay(u64);

    impl PowerDelay for FakeDelay {
        fn now_us(&self) -> u64 { self.0 / 1000 }
    }
    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    impl DelayNs for FakeDelay {
        async fn delay_ns(&mut self, ns: u32) { self.0 += u64::from(ns); }
    }

    #[derive(Default)]
    struct FakePin {
        writes: Vec<bool>,
        released: bool,
        name: &'static str,
        trace: Option<Rc<RefCell<Vec<&'static str>>>>,
    }
    impl PinErrorType for FakePin {
        type Error = Infallible;
    }
    impl OutputPin for FakePin {
        fn set_low(&mut self) -> Result<(), Infallible> {
            self.writes.push(false);
            if let Some(trace) = &self.trace {
                let event = match self.name {
                    "sph" => "sph-low",
                    "ckv" => "ckv-low",
                    _ => "le-low",
                };
                trace.borrow_mut().push(event);
            }
            Ok(())
        }
        fn set_high(&mut self) -> Result<(), Infallible> {
            self.writes.push(true);
            if let Some(trace) = &self.trace {
                let event = match self.name {
                    "sph" => "sph-high",
                    "ckv" => "ckv-high",
                    _ => "le-high",
                };
                trace.borrow_mut().push(event);
            }
            Ok(())
        }
    }

    impl Inkplate5v2ControlPin for FakePin {
        fn arm_output(&mut self, _high: bool) -> Result<(), Infallible> {
            self.released = false;
            Ok(())
        }
        fn release_output(&mut self) -> Result<(), Infallible> {
            self.released = true;
            if let Some(trace) = &self.trace { trace.borrow_mut().push("control-high-z"); }
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeTx {
        transmissions: usize,
        preparations: usize,
        #[cfg(feature = "inkplate-direct-full-refresh")]
        repeated_frames: usize,
        #[cfg(feature = "inkplate-direct-full-refresh")]
        disable_repeated: bool,
        #[cfg(feature = "inkplate-mono-dry")]
        packed_rows: usize,
        #[cfg(any(feature = "inkplate-direct-image-powered", feature = "inkplate-mono-refresh"))]
        frame_samples: Vec<[u8; INKPLATE5V2_ROW_BYTES]>,
        prepared: bool,
        released: bool,
        fail_send: bool,
        #[cfg(feature = "inkplate-direct-i2s-stop")]
        fail_after: Option<usize>,
        #[cfg(feature = "inkplate-prepared-start")]
        fail_prime: bool,
        fail_quiesce: bool,
        trace: Option<Rc<RefCell<Vec<&'static str>>>>,
    }
    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    impl Inkplate5v2Dma for FakeTx {
        type Error = BusFault;
        fn arm_pins(&mut self) -> Result<(), Self::Error> {
            self.released = false;
            Ok(())
        }
        fn quiesce_pins(&mut self) -> Result<(), Self::Error> {
            self.prepared = false;
            if let Some(trace) = &self.trace { trace.borrow_mut().push("clock-data-low"); }
            if self.fail_quiesce { Err(BusFault) } else { Ok(()) }
        }
        fn release_pins(&mut self) -> Result<(), Self::Error> {
            self.released = true;
            if let Some(trace) = &self.trace { trace.borrow_mut().push("clock-data-high-z"); }
            Ok(())
        }
        fn prepare_vendor_row(&mut self, _: &[u8]) -> Result<(), Self::Error> {
            self.preparations += 1;
            self.prepared = true;
            if let Some(trace) = &self.trace { trace.borrow_mut().push("dma-prepared"); }
            Ok(())
        }
        #[cfg(feature = "inkplate-mono-dry")]
        fn stage_packed_row(&mut self, _row: &PackedMonoRow) -> Result<(), Self::Error> {
            #[cfg(any(feature = "inkplate-direct-image-powered", feature = "inkplate-mono-refresh"))]
            if self.transmissions.is_multiple_of(INKPLATE5V2_ROWS) {
                self.frame_samples.push(*_row.as_bytes());
            }
            self.packed_rows += 1;
            self.prepared = true;
            Ok(())
        }

        async fn send_prepared_row(&mut self) -> Result<(), Self::Error> {
            assert!(self.prepared);
            self.prepared = false;
            if self.fail_send { return Err(BusFault); }
            #[cfg(feature = "inkplate-direct-i2s-stop")]
            if self.fail_after == Some(self.transmissions) {
                return Err(BusFault);
            }
            self.transmissions += 1;
            if let Some(trace) = &self.trace { trace.borrow_mut().push("dma-sent"); }
            Ok(())
        }

        #[cfg(feature = "inkplate-prepared-start")]
        fn send_prepared_with_start<E>(
            &mut self,
            before_start: impl FnOnce() -> Result<(), E>,
            on_dma_eof: Option<impl FnOnce() -> Result<(), E>>,
            on_idle: impl FnOnce(),
        ) -> Result<(), BoardRowStartError<Self::Error, E>> {
            if self.fail_prime {
                return Err(BoardRowStartError::Dma(BusFault));
            }
            before_start().map_err(BoardRowStartError::Control)?;
            self.send_prepared_row().map_err(BoardRowStartError::Dma)?;
            if let Some(callback) = on_dma_eof {
                callback().map_err(BoardRowStartError::Control)?;
                if let Some(trace) = &self.trace { trace.borrow_mut().push("tx-idle"); }
            }
            on_idle();
            Ok(())
        }

        #[cfg(feature = "inkplate-direct-full-refresh")]
        fn try_send_repeated_frame<E>(
            &mut self,
            row: &[u8],
            budget_us: u64,
            mut edge: impl FnMut(RepeatedFrameEdge) -> Result<(), E>,
        ) -> Result<bool, BoardRowStartError<Self::Error, E>> {
            if self.disable_repeated {
                return Ok(false);
            }
            assert!(budget_us > 0 && budget_us <= 100_000);
            self.prepare_vendor_row(row).map_err(BoardRowStartError::Dma)?;
            self.prepared = false;
            for _ in 0..INKPLATE5V2_ROWS {
                edge(RepeatedFrameEdge::Start).map_err(BoardRowStartError::Control)?;
                if self.fail_send || self.fail_after == Some(self.transmissions) {
                    return Err(BoardRowStartError::Dma(BusFault));
                }
                self.transmissions += 1;
                edge(RepeatedFrameEdge::Eof).map_err(BoardRowStartError::Control)?;
                edge(RepeatedFrameEdge::Latch).map_err(BoardRowStartError::Control)?;
            }
            self.repeated_frames += 1;
            Ok(true)
        }
    }

    fn bus_with_i2c(i2c: FakeI2c) -> Inkplate5v2Bus<FakeTx, FakeI2c, FakeDelay, FakePin> {
        Inkplate5v2Bus::new(
            FakeTx::default(),
            Inkplate5v2Power::new(i2c, FakeDelay::default()),
            Inkplate5v2DirectPins {
                le: FakePin::default(),
                ckv: FakePin::default(),
                sph: FakePin::default(),
            },
        )
    }

    fn bus() -> Inkplate5v2Bus<FakeTx, FakeI2c, FakeDelay, FakePin> {
        bus_with_i2c(FakeI2c::fresh())
    }

    // Test-only active path; the production set_power(true) interlock is intact.
    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn enable_simulated(b: &mut Inkplate5v2Bus<FakeTx, FakeI2c, FakeDelay, FakePin>) {
        b.power.enable_logic_supply().await.unwrap();
        b.pins.sph.set_high().unwrap();
        b.power.enable_after_logic().await.unwrap();
    }

    macro_rules! run_both {
        ($name:ident, $body:ident) => {
            #[test]
            fn $name() {
                #[cfg(feature = "blocking")]
                { $body(); }
                #[cfg(not(feature = "blocking"))]
                { pollster::block_on($body()); }
            }
        };
    }

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn read_only_diagnostics_are_non_driving_body() {
        let mut b = bus();
        let p = b.inspect().await.unwrap();
        assert!(!p.clock_enabled());
        let (tx, power, pins) = b.release();
        let (i2c, _) = power.release();
        assert!(i2c.writes.is_empty());
        assert_eq!(tx.transmissions, 0);
        assert!(pins.ckv.writes.is_empty());
        assert!(pins.sph.writes.is_empty());
        assert!(pins.le.writes.is_empty());
    }
    run_both!(read_only_diagnostics_are_non_driving, read_only_diagnostics_are_non_driving_body);

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn unsafe_entry_must_not_touch_any_output_body() {
        let fake = FakeI2c::fresh();
        // P0.7 high means the e-paper rails may still be energized.
        // Model a physical input, not the PCAL input register's stale
        // snapshot, to keep the mock faithful to the live pin override.
        fake.physical_pgood.set(Some(true));
        let mut b = bus_with_i2c(fake);
        let result = b.prepare_low_voltage().await;
        assert!(matches!(
            result,
            Err(Inkplate5v2BusError::Power(PowerError::PhysicalPowerGoodAlreadyHigh))
        ));
        let off = b.set_power(false).await;
        assert!(matches!(off, Err(Inkplate5v2BusError::Faulted)));
        let (tx, power, pins) = b.release();
        let (i2c, _) = power.release();
        assert!(i2c.writes.is_empty(), "No PCAL or PMIC writes on unsafe entry");
        assert!(pins.ckv.writes.is_empty());
        assert!(pins.sph.writes.is_empty());
        assert!(pins.le.writes.is_empty());
        assert_eq!(tx.transmissions, 0);
    }
    run_both!(unsafe_entry_must_not_touch_any_output, unsafe_entry_must_not_touch_any_output_body);

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn hardware_refresh_is_locked_even_after_preparation_body() {
        let mut b = bus();
        b.prepare_low_voltage().await.unwrap();
        assert!(b.inspect().await.unwrap().clock_enabled());
        let attempt = b.set_power(true).await;
        assert!(matches!(attempt, Err(Inkplate5v2BusError::HardwareNotValidated)));
        let attempt = b.start_frame().await;
        assert!(matches!(attempt, Err(Inkplate5v2BusError::NotPowered)));
        let (tx, power, pins) = b.release();
        let (i2c, _) = power.release();
        assert_eq!(tx.transmissions, 0);
        assert_eq!(pins.ckv.writes, &[false]);
        assert_eq!(pins.sph.writes, &[false]);
        assert_eq!(pins.le.writes, &[false]);
        assert!(!i2c.writes.iter().any(|&(addr, reg, value)|
            addr == 0x48 && reg == 0x01 && value == 0x20
        ));
        assert_eq!(i2c.regs0[2] & 0x3f, 0);
        assert_eq!(i2c.regs0[6] & 0x3f, 0);
        assert_eq!(i2c.regs0[3] & 0x01, 1);
        assert_eq!(i2c.regs0[7] & 0x01, 0);
    }
    run_both!(hardware_refresh_is_locked_even_after_preparation, hardware_refresh_is_locked_even_after_preparation_body);

    #[cfg(feature = "inkplate-bias-diagnostic")]
    #[test]
    fn bias_check_keeps_oe_and_i2s_off_and_releases_pins() {
        let mut i2c = FakeI2c::fresh();
        i2c.pgood_requires_pullup = true;
        i2c.pgood_releases_in_sleep = true;
        i2c.regs0[0x46] = 0x40;
        i2c.regs0[0x48] = 0x40;
        let mut bus = bus_with_i2c(i2c);
        let check = bus.check_panel_bias();
        let ready = check.ramp.unwrap();
        assert_eq!(ready.power_good, 0xfa);
        assert!(ready.expander.pgood_pin_high());
        assert_eq!(ready.expander.output_port0 & 1, 0);
        check.shutdown.unwrap();
        assert!(bus.power().pmic_fault_snapshot().awake_off_verified);

        let released = bus.inspect().unwrap();
        assert!(!released.pgood_pin_high());
        assert!(!released.clock_enabled());
        assert_eq!(bus.tx.transmissions, 0);
        assert_eq!(bus.tx.preparations, 0);
        assert!(bus.tx.released);
        assert!(matches!(bus.set_power(true), Err(Inkplate5v2BusError::HardwareNotValidated)));
        assert!(matches!(bus.check_panel_bias().ramp, Err(Inkplate5v2BusError::Faulted)));

        let (_, power, _) = bus.release();
        let (i2c, _) = power.release();
        assert!(i2c.writes.contains(&(0x20, 0x46, 0xc0)));
        assert!(i2c.writes.contains(&(0x20, 0x48, 0xc0)));
        assert_eq!(i2c.regs0[0x46], 0x40);
        assert_eq!(i2c.regs0[0x48], 0x40);
        let logic_off = i2c.writes.iter().rposition(|&write| write == (0x48, 0x01, 0)).unwrap();
        let pull_restored = i2c.writes.iter().rposition(|&write| write == (0x20, 0x46, 0x40)).unwrap();
        assert!(logic_off < pull_restored);
        let control_writes = i2c.writes.iter()
            .filter(|&&(address, register, _)| (address, register) == (0x20, 2));
        for &(_, _, value) in control_writes {
            assert_eq!(value & 1, 0, "OE must remain inactive");
        }
    }

    #[cfg(feature = "inkplate-bias-diagnostic")]
    #[test]
    fn bias_timeout_requests_shutdown_without_retry() {
        let i2c = FakeI2c::fresh();
        i2c.rails_ready.set(false);
        let mut bus = bus_with_i2c(i2c);
        let check = bus.check_panel_bias();
        assert!(matches!(
            check.ramp,
            Err(Inkplate5v2BusError::Power(PowerError::PowerGoodTimeout(0)))
        ));
        check.shutdown.unwrap();
        assert!(bus.tx.released);
        let released = bus.inspect().unwrap();
        assert!(!released.clock_enabled());
        assert!(!released.pgood_pin_high());
        let evidence = bus.power().pmic_fault_snapshot().ramp.unwrap();
        assert_eq!(evidence.last_pg, Some(0));
        assert_eq!(evidence.first_all_good_us, None);
        assert!(matches!(bus.check_panel_bias().ramp, Err(Inkplate5v2BusError::Faulted)));
        let (_, power, _) = bus.release();
        let (i2c, _) = power.release();
        assert_eq!(i2c.regs0[2] & 0x3f, 0);
        assert_eq!(i2c.pmic_enable, 0);
    }

    #[cfg(feature = "inkplate-bias-diagnostic")]
    #[test]
    fn bias_check_rejects_an_open_power_good_line_before_pwrup() {
        let mut i2c = FakeI2c::fresh();
        i2c.pgood_requires_pullup = true;
        i2c.pgood_disconnected = true;
        let mut bus = bus_with_i2c(i2c);
        let check = bus.check_panel_bias();
        assert!(matches!(
            check.ramp,
            Err(Inkplate5v2BusError::Power(PowerError::PanelControlLost))
        ));
        assert!(check.shutdown.is_err());
        let (_, power, _) = bus.release();
        let (i2c, _) = power.release();
        assert!(!i2c.writes.iter().any(|&(address, register, value)|
            address == 0x20 && register == 2 && value & 0x30 != 0
        ));
    }

    #[cfg(feature = "inkplate-row-diagnostic")]
    #[test]
    fn board_row_keeps_bias_off_and_cleans_up_after_success_or_dma_failure() {
        for fail_send in [false, true] {
            let mut bus = bus();
            bus.tx.fail_send = fail_send;
            let data = [0; INKPLATE5V2_ROW_BYTES];
            let result = bus.check_board_row(&data);
            if fail_send {
                assert!(matches!(result, Err(Inkplate5v2BusError::Dma(BusFault))));
            } else {
                result.unwrap();
                assert_eq!(bus.tx.transmissions, 1);
            }
            assert!(matches!(bus.check_board_row(&data), Err(Inkplate5v2BusError::Faulted)));
            let snapshot = bus.inspect().unwrap();
            assert!(!snapshot.clock_enabled());
            assert!(!snapshot.pgood_pin_high());
            let (tx, power, pins) = bus.release();
            assert!(tx.released && pins.le.released && pins.ckv.released && pins.sph.released);
            let (i2c, _) = power.release();
            assert_eq!(i2c.pmic_enable, 0);
            let enable_writes: Vec<_> = i2c.writes.iter()
                .filter_map(|&(address, reg, value)| ((address, reg) == (0x48, 1)).then_some(value))
                .collect();
            assert_eq!(enable_writes, [0x20, 0]);
            assert!(i2c.writes.iter().all(|&(address, reg, value)|
                (address, reg) != (0x20, 2) || value & 0x37 == 0
            ));
        }
    }

    #[cfg(feature = "inkplate-direct-i2s-stop")]
    #[test]
    fn repeated_logic_rows_reuse_dma_and_shutdown_on_mid_run_failure() {
        for fail_after in [None, Some(7)] {
            let mut bus = bus().with_eof_source_start();
            bus.tx.fail_after = fail_after;
            let data = [[0; INKPLATE5V2_ROW_BYTES]; 4];
            let mut captured = 0;
            let result = bus.check_board_rows_captured(&data, |index| {
                assert_eq!(index, captured);
                captured += 1;
            });
            assert_eq!(captured, fail_after.unwrap_or(32));
            assert_eq!(bus.tx.transmissions, captured);
            if fail_after.is_some() {
                assert!(matches!(result, Err(Inkplate5v2BusError::Dma(BusFault))));
            } else {
                assert!(result.is_ok());
            }
            assert!(matches!(bus.check_board_row(&data[0]), Err(Inkplate5v2BusError::Faulted)));
            let snapshot = bus.inspect().unwrap();
            assert!(!snapshot.clock_enabled() && !snapshot.pgood_pin_high());
            let (tx, power, pins) = bus.release();
            assert!(tx.released && pins.le.released && pins.ckv.released && pins.sph.released);
            let (i2c, _) = power.release();
            assert_eq!(i2c.pmic_enable, 0);
            let enable_writes: Vec<_> = i2c.writes.iter()
                .filter_map(|&(address, reg, value)| ((address, reg) == (0x48, 1)).then_some(value))
                .collect();
            assert_eq!(enable_writes, [0x20, 0]);
        }
    }

    #[cfg(feature = "inkplate-direct-i2s-stop")]
    #[test]
    fn direct_logic_frame_has_exact_row_count_and_never_requests_bias() {
        for fail_after in [None, Some(357)] {
            let mut bus = bus().with_eof_source_start();
            bus.tx.fail_after = fail_after;
            let data = [[0; INKPLATE5V2_ROW_BYTES]; 4];
            let mut captured = 0;
            let result = bus.check_board_frame_captured(&data, |index| {
                assert_eq!(index, captured);
                captured += 1;
            });
            assert_eq!(captured, fail_after.unwrap_or(INKPLATE5V2_ROWS));
            assert_eq!(bus.tx.transmissions, captured);
            if fail_after.is_some() {
                assert!(matches!(result, Err(Inkplate5v2BusError::Dma(BusFault))));
            } else {
                assert!(result.is_ok());
            }
            assert!(matches!(bus.check_board_row(&data[0]), Err(Inkplate5v2BusError::Faulted)));
            let snapshot = bus.inspect().unwrap();
            assert!(!snapshot.clock_enabled() && !snapshot.pgood_pin_high());
            let (tx, power, pins) = bus.release();
            assert!(tx.released && pins.le.released && pins.ckv.released && pins.sph.released);
            let (i2c, _) = power.release();
            assert_eq!(i2c.pmic_enable, 0);
            let mut spv_high = false;
            for &(address, register, value) in &i2c.writes {
                if (address, register) == (0x20, 2) {
                    assert_eq!(value & 0x33, 0, "OE, GMOD, PWRUP and VCOM stay low");
                    spv_high |= value & 4 != 0;
                }
                if (address, register) == (0x48, 1) {
                    assert!(matches!(value, 0 | 0x20));
                }
            }
            assert!(spv_high, "vertical scan start was exercised");
        }
    }

    #[cfg(feature = "inkplate-prepared-start")]
    #[test]
    fn failed_priming_never_clocks_the_row_and_releases_the_board() {
        let mut bus = bus();
        bus.tx.fail_prime = true;
        let result = bus.check_board_row(&[0; INKPLATE5V2_ROW_BYTES]);
        assert!(matches!(result, Err(Inkplate5v2BusError::Dma(BusFault))));
        assert_eq!(bus.tx.transmissions, 0);
        assert!(bus.pins.ckv.writes.iter().all(|&high| !high));
        assert!(bus.pins.le.writes.iter().all(|&high| !high));
        let snapshot = bus.inspect().unwrap();
        assert!(!snapshot.clock_enabled());
        assert!(!snapshot.pgood_pin_high());
        let (tx, power, pins) = bus.release();
        assert!(tx.released && pins.ckv.released && pins.sph.released && pins.le.released);
        let (i2c, _) = power.release();
        assert_eq!(i2c.pmic_enable, 0);
    }

    #[cfg(feature = "inkplate-mono-dry")]
    #[test]
    fn mono_dry_runs_every_pass_and_leaves_bias_off() {
        let mut bus = bus();
        let result = bus.check_mono_dry().unwrap();
        assert_eq!(result.passes, 53);
        assert_eq!(result.row_timing.rows, 53 * INKPLATE5V2_ROWS);
        let (tx, power, _) = bus.release();
        assert_eq!(tx.transmissions, 53 * INKPLATE5V2_ROWS);
        assert_eq!(tx.packed_rows, tx.transmissions);
        assert_eq!(tx.preparations, 0);
        let (i2c, _) = power.release();
        for &(address, register, value) in &i2c.writes {
            if (address, register) == (0x20, 2) {
                assert_eq!(value & 0x33, 0, "OE, GMOD, PWRUP and VCOM stay low");
            }
            if (address, register) == (0x48, 1) {
                assert!(matches!(value, 0 | 0x20));
            }
        }
    }

    #[cfg(feature = "inkplate-direct-clear-dry")]
    #[test]
    fn direct_clear_dry_matches_clear_frame_count_and_fails_closed() {
        for fail_after in [None, Some(720), Some(35_279)] {
            let mut bus = bus().with_eof_source_start();
            bus.tx.fail_after = fail_after;
            let result = bus.check_direct_clear_dry();
            assert_eq!(bus.tx.transmissions, fail_after.unwrap_or(49 * INKPLATE5V2_ROWS));
            if fail_after.is_some() {
                assert!(matches!(result, Err(Inkplate5v2BusError::Dma(BusFault))));
            } else {
                let timing = result.unwrap();
                assert_eq!(timing.passes, 49);
                assert_eq!(timing.row_timing.rows, 0);
            }
            assert!(matches!(bus.check_direct_clear_dry(), Err(Inkplate5v2BusError::Faulted)));
            let snapshot = bus.inspect().unwrap();
            assert!(!snapshot.clock_enabled() && !snapshot.pgood_pin_high());
            let (tx, power, pins) = bus.release();
            assert!(tx.released && pins.ckv.released && pins.sph.released && pins.le.released);
            let (i2c, _) = power.release();
            assert_eq!(i2c.pmic_enable, 0);
            for &(address, register, value) in &i2c.writes {
                if (address, register) == (0x20, 2) {
                    assert_eq!(value & 0x33, 0);
                }
                if (address, register) == (0x48, 1) {
                    assert!(matches!(value, 0 | 0x20));
                }
            }
        }
    }

    #[cfg(feature = "inkplate-direct-clear-dry")]
    #[test]
    fn direct_clear_profile_samples_every_row_and_never_requests_bias() {
        let mut bus = bus();
        let timing = bus.check_direct_clear_profile().unwrap();
        assert_eq!(timing.passes, 49);
        assert_eq!(timing.row_timing.rows, 49 * INKPLATE5V2_ROWS);
        assert_eq!(bus.tx.transmissions, timing.row_timing.rows);
        assert!(bus.tx.released);
        assert!(matches!(bus.check_direct_clear_profile(), Err(Inkplate5v2BusError::Faulted)));
        let (_, power, _) = bus.release();
        let (i2c, _) = power.release();
        assert_eq!(i2c.pmic_enable, 0);
        for &(address, register, value) in &i2c.writes {
            if (address, register) == (0x20, 2) {
                assert_eq!(value & 0x33, 0);
            }
            if (address, register) == (0x48, 1) {
                assert!(matches!(value, 0 | 0x20));
            }
        }
    }

    #[cfg(feature = "inkplate-direct-image-powered")]
    #[test]
    fn direct_grayscale_images_complete_all_phases_and_fail_closed() {
        for (christmas, fail_after) in [(false, None), (true, None), (false, Some(48 * INKPLATE5V2_ROWS + 1))] {
            let mut bus = bus();
            bus.tx.fail_after = fail_after;
            assert!(matches!(bus.set_power(true), Err(Inkplate5v2BusError::HardwareNotValidated)));
            let check = bus.check_direct_grayscale_powered(christmas);
            check.shutdown.unwrap();
            assert_eq!(bus.tx.transmissions, fail_after.unwrap_or(58 * INKPLATE5V2_ROWS));
            if fail_after.is_some() {
                assert!(matches!(check.scan, Err(Inkplate5v2BusError::Dma(BusFault))));
            } else {
                let timing = check.scan.unwrap();
                assert_eq!(timing.passes, 58);
                assert_eq!(timing.row_timing.rows, 0);
            }
            assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
            assert!(matches!(bus.check_direct_clear_powered().scan, Err(Inkplate5v2BusError::Faulted)));
            let snapshot = bus.inspect().unwrap();
            assert!(!snapshot.clock_enabled() && !snapshot.pgood_pin_high());
            let (tx, power, pins) = bus.release();
            assert!(tx.released && pins.ckv.released && pins.sph.released && pins.le.released);
            let (i2c, _) = power.release();
            assert_eq!(i2c.pmic_enable, 0);
            assert_eq!(i2c.regs0[2] & 0x3f, 0);
        }
    }

    #[cfg(feature = "inkplate-direct-image-powered")]
    #[test]
    fn direct_uniform_bands_complete_58_frames_and_release_power() {
        use epdpi::{Ed052tc4, EpdPanel};
        // Check the actual DMA-bound row sampled at the beginning of every
        // frame, not just the generator or the count of accepted rows.
        for mode in 0..4 {
            let mut bus = bus();
            let check = match mode {
                0 => bus.check_direct_bands_powered(),
                1 => bus.check_direct_bands_paced(),
                2 => bus.check_direct_bands_bitmap(),
                _ => bus.check_direct_bands_bitmap_clean(),
            };
            check.shutdown.unwrap();
            let timing = check.scan.unwrap();
            assert_eq!(timing.passes, 58);
            assert_eq!(timing.bitmap_clean_frames, if mode == 3 { 23 } else { 0 });
            assert_eq!(timing.row_timing.rows, 0);
            assert_eq!(bus.tx.transmissions, 58 * INKPLATE5V2_ROWS);
            assert_eq!(bus.tx.frame_samples.len(), 58);
            let mut frame = 0;
            for &(code, repeat) in Ed052tc4::CLEAR_SEQUENCE {
                for _ in 0..repeat {
                    assert_eq!(&bus.tx.frame_samples[frame][..320], &[code as u8 * 0x55; 320]);
                    frame += 1;
                }
            }
            assert_eq!(frame, 48);
            for phase in 0..9 {
                let row = &bus.tx.frame_samples[48 + phase];
                // Eight 40-byte uniform bands, reversed by board packing.
                // A uniform byte is invariant under the within-word swap.
                for (band, bytes) in row[..320].chunks_exact(40).enumerate() {
                    let shade = 7 - band;
                    let code = Ed052tc4::WAVEFORM_LUT[shade * 2 * 9 + phase];
                    assert_eq!(bytes, &[code * 0x55; 40]);
                }
                assert_eq!(&row[320..], &[0; 16]);
            }
            assert_eq!(&bus.tx.frame_samples[57][..320], &[0xff; 320]);
            assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
            assert!(bus.tx.released);
            assert!(matches!(bus.check_direct_bands_powered().scan, Err(Inkplate5v2BusError::Faulted)));
            let (_, power, _) = bus.release();
            let (i2c, _) = power.release();
            assert_eq!(i2c.pmic_enable, 0);
        }

        let mut bus = bus();
        let check = bus.check_direct_mono_bands();
        check.shutdown.unwrap();
        assert_eq!(check.scan.unwrap().passes, 53);
        assert_eq!(bus.tx.transmissions, 53 * INKPLATE5V2_ROWS);
        for (frame, white) in [(48, 0xff), (49, 0xff), (50, 0xff), (51, 0xaa)] {
            for (band, bytes) in bus.tx.frame_samples[frame][..320].chunks_exact(40).enumerate() {
                assert_eq!(bytes, &[if band % 2 == 0 { white } else { 0x55 }; 40]);
            }
        }
        assert_eq!(&bus.tx.frame_samples[52][..320], &[0; 320]);
        assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
        assert!(bus.tx.released);
    }

    #[cfg(feature = "inkplate-direct-clear-powered")]
    #[test]
    fn direct_powered_clear_is_one_shot_and_shuts_down_even_on_dma_failure() {
        for fail_after in [None, Some(0), Some(720), Some(35_279)] {
            let mut i2c = FakeI2c::fresh();
            i2c.pgood_requires_pullup = true;
            i2c.pgood_releases_in_sleep = true;
            let mut bus = bus_with_i2c(i2c);
            assert!(matches!(bus.set_power(true), Err(Inkplate5v2BusError::HardwareNotValidated)));
            bus.tx.fail_after = fail_after;
            let check = bus.check_direct_clear_powered();
            check.shutdown.unwrap();
            assert_eq!(bus.tx.transmissions, fail_after.unwrap_or(49 * INKPLATE5V2_ROWS));
            if fail_after.is_some() {
                assert!(matches!(check.scan, Err(Inkplate5v2BusError::Dma(BusFault))));
            } else {
                let timing = check.scan.unwrap();
                assert_eq!(timing.passes, 49);
                assert_eq!(timing.row_timing.rows, 0);
            }
            assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
            assert!(matches!(bus.check_direct_clear_powered().scan, Err(Inkplate5v2BusError::Faulted)));
            let snapshot = bus.inspect().unwrap();
            assert!(!snapshot.clock_enabled() && !snapshot.pgood_pin_high());
            let (tx, power, pins) = bus.release();
            assert!(tx.released && pins.ckv.released && pins.sph.released && pins.le.released);
            let (i2c, _) = power.release();
            assert!(i2c.writes.iter().any(|&(address, reg, value)|
                (address, reg) == (0x20, 2) && value & 0x31 == 0x31
            ));
            assert_eq!(i2c.pmic_enable, 0);
            assert_eq!(i2c.regs0[0x46] & 0x80, 0);
            assert_eq!(i2c.regs0[2] & 0x3f, 0);
            assert_eq!(i2c.regs0[3] & 1, 0);
        }
    }

    #[cfg(feature = "inkplate-direct-clear-powered")]
    #[test]
    fn direct_powered_clear_never_scans_or_asserts_oe_without_pgood() {
        let i2c = FakeI2c::fresh();
        i2c.rails_ready.set(false);
        let mut bus = bus_with_i2c(i2c);
        let check = bus.check_direct_clear_powered();
        assert!(matches!(check.scan, Err(Inkplate5v2BusError::Power(PowerError::PowerGoodTimeout(0)))));
        check.shutdown.unwrap();
        assert_eq!(bus.tx.transmissions, 0);
        assert!(bus.tx.released);
        let (_, power, _) = bus.release();
        let (i2c, _) = power.release();
        assert!(i2c.writes.iter().all(|&(address, reg, value)|
            (address, reg) != (0x20, 2) || value & 1 == 0
        ));
        assert_eq!(i2c.pmic_enable, 0);
    }

    #[cfg(feature = "inkplate-full-refresh")]
    #[test]
    fn epdpi_quality_refresh_runs_complete_frames_twice_and_releases_the_panel() {
        use epdpi::{Ed052tc4, EpdDisplayBuilder, EpdFrameBuffer, EpdPanel, RefreshMode};
        let mut i2c = FakeI2c::fresh();
        i2c.pgood_requires_pullup = true;
        i2c.pgood_releases_in_sleep = true;
        let bus = bus_with_i2c(i2c).with_full_refresh();
        #[cfg(feature = "inkplate-direct-full-refresh")]
        assert!(bus.release_sph_on_eof);
        let mut current = std::vec![0; Ed052tc4::FB_BYTES];
        let mut previous = std::vec![0; Ed052tc4::FB_BYTES];
        let mut line = [0; INKPLATE5V2_ROW_BYTES];
        let mut fb = EpdFrameBuffer::<Ed052tc4>::new(&mut current).unwrap();
        let mut display = EpdDisplayBuilder::<Ed052tc4>::new()
            .build(bus, &mut previous, &mut line).unwrap();
        for shade in [2, 12] {
            fb.fill(shade);
            display.refresh(&fb, RefreshMode::Quality16).unwrap();
        }
        let mut bus = display.release();
        assert_eq!(previous, fb.as_bytes());
        assert_eq!(bus.tx.transmissions, 2 * 58 * INKPLATE5V2_ROWS);
        #[cfg(feature = "inkplate-direct-full-refresh")]
        {
            assert_eq!(bus.tx.repeated_frames, 2 * 49);
            assert_eq!(bus.tx.preparations, 2 * (49 + 9 * INKPLATE5V2_ROWS));
        }
        let timing = bus.full_refresh_timing();
        assert_eq!(timing.frames, 58);
        assert!(timing.max_frame_us >= timing.min_frame_us);
        assert!(timing.scan_us >= timing.max_frame_us);
        #[cfg(feature = "inkplate-mono-dry")]
        assert_eq!(bus.mono_row_timing.rows, 0);
        assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
        let snapshot = bus.inspect().unwrap();
        assert!(!snapshot.pgood_pin_high());
        assert!(!snapshot.clock_enabled());
        let (tx, power, pins) = bus.release();
        assert!(tx.released && pins.ckv.released && pins.sph.released && pins.le.released);
        let (i2c, _) = power.release();
        assert_eq!(i2c.pmic_enable, 0);
        assert_eq!(i2c.regs0[0x46] & 0x80, 0);
    }

    #[cfg(feature = "inkplate-direct-full-refresh")]
    #[test]
    fn repeated_frame_fallback_and_mid_frame_failure() {
        let mut bus = bus().with_full_refresh();
        bus.tx.disable_repeated = true;
        bus.set_power(true).unwrap();
        bus.write_repeated_frame(&[0xAA; INKPLATE5V2_ROW_BYTES], INKPLATE5V2_ROWS).unwrap();
        assert_eq!(bus.tx.transmissions, INKPLATE5V2_ROWS);
        assert_eq!(bus.tx.preparations, INKPLATE5V2_ROWS);
        assert_eq!(bus.full_refresh_timing().frames, 1);
        bus.set_power(false).unwrap();

        let mut bus = bus_with_i2c(FakeI2c::fresh()).with_full_refresh();
        bus.tx.fail_after = Some(357);
        bus.set_power(true).unwrap();
        let result = bus.write_repeated_frame(&[0xAA; INKPLATE5V2_ROW_BYTES], INKPLATE5V2_ROWS);
        assert!(matches!(result, Err(Inkplate5v2BusError::Dma(BusFault))));
        assert_eq!(bus.tx.transmissions, 357);
        assert_eq!(bus.full_refresh_timing().frames, 0);
        assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
        assert!(bus.tx.released);
        assert!(matches!(bus.set_power(true), Err(Inkplate5v2BusError::Faulted)));
    }

    #[cfg(feature = "inkplate-direct-full-refresh")]
    #[test]
    fn repeated_frame_rejects_bad_geometry_before_transmitting() {
        for (len, rows) in [(335, INKPLATE5V2_ROWS), (336, INKPLATE5V2_ROWS - 1)] {
            let mut bus = bus().with_full_refresh();
            bus.set_power(true).unwrap();
            let result = bus.write_repeated_frame(&[0; INKPLATE5V2_ROW_BYTES][..len], rows);
            assert!(result.is_err());
            assert_eq!(bus.tx.transmissions, 0);
            assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
            assert!(bus.tx.released);
        }
    }

    #[cfg(feature = "inkplate-full-refresh")]
    #[test]
    fn full_refresh_deadline_turns_power_off_and_latches_fault() {
        let mut bus = bus().with_full_refresh();
        bus.set_power(true).unwrap();
        bus.start_frame().unwrap();
        bus.scan_deadline_us = Some(bus.power.now_us());

        let result = bus.write_scanline(&[0; INKPLATE5V2_ROW_BYTES]);
        assert!(matches!(result, Err(Inkplate5v2BusError::ScanTimedOut)));
        assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
        assert!(bus.tx.released);
        assert!(matches!(bus.set_power(true), Err(Inkplate5v2BusError::Faulted)));
        let (_, power, _) = bus.release();
        let (i2c, _) = power.release();
        assert_eq!(i2c.pmic_enable, 0);
    }

    #[cfg(feature = "inkplate-mono-refresh")]
    #[test]
    fn patched_hal_bands_use_same_waveform_and_shutdown_without_profiling() {
        use epdpi::{Ed052tc4, EpdPanel};
        for grayscale in [false, true] {
            let mut bus = bus();
            let check = bus.check_hal_bands(grayscale);
            check.shutdown.unwrap();
            let timing = check.scan.unwrap();
            let frames = if grayscale { 58 } else { 53 };
            assert_eq!(timing.passes, frames);
            assert_eq!(timing.row_timing.rows, 0);
            assert_eq!(bus.tx.transmissions, frames * INKPLATE5V2_ROWS);
            assert_eq!(bus.tx.frame_samples.len(), frames);
            let mut frame = 0;
            for &(code, repeat) in Ed052tc4::CLEAR_SEQUENCE {
                for _ in 0..repeat {
                    assert_eq!(&bus.tx.frame_samples[frame][..320], &[code as u8 * 0x55; 320]);
                    frame += 1;
                }
            }
            assert_eq!(frame, 48);
            if grayscale {
                for phase in 0..9 {
                    for (band, bytes) in bus.tx.frame_samples[48 + phase][..320].chunks_exact(40).enumerate() {
                        assert_eq!(bytes, &[Ed052tc4::WAVEFORM_LUT[(7 - band) * 2 * 9 + phase] * 0x55; 40]);
                    }
                }
                assert_eq!(&bus.tx.frame_samples[57][..320], &[0xff; 320]);
            } else {
                for (frame, white) in [(48, 0xff), (49, 0xff), (50, 0xff), (51, 0xaa)] {
                    for (band, bytes) in bus.tx.frame_samples[frame][..320].chunks_exact(40).enumerate() {
                        assert_eq!(bytes, &[if band % 2 == 0 { white } else { 0x55 }; 40]);
                    }
                }
                assert_eq!(&bus.tx.frame_samples[52][..320], &[0; 320]);
            }
            assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
            assert!(bus.tx.released);
            assert!(matches!(bus.check_hal_bands(grayscale).scan, Err(Inkplate5v2BusError::Faulted)));
            let (_, power, _) = bus.release();
            let (i2c, _) = power.release();
            assert_eq!(i2c.pmic_enable, 0);
        }
    }

    #[cfg(feature = "inkplate-mono-refresh")]
    #[test]
    fn armed_mono_refresh_is_one_shot_and_releases_the_panel() {
        let mut i2c = FakeI2c::fresh();
        i2c.pgood_requires_pullup = true;
        i2c.pgood_releases_in_sleep = true;
        let mut bus = bus_with_i2c(i2c);
        assert!(matches!(bus.set_power(true), Err(Inkplate5v2BusError::HardwareNotValidated)));
        let check = bus.check_mono_refresh();
        let timing = check.scan.unwrap();
        check.shutdown.unwrap();
        assert_eq!(timing.passes, 53);
        assert_eq!(timing.row_timing.rows, 53 * INKPLATE5V2_ROWS);
        assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
        assert!(matches!(bus.check_mono_refresh().scan, Err(Inkplate5v2BusError::Faulted)));

        let (tx, power, pins) = bus.release();
        assert!(tx.released && pins.ckv.released && pins.sph.released && pins.le.released);
        let (i2c, _) = power.release();
        assert!(i2c.writes.iter().any(|&(address, reg, value)|
            (address, reg) == (0x20, 2) && value & 0x31 == 0x31
        ));
        assert_eq!(i2c.pmic_enable, 0);
        assert_eq!(i2c.regs0[0x46] & 0x80, 0);
        assert_eq!(i2c.regs0[2] & 0x3f, 0);
        assert_eq!(i2c.regs0[3] & 1, 0);
    }

    #[cfg(feature = "inkplate-mono-refresh")]
    #[test]
    fn both_new_images_complete_the_powered_waveform() {
        for pattern in [MonoPattern::InvertedCheckerboard, MonoPattern::Departures] {
            let mut bus = bus();
            let check = bus.check_mono_pattern(pattern);
            check.shutdown.unwrap();
            let timing = check.scan.unwrap();
            assert_eq!(timing.passes, 53);
            assert_eq!(timing.row_timing.rows, 53 * INKPLATE5V2_ROWS);
            assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
        }
    }

    #[cfg(feature = "inkplate-mono-refresh")]
    #[test]
    fn grayscale_refresh_completes_every_pass_and_shuts_down() {
        for pattern in [MonoPattern::Grayscale, MonoPattern::Christmas] {
            let mut bus = bus();
            let check = bus.check_mono_pattern(pattern);
            check.shutdown.unwrap();
            let timing = check.scan.unwrap();
            assert_eq!(timing.passes, 58);
            assert_eq!(timing.row_timing.rows, 58 * INKPLATE5V2_ROWS);
            assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
            assert!(bus.tx.released);
        }
    }

    #[cfg(feature = "inkplate-mono-refresh")]
    #[test]
    fn armed_mono_refresh_contains_a_dma_failure() {
        let mut bus = bus();
        bus.tx.fail_send = true;
        let check = bus.check_mono_refresh();
        assert!(matches!(check.scan, Err(Inkplate5v2BusError::Dma(BusFault))));
        check.shutdown.unwrap();
        assert!(bus.power().pmic_fault_snapshot().awake_off_verified);
        assert!(bus.tx.released);
        assert_eq!(bus.tx.transmissions, 0);
        let (_, power, _) = bus.release();
        let (i2c, _) = power.release();
        assert_eq!(i2c.pmic_enable, 0);
        assert_eq!(i2c.regs0[2] & 0x3f, 0);
        assert_eq!(i2c.regs0[3] & 1, 0);
    }

    #[cfg(feature = "inkplate-mono-refresh")]
    #[test]
    fn armed_mono_refresh_never_asserts_oe_without_pgood() {
        let i2c = FakeI2c::fresh();
        i2c.rails_ready.set(false);
        let mut bus = bus_with_i2c(i2c);
        let check = bus.check_mono_refresh();
        assert!(matches!(
            check.scan,
            Err(Inkplate5v2BusError::Power(PowerError::PowerGoodTimeout(0)))
        ));
        check.shutdown.unwrap();
        assert_eq!(bus.tx.transmissions, 0);
        let (_, power, _) = bus.release();
        let (i2c, _) = power.release();
        assert!(i2c.writes.iter().all(|&(address, reg, value)|
            (address, reg) != (0x20, 2) || value & 1 == 0
        ));
        assert_eq!(i2c.pmic_enable, 0);
    }

    // Exercise the internal sequencing helper in isolation, with a fake DMA
    // sink and GPIO recorder. This does NOT bypass the public HV lock.
    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn packs_before_sph_then_waits_for_dma_before_latch_body() {
        let trace = Rc::new(RefCell::new(Vec::new()));
        let mut b = bus();
        b.tx.trace = Some(trace.clone());
        b.pins.sph.name = "sph";
        b.pins.ckv.name = "ckv";
        b.pins.le.name = "le";
        b.pins.sph.trace = Some(trace.clone());
        b.pins.ckv.trace = Some(trace.clone());
        b.pins.le.trace = Some(trace.clone());

        // The helper is private and the public bus continues to reject
        // power-on. Setting this test-only frame flag does not affect PMIC.
        b.frame_open = true;
        b.write_row_inner(&[0u8; INKPLATE5V2_ROW_BYTES]).await.unwrap();
        b.next_row_inner().await.unwrap();
        assert_eq!(*trace.borrow(), [
            "dma-prepared", "sph-low", "ckv-high", "dma-sent",
            "sph-high", "ckv-low", "le-high", "le-low",
        ]);
        assert_eq!(b.tx.preparations, 1);
        assert_eq!(b.tx.transmissions, 1);
        assert_eq!(b.power.state(), PowerState::Uninitialized);

        #[cfg(feature = "inkplate-full-refresh")]
        {
            let mut b = b.with_eof_source_start();
            trace.borrow_mut().clear();
            b.write_row_inner(&[0u8; INKPLATE5V2_ROW_BYTES]).await.unwrap();
            b.next_row_inner().await.unwrap();
            assert_eq!(*trace.borrow(), [
                "dma-prepared", "sph-low", "ckv-high", "dma-sent", "sph-high",
                "tx-idle", "sph-high", "ckv-low", "le-high", "le-low",
            ]);
        }
    }
    run_both!(packs_before_sph_then_waits_for_dma_before_latch, packs_before_sph_then_waits_for_dma_before_latch_body);


    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn normal_power_off_preserves_bus_and_allows_repeated_updates_body() {
        let mut b = bus();
        b.prepare_low_voltage().await.unwrap();
        for cycle in 0..2 {
            if cycle != 0 {
                b.prepare_low_voltage().await.unwrap();
            }
            // Exercise the existing crate-private power controller to simulate
            // a fully powered state. The public HV interlock stays locked.
            enable_simulated(&mut b).await;
            assert_eq!(b.power.state(), PowerState::On);
            b.set_power(false).await.unwrap();
            assert_eq!(b.power.state(), PowerState::Idle);
            assert!(!b.faulted);
            assert!(!b.frame_open);
            assert!(!b.row_pending);
            assert!(b.io_released);
            assert!(b.tx.released);
            assert!(b.pins.le.released && b.pins.ckv.released && b.pins.sph.released);
            let snapshot = b.inspect().await.unwrap();
            assert_eq!(snapshot.direction_port0 & 0x3f, 7);
            assert!(!snapshot.clock_enabled());
            // Repeated shutdown must not briefly turn the pins back on.
            b.set_power(false).await.unwrap();
        }
        let (tx, power, _) = b.release();
        let (i2c, _) = power.release();
        assert_eq!(tx.transmissions, 0);
        assert_eq!(i2c.pmic_enable, 0);
    }
    run_both!(
        normal_power_off_preserves_bus_and_allows_repeated_updates,
        normal_power_off_preserves_bus_and_allows_repeated_updates_body
    );

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn normal_power_off_does_not_bypass_hv_lock_body() {
        let mut b = bus();
        b.prepare_low_voltage().await.unwrap();
        let first = b.set_power(true).await;
        assert!(matches!(first, Err(Inkplate5v2BusError::HardwareNotValidated)));
        b.set_power(false).await.unwrap();
        let second = b.set_power(true).await;
        assert!(matches!(second, Err(Inkplate5v2BusError::HardwareNotValidated)));
    }
    run_both!(normal_power_off_does_not_bypass_hv_lock, normal_power_off_does_not_bypass_hv_lock_body);

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn refuses_next_frame_if_rails_drop_after_prior_success_body() {
        let fake = FakeI2c::fresh();
        let ready = fake.rails_ready.clone();
        let mut b = bus_with_i2c(fake);
        b.prepare_low_voltage().await.unwrap();
        // Simulation-only: internal PMIC may be powered for tests, public
        // set_power(true) remains permanently hardware-locked.
        enable_simulated(&mut b).await;
        b.start_frame().await.unwrap();
        for _ in 0..INKPLATE5V2_ROWS {
            b.write_scanline(&[0; INKPLATE5V2_ROW_BYTES]).await.unwrap();
            b.next_row().await.unwrap();
        }
        b.end_frame().await.unwrap();
        let gpio_calls = b.pins.ckv.writes.len();
        ready.set(false);
        let result = b.start_frame().await;
        assert!(matches!(
            result,
            Err(Inkplate5v2BusError::Power(PowerError::PowerGoodLost(0)))
        ));
        assert!(b.faulted);
        assert_eq!(b.power.state(), PowerState::Faulted);
        assert_eq!(b.tx.transmissions, INKPLATE5V2_ROWS);
        // Only the emergency shutdown may touch GPIO after failed health.
        // It must not enter the next vertical scan sequence.
        assert_eq!(&b.pins.ckv.writes[gpio_calls..], &[false]);
        let (tx, power, _) = b.release();
        let (i2c, _) = power.release();
        assert_eq!(tx.transmissions, INKPLATE5V2_ROWS);
        assert_eq!(i2c.pmic_enable, 0);
    }
    run_both!(
        refuses_next_frame_if_rails_drop_after_prior_success,
        refuses_next_frame_if_rails_drop_after_prior_success_body
    );

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn refuses_next_frame_if_physical_pgood_drops_body() {
        let fake = FakeI2c::fresh();
        let physical = fake.physical_pgood.clone();
        let mut b = bus_with_i2c(fake);
        b.prepare_low_voltage().await.unwrap();
        enable_simulated(&mut b).await;
        physical.set(Some(false));
        let result = b.start_frame().await;
        assert!(matches!(
            result,
            Err(Inkplate5v2BusError::Power(PowerError::PhysicalPowerGoodLow))
        ));
        assert!(b.faulted);
        assert_eq!(b.tx.transmissions, 0);
        assert!(!b.frame_open);
        // Force the mock physical input low but allow logical shutdown.
        assert_eq!(b.power.state(), PowerState::Faulted);
    }
    run_both!(
        refuses_next_frame_if_physical_pgood_drops,
        refuses_next_frame_if_physical_pgood_drops_body
    );



    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn short_frame_fails_closed_without_declaring_success_body() {
        let mut b = bus();
        b.prepare_low_voltage().await.unwrap();
        enable_simulated(&mut b).await; // test-only, public HV interlock unchanged
        b.start_frame().await.unwrap();
        let result = b.end_frame().await;
        assert!(matches!(
            result,
            Err(Inkplate5v2BusError::FrameRowCount { expected: 720, actual: 0 })
        ));
        assert!(b.faulted);
        // Emergency shutdown can leave the power controller Idle while
        // the bus itself remains permanently fault-latched.
        assert_eq!(b.power.state(), PowerState::Idle);
        assert_eq!(b.tx.transmissions, 0);
    }
    run_both!(
        short_frame_fails_closed_without_declaring_success,
        short_frame_fails_closed_without_declaring_success_body
    );

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn extra_row_is_rejected_before_dma_body() {
        let mut b = bus();
        b.prepare_low_voltage().await.unwrap();
        enable_simulated(&mut b).await; // test-only
        b.start_frame().await.unwrap();
        for _ in 0..INKPLATE5V2_ROWS {
            b.write_scanline(&[0; INKPLATE5V2_ROW_BYTES]).await.unwrap();
            b.next_row().await.unwrap();
        }
        let result = b.write_scanline(&[0; INKPLATE5V2_ROW_BYTES]).await;
        assert!(matches!(
            result,
            Err(Inkplate5v2BusError::FrameRowCount { expected: 720, actual: 721 })
        ));
        assert!(b.faulted);
        assert_eq!(b.tx.transmissions, INKPLATE5V2_ROWS);
        // Emergency shutdown can leave the power controller Idle while
        // the bus itself remains permanently fault-latched.
        assert_eq!(b.power.state(), PowerState::Idle);
    }
    run_both!(extra_row_is_rejected_before_dma, extra_row_is_rejected_before_dma_body);

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn exact_row_count_survives_multiple_complete_frames_body() {
        let mut b = bus();
        b.prepare_low_voltage().await.unwrap();
        enable_simulated(&mut b).await; // test-only
        for _ in 0..2 {
            b.start_frame().await.unwrap();
            for _ in 0..INKPLATE5V2_ROWS {
                b.write_scanline(&[0; INKPLATE5V2_ROW_BYTES]).await.unwrap();
                b.next_row().await.unwrap();
            }
            b.end_frame().await.unwrap();
            assert_eq!(b.completed_rows, INKPLATE5V2_ROWS);
            assert!(!b.frame_open);
            assert!(!b.row_pending);
        }
        b.set_power(false).await.unwrap();
        assert_eq!(b.power.state(), PowerState::Idle);
        assert_eq!(b.completed_rows, 0);
        assert!(!b.faulted);
        assert_eq!(b.tx.transmissions, INKPLATE5V2_ROWS * 2);
    }
    run_both!(
        exact_row_count_survives_multiple_complete_frames,
        exact_row_count_survives_multiple_complete_frames_body
    );

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn dma_failure_releases_all_panel_pins_body() {
        let mut b = bus();
        b.prepare_low_voltage().await.unwrap();
        enable_simulated(&mut b).await; // test only
        b.start_frame().await.unwrap();
        b.tx.fail_send = true;
        let failed = b.write_scanline(&[0; INKPLATE5V2_ROW_BYTES]).await;
        assert!(matches!(failed, Err(Inkplate5v2BusError::Dma(BusFault))));
        assert!(b.faulted);
        assert!(b.tx.released);
        assert!(b.pins.le.released && b.pins.ckv.released && b.pins.sph.released);
        let snapshot = b.inspect().await.unwrap();
        assert_eq!(snapshot.direction_port0 & 0x3f, 7);
        assert!(!snapshot.clock_enabled());
        assert!(!snapshot.pgood_pin_high());
        let next = b.start_frame().await;
        assert!(matches!(next, Err(Inkplate5v2BusError::Faulted)));
    }
    run_both!(dma_failure_releases_all_panel_pins, dma_failure_releases_all_panel_pins_body);

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn quiesce_failure_does_not_skip_power_or_high_z_body() {
        let mut b = bus();
        b.prepare_low_voltage().await.unwrap();
        enable_simulated(&mut b).await;
        b.tx.fail_quiesce = true;
        let off = b.set_power(false).await;
        assert!(matches!(off, Err(Inkplate5v2BusError::Dma(BusFault))));
        assert!(b.faulted);
        assert!(b.tx.released);
        assert!(b.pins.le.released && b.pins.ckv.released && b.pins.sph.released);
        let snapshot = b.inspect().await.unwrap();
        assert_eq!(snapshot.direction_port0 & 0x3f, 7);
        assert!(!snapshot.pgood_pin_high());
        let writes = b.pins.ckv.writes.len();
        let _ = b.set_power(false).await;
        assert_eq!(b.pins.ckv.writes.len(), writes, "retry must not drive released pads");
    }
    run_both!(quiesce_failure_does_not_skip_power_or_high_z, quiesce_failure_does_not_skip_power_or_high_z_body);

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn shutdown_order_and_uncertain_rail_containment_body() {
        for pg_stuck_high in [false, true] {
            let trace = Rc::new(RefCell::new(Vec::new()));
            let mut i2c = FakeI2c::fresh();
            i2c.trace = Some(trace.clone());
            let physical = i2c.physical_pgood.clone();
            let mut b = bus_with_i2c(i2c);
            b.prepare_low_voltage().await.unwrap();
            enable_simulated(&mut b).await;
            b.tx.trace = Some(trace.clone());
            b.pins.le.trace = Some(trace.clone());
            b.pins.ckv.trace = Some(trace.clone());
            b.pins.sph.trace = Some(trace.clone());
            trace.borrow_mut().clear();
            if pg_stuck_high {
                physical.set(Some(true));
            }
            let off = b.set_power(false).await;
            let events = trace.borrow().clone();
            let pos = |event| events.iter().position(|v| *v == event).unwrap();
            assert!(pos("oe-low") < pos("clock-data-low"));
            assert!(pos("clock-data-low") < pos("vcom-low"));
            assert!(pos("vcom-low") < pos("pwrup-low"));
            assert!(pos("pwrup-low") < pos("wakeup-low"));
            assert!(pos("wakeup-low") < pos("clock-data-high-z"));
            assert!(pos("clock-data-high-z") < pos("control-high-z"));
            if pg_stuck_high {
                assert!(off.is_err());
                assert!(b.faulted);
                assert!(!events.contains(&"expander-high-z"));
                assert!(!events.contains(&"clock-gate-off"));
                let snapshot = b.inspect().await.unwrap();
                assert_eq!(snapshot.direction_port0 & 0x3f, 0);
                assert_eq!(snapshot.output_port0 & 0x3f, 0);
            } else {
                off.unwrap();
                assert!(pos("control-high-z") < pos("clock-gate-off"));
                assert!(pos("clock-gate-off") < pos("expander-high-z"));
            }
        }
    }
    run_both!(shutdown_order_and_uncertain_rail_containment, shutdown_order_and_uncertain_rail_containment_body);

    #[maybe_async_cfg::maybe(
        sync(feature = "blocking", keep_self),
        async(not(feature = "blocking"), keep_self)
    )]
    async fn repeated_low_voltage_cycles_read_fresh_pmic_snapshot_body() {
        let fake = FakeI2c::fresh();
        let reads = fake.standby_reads.clone();
        let calibration = fake.factory_vcom1.clone();
        let mut b = bus_with_i2c(fake);
        for cycle in 1..=100 {
            // Deliberately change the simulated factory value once. A stale
            // cache would hide this from the on-device acceptance test.
            if cycle == 50 {
                calibration.set(0xfb);
            }
            b.prepare_low_voltage().await.unwrap();
            let snapshot = b.power().idle_pmic_snapshot().unwrap();
            assert_eq!(snapshot.vcom1, calibration.get());
            assert_eq!(snapshot.enable, 0);
            assert_eq!(snapshot.power_good, 0);
            assert_eq!(reads.get(), cycle);
            let prepared = b.inspect().await.unwrap();
            assert!(prepared.clock_enabled());
            assert_eq!(prepared.input_port0 & 0xbf, 0);
            b.shutdown_panel().await.unwrap();
            let released = b.inspect().await.unwrap();
            assert_eq!(released.direction_port0 & 0xbf, 0x87);
            assert!(!released.clock_enabled());
            assert!(b.tx.released);
        }
        let (tx, power, _) = b.release();
        let (i2c, _) = power.release();
        assert_eq!(tx.transmissions, 0);
        assert!(!i2c.writes.iter().any(|&(address, _, _)| address == 0x48));
        assert!(!i2c.writes.iter().any(|&(address, register, value)|
            address == 0x20 && register == 2 && value & 0x31 != 0
        ));
    }
    run_both!(repeated_low_voltage_cycles_read_fresh_pmic_snapshot,
        repeated_low_voltage_cycles_read_fresh_pmic_snapshot_body);

}
