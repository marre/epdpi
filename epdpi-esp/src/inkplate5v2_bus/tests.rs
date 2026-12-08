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

