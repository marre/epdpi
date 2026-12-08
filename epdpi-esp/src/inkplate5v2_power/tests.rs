#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
extern crate std;

use super::*;
use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};
use std::vec;
use std::vec::Vec;
use std::rc::Rc;
use core::cell::Cell;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FakeError;
impl embedded_hal::i2c::Error for FakeError {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Read(u8, u8, u8),
    Write(u8, u8, Vec<u8>),
}

struct FakeI2c {
    pcal: [u8; 0x50],
    pmic: [u8; 17],
    events: Vec<Event>,
    rails_ready: bool,
    fail_sequence_write_once: bool,
    fail_on_write_attempt: Option<usize>,
    fail_after_write_attempt: Option<usize>,
    clock: Option<Rc<Cell<u64>>>,
    transaction_ns: u64,
    wake_started_ns: u64,
    rail_started_ns: u64,
    rail_stopped_ns: Option<u64>,
    logic_off_after_rail_request_ns: Option<u64>,
    factory_down_delay: u8,
    write_attempts: usize,
    fail_pgood_read_once: bool,
    fail_expander_read_once: bool,
    ignore_config0_write_once: bool,
    stuck_high_after_shutdown: bool,
    partial_power_wedge: bool,
    wedge_on_pwrup: bool,
    pgood_pin_stuck_low: bool,
    pgood_pin_stuck_high: bool,
}

impl FakeI2c {
    fn new() -> Self {
        let mut pcal = [0u8; 0x50];
        pcal[PCAL_CONFIG0 as usize] = 0xff;
        pcal[PCAL_OUTPUT0 as usize] = 0xff;
        pcal[PCAL_CONFIG1 as usize] = 0xff;
        pcal[PCAL_OUTPUT1 as usize] = 0xff;
        Self {
            pcal,
            pmic: Self::sleep_defaults(),
            events: Vec::new(),
            rails_ready: true,
            fail_sequence_write_once: false,
            fail_on_write_attempt: None,
            fail_after_write_attempt: None,
            clock: None,
            transaction_ns: 0,
            wake_started_ns: 0,
            rail_started_ns: 0,
            rail_stopped_ns: None,
            logic_off_after_rail_request_ns: None,
            factory_down_delay: 0x20,
            write_attempts: 0,
            fail_pgood_read_once: false,
            fail_expander_read_once: false,
            ignore_config0_write_once: false,
            stuck_high_after_shutdown: false,
            partial_power_wedge: false,
            wedge_on_pwrup: false,
            pgood_pin_stuck_low: false,
            pgood_pin_stuck_high: false,
        }
    }

    fn sleep_defaults() -> [u8; 17] {
        let mut registers = [0; 17];
        registers[PMIC_VCOM1 as usize] = 0x2c;
        registers[PMIC_VCOM2 as usize] = 1;
        registers[PMIC_REVID as usize] = 0x65;
        registers[PMIC_UPSEQ1 as usize] = 0x55;
        registers[PMIC_DWNSEQ1 as usize] = 0x20;
        registers
    }

    fn physical_controls(&self) -> u8 {
        // Model pull-downs on input pins and physical output levels.
        self.pcal[PCAL_OUTPUT0 as usize] & !self.pcal[PCAL_CONFIG0 as usize] & ALL_CONTROL
    }

    fn now_ns(&self) -> u64 {
        self.clock.as_ref().map_or(0, |clock| clock.get())
    }

    // In the timed fixture, PG may be gone well before the remaining
    // enables clear. This tests shutdown ordering, not analogue voltage.
    fn hv_enables(&self) -> u8 {
        if self.physical_controls() & PWRUP != 0
            || (self.clock.is_some()
                && self.rail_stopped_ns.is_some_and(|time| self.now_ns() - time < 300_000_000))
        {
            0x0f
        } else {
            0
        }
    }

    fn pgood(&self) -> u8 {
        if self.partial_power_wedge {
            return 0xa0;
        }
        if self.stuck_high_after_shutdown {
            return PGOOD_ALL_RAILS;
        }
        if self.rails_ready
            && self.physical_controls() & (PWRUP | WAKEUP) == PWRUP | WAKEUP
            && self.pmic[PMIC_ENABLE as usize] == 0x20
            && (self.clock.is_none() || self.now_ns() - self.rail_started_ns >= 28_000_000)
        {
            PGOOD_ALL_RAILS
        } else {
            0
        }
    }
}

impl ErrorType for FakeI2c {
    type Error = FakeError;
}

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
impl I2c for FakeI2c {
    async fn transaction(
        &mut self,
        addr: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        if let Some(clock) = &self.clock {
            clock.set(clock.get() + self.transaction_ns);
        }
        if addr == PMIC_ADDR
            && (self.physical_controls() & WAKEUP == 0
                || (self.clock.is_some() && self.now_ns() - self.wake_started_ns < 1_800_000))
        {
            return Err(FakeError);
        }
        let mut register = 0;
        for operation in operations {
            match operation {
                Operation::Write(bytes) => {
                    if let Some((&first, tail)) = bytes.split_first() {
                        register = first;
                        if !tail.is_empty() {
                            self.write_attempts += 1;
                            if self.fail_on_write_attempt == Some(self.write_attempts) {
                                self.fail_on_write_attempt = None;
                                return Err(FakeError);
                            }
                            if addr == PMIC_ADDR && register == PMIC_UPSEQ0
                                && tail[0] == 0xe4 && self.fail_sequence_write_once
                            {
                                self.fail_sequence_write_once = false;
                                return Err(FakeError);
                            }
                            self.events.push(Event::Write(addr, register, tail.to_vec()));
                            for (offset, value) in tail.iter().enumerate() {
                                let index = register as usize + offset;
                                if addr == EXPANDER_ADDR {
                                    if register == PCAL_CONFIG0 && self.ignore_config0_write_once {
                                        self.ignore_config0_write_once = false;
                                        continue; // Simulate an ACKed write the chip did not latch.
                                    }
                                    let before = self.physical_controls();
                                    self.pcal[index] = *value;
                                    let after = self.physical_controls();
                                    if before & WAKEUP == 0 && after & WAKEUP != 0 {
                                        self.wake_started_ns = self.now_ns();
                                    }
                                    if before & PWRUP == 0 && after & PWRUP != 0 {
                                        self.rail_started_ns = self.now_ns();
                                        self.rail_stopped_ns = None;
                                        if self.wedge_on_pwrup {
                                            self.partial_power_wedge = true;
                                        }
                                    }
                                    if before & PWRUP != 0 && after & PWRUP == 0 {
                                        self.rail_stopped_ns = Some(self.now_ns());
                                    }
                                    if before & WAKEUP != 0 && after & WAKEUP == 0 {
                                        self.pmic = Self::sleep_defaults();
                                        self.pmic[PMIC_DWNSEQ1 as usize] = self.factory_down_delay;
                                        self.rail_stopped_ns = None;
                                    }
                                } else if addr == PMIC_ADDR {
                                    if index == PMIC_ENABLE as usize && *value == 0 {
                                        self.logic_off_after_rail_request_ns = self.rail_stopped_ns
                                            .map(|start| self.now_ns() - start);
                                    }
                                    self.pmic[index] = *value;
                                } else {
                                    return Err(FakeError);
                                }
                            }
                            if self.fail_after_write_attempt == Some(self.write_attempts) {
                                self.fail_after_write_attempt = None;
                                return Err(FakeError);
                            }
                        }
                    }
                }
                Operation::Read(out) => {
                    if addr == EXPANDER_ADDR && self.fail_expander_read_once {
                        self.fail_expander_read_once = false;
                        return Err(FakeError);
                    }
                    if addr == PMIC_ADDR && register == PMIC_PWRGOOD
                        && self.fail_pgood_read_once
                    {
                        self.fail_pgood_read_once = false;
                        return Err(FakeError);
                    }
                    for byte in out.iter_mut() {
                        let value = if addr == EXPANDER_ADDR && register == PCAL_INPUT0 {
                            let base = (self.pcal[PCAL_INPUT0 as usize] & !PWR_GOOD_PIN)
                                | self.physical_controls();
                            // The pin can be asserted independently
                            // of PMIC register state in a read-only test.
                            // Normally simulate the physical PGOOD output
                            // tracking all-rail readiness.
                            base | if !self.pgood_pin_stuck_low
                                && (self.pgood_pin_stuck_high
                                    || self.pcal[PCAL_INPUT0 as usize] & PWR_GOOD_PIN != 0
                                    || self.pgood() == PGOOD_ALL_RAILS)
                            {
                                PWR_GOOD_PIN
                            } else {
                                0
                            }
                        } else if addr == EXPANDER_ADDR && register == PCAL_INPUT1 {
                            self.pcal[PCAL_INPUT1 as usize]
                                | (self.pcal[PCAL_OUTPUT1 as usize] & !self.pcal[PCAL_CONFIG1 as usize])
                        } else if addr == EXPANDER_ADDR {
                            self.pcal[register as usize]
                        } else if addr == PMIC_ADDR && register == PMIC_ENABLE {
                            let controls = self.physical_controls();
                            if self.partial_power_wedge {
                                0x20
                            } else {
                                self.pmic[PMIC_ENABLE as usize]
                                    | self.hv_enables()
                                    | if controls & VCOM != 0 { 0x10 } else { 0 }
                            }
                        } else if addr == PMIC_ADDR && register == PMIC_PWRGOOD {
                            self.pgood()
                        } else if addr == PMIC_ADDR {
                            let value = self.pmic[register as usize];
                            if matches!(register, PMIC_INT1 | PMIC_INT2) {
                                self.pmic[register as usize] = 0;
                            }
                            value
                        } else {
                            return Err(FakeError);
                        };
                        self.events.push(Event::Read(addr, register, value));
                        *byte = value;
                        register += 1;
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct FakeDelay {
    total_ns: u64,
    clock: Option<Rc<Cell<u64>>>,
    #[cfg(not(feature = "blocking"))]
    suspend_once: bool,
}

impl PowerDelay for FakeDelay {
    fn now_us(&self) -> u64 {
        self.clock.as_ref().map_or(self.total_ns, |clock| clock.get()) / 1000
    }
}

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
impl DelayNs for FakeDelay {
    async fn delay_ns(&mut self, ns: u32) {
        #[cfg(not(feature = "blocking"))]
        if self.suspend_once {
            self.suspend_once = false;
            core::future::pending::<()>().await;
        }
        self.total_ns += u64::from(ns);
        if let Some(clock) = &self.clock {
            clock.set(clock.get() + u64::from(ns));
        }
    }
}

macro_rules! run_test {
    ($test:ident, $body:ident) => {
        #[test]
        fn $test() {
            #[cfg(feature = "blocking")]
            {
                $body();
            }
            #[cfg(not(feature = "blocking"))]
            {
                pollster::block_on($body());
            }
        }
    };
}

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn starts_without_activating_rails_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    assert_eq!(power.state(), PowerState::Uninitialized);
    power.initialize().await.unwrap();
    assert_eq!(power.state(), PowerState::Idle);
    let snapshot = power.idle_pmic_snapshot().unwrap();
    assert_eq!(snapshot.configured_vcom_mv(), -3000);
    assert_eq!(snapshot.revision, 0x65);
    assert_eq!(snapshot.upseq1, 0x55);
    let (i2c, _) = power.release();
    assert_eq!(i2c.pcal[PCAL_CONFIG0 as usize] & ALL_CONTROL, 0);
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
    assert_eq!(i2c.pmic, FakeI2c::sleep_defaults());
    assert!(!i2c.events.iter().any(|e| matches!(e, Event::Write(PMIC_ADDR, _, _))));
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0x00);
}
run_test!(starts_without_activating_rails, starts_without_activating_rails_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn acked_but_ignored_pcal_direction_write_must_fault_body() {
    let mut i2c = FakeI2c::new();
    i2c.ignore_config0_write_once = true;
    let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
    assert_eq!(power.initialize().await, Err(PowerError::LowVoltageReadbackMismatch));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    // Data pins are still high-Z. Do not mistake this for an initialized
    // board and allow a power-on with incorrectly configured OE/PWRUP.
    assert_eq!(i2c.pcal[PCAL_CONFIG0 as usize] & ALL_CONTROL, ALL_CONTROL);
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
}
run_test!(
    acked_but_ignored_pcal_direction_write_must_fault,
    acked_but_ignored_pcal_direction_write_must_fault_body
);


#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn read_only_diagnostics_do_not_write_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    let snapshot = power.inspect_expander().await.unwrap();
    assert_eq!(snapshot.input_port0, 0);
    assert!(!snapshot.pgood_pin_high());
    assert_eq!(snapshot.output_port0, 0xff);
    assert_eq!(snapshot.direction_port0, 0xff);
    assert!(!snapshot.clock_enabled());
    assert_eq!(snapshot.output_port1, 0xff);
    assert_eq!(snapshot.direction_port1, 0xff);
    assert_eq!(power.state(), PowerState::Uninitialized);
    let (i2c, _) = power.release();
    assert!(!i2c.events.iter().any(|e| matches!(e, Event::Write(..))));
}
run_test!(read_only_diagnostics_do_not_write, read_only_diagnostics_do_not_write_body);
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn pgood_pin_is_read_from_port0_input_not_output_latch_body() {
    let mut i2c = FakeI2c::new();
    i2c.pcal[PCAL_INPUT0 as usize] = PWR_GOOD_PIN;
    let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
    let snapshot = power.inspect_expander().await.unwrap();
    assert!(snapshot.pgood_pin_high());
    assert_eq!(snapshot.output_port0, 0xff);
    let (i2c, _) = power.release();
    assert!(!i2c.events.iter().any(|event| matches!(event, Event::Write(..))));
}
run_test!(pgood_pin_is_read_from_port0_input_not_output_latch, pgood_pin_is_read_from_port0_input_not_output_latch_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn clock_gate_enable_preloads_output_and_preserves_other_bits_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    let snapshot = power.inspect_expander().await.unwrap();
    assert!(snapshot.clock_enabled());
    assert_eq!(snapshot.output_port1, 0xff);
    assert_eq!(snapshot.direction_port1, 0xfe);
    let (i2c, _) = power.release();
    let initial_output = i2c.events.iter().position(|event| matches!(
        event, Event::Write(EXPANDER_ADDR, PCAL_OUTPUT1, _)
    )).unwrap();
    let direction = i2c.events.iter().position(|event| matches!(
        event, Event::Write(EXPANDER_ADDR, PCAL_CONFIG1, _)
    )).unwrap();
    assert!(initial_output < direction);
}
run_test!(clock_gate_enable_preloads_output_and_preserves_other_bits, clock_gate_enable_preloads_output_and_preserves_other_bits_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn rails_cannot_start_without_clock_gate_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    assert_eq!(power.enable().await, Err(PowerError::ClockNotEnabled));
    assert_eq!(power.state(), PowerState::Idle);
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    assert_eq!(power.state(), PowerState::On);
}
run_test!(rails_cannot_start_without_clock_gate, rails_cannot_start_without_clock_gate_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn enable_clock_preflight_i2c_fault_is_not_retriable_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.i2c.fail_expander_read_once = true;
    assert_eq!(power.enable().await, Err(PowerError::I2c(FakeError)));
    assert_eq!(power.state(), PowerState::Faulted);
    assert_eq!(power.enable().await, Err(PowerError::InvalidState(PowerState::Faulted)));
    let (i2c, _) = power.release();
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
    assert!(!i2c.events.iter().any(|e|
        matches!(e, Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, bytes)
            if bytes[0] & (OE | VCOM) != 0)
    ));
}
run_test!(
    enable_clock_preflight_i2c_fault_is_not_retriable,
    enable_clock_preflight_i2c_fault_is_not_retriable_body
);



#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn rejects_rails_already_good_without_programming_pmic_body() {
    let mut i2c = FakeI2c::new();
    i2c.stuck_high_after_shutdown = true;
    // Isolate PMIC's internal PGOOD register from the separate PCAL
    // P0.7 input. The read-only preflight must pass first.
    i2c.pgood_pin_stuck_low = true;
    let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
    assert_eq!(power.initialize().await, Err(PowerError::RailsAlreadyOn(PGOOD_ALL_RAILS)));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    assert!(!i2c.events.iter().any(|e|
        matches!(e, Event::Write(PMIC_ADDR, PMIC_UPSEQ0, _))));
    assert!(i2c.events.iter().any(|e|
        matches!(e, Event::Read(PMIC_ADDR, PMIC_PWRGOOD, PGOOD_ALL_RAILS))));
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
}
run_test!(rejects_rails_already_good_without_programming_pmic, rejects_rails_already_good_without_programming_pmic_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn vcom_and_oe_wait_until_pgood_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    assert_eq!(power.state(), PowerState::On);
    let (mut i2c, delay) = power.release();

    let good_index = i2c.events.iter().position(|e|
        matches!(e, Event::Read(PMIC_ADDR, PMIC_PWRGOOD, PGOOD_ALL_RAILS))
    ).unwrap();
    let vcom_index = i2c.events.iter().position(|e|
        matches!(e, Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, bytes)
            if bytes[0] & VCOM != 0)
    ).unwrap();
    let oe_index = i2c.events.iter().position(|e|
        matches!(e, Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, bytes)
            if bytes[0] & OE != 0)
    ).unwrap();
    assert!(good_index < vcom_index && vcom_index < oe_index);
    assert!(delay.total_ns >= 11_000_000);
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, ALL_CONTROL);
    // Keep variables accessible for completeness.
    i2c.events.clear();
}
run_test!(vcom_and_oe_wait_until_pgood, vcom_and_oe_wait_until_pgood_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn live_rails_check_accepts_healthy_supply_and_rejects_a_dropped_gate_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    power.verify_live_rails().await.unwrap();
    // PGOOD remains ready, but a source output-enable pin unexpectedly
    // drops. PGOOD alone cannot demonstrate the panel is ready to scan.
    power.i2c.pcal[PCAL_OUTPUT0 as usize] &= !OE;
    assert_eq!(power.verify_live_rails().await, Err(PowerError::PanelControlLost));
    assert_eq!(power.state(), PowerState::Faulted);
}
run_test!(
    live_rails_check_accepts_healthy_supply_and_rejects_a_dropped_gate,
    live_rails_check_accepts_healthy_supply_and_rejects_a_dropped_gate_body
);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn frame_latch_writes_preserve_all_other_bits_and_fail_closed_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    let mut latch = power.verify_live_rails_snapshot().await.unwrap().expander.output_port0;
    let original = latch;
    let start = power.i2c.events.len();
    power.set_spv_from_frame_latch(&mut latch, false).await.unwrap();
    power.set_spv_from_frame_latch(&mut latch, true).await.unwrap();
    assert_eq!(latch, original);
    assert_eq!(&power.i2c.events[start..], &[
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, vec![original & !SPV]),
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, vec![original | SPV]),
    ]);
    power.verify_live_rails().await.unwrap();
    power.i2c.fail_on_write_attempt = Some(power.i2c.write_attempts + 1);
    assert_eq!(power.set_spv_from_frame_latch(&mut latch, false).await, Err(PowerError::I2c(FakeError)));
    assert_eq!(latch, original);
    assert_eq!(power.state(), PowerState::Faulted);
    assert_eq!(power.set_spv_from_frame_latch(&mut latch, true).await,
        Err(PowerError::InvalidState(PowerState::Faulted)));
}
run_test!(frame_latch_writes_preserve_all_other_bits_and_fail_closed,
    frame_latch_writes_preserve_all_other_bits_and_fail_closed_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn live_rails_i2c_failure_latches_fault_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    power.i2c.fail_pgood_read_once = true;
    assert_eq!(power.verify_live_rails().await, Err(PowerError::I2c(FakeError)));
    assert_eq!(power.state(), PowerState::Faulted);
    assert_eq!(power.enable().await, Err(PowerError::InvalidState(PowerState::Faulted)));
}
run_test!(
    live_rails_i2c_failure_latches_fault,
    live_rails_i2c_failure_latches_fault_body
);


#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn powers_down_to_verified_zero_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    power.disable().await.unwrap();
    assert_eq!(power.state(), PowerState::Idle);
    let (i2c, _) = power.release();
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
    let wakeup_low = i2c.events.iter().rposition(|e|
        matches!(e, Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, bytes)
            if bytes[0] & WAKEUP == 0)
    ).unwrap();
    let rails_disabled = i2c.events.iter().rposition(|e|
        matches!(e, Event::Write(PMIC_ADDR, PMIC_ENABLE, bytes) if bytes[0] == 0)
    ).unwrap();
    assert!(rails_disabled < wakeup_low);
    assert!(i2c.events.iter().any(|e|
        matches!(e, Event::Read(PMIC_ADDR, PMIC_PWRGOOD, 0))
    ));
}
run_test!(powers_down_to_verified_zero, powers_down_to_verified_zero_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn rejects_active_control_pins_on_entry_body() {
    let mut i2c = FakeI2c::new();
    i2c.pcal[PCAL_CONFIG0 as usize] &= !PWRUP;
    i2c.pcal[PCAL_OUTPUT0 as usize] |= PWRUP;
    let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
    assert_eq!(power.initialize().await, Err(PowerError::ActiveControlPins));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    assert!(!i2c.events.iter().any(|e| matches!(e, Event::Write(..))));
}
run_test!(rejects_active_control_pins_on_entry, rejects_active_control_pins_on_entry_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn preflight_rejects_physical_pgood_without_writes_body() {
    let mut i2c = FakeI2c::new();
    i2c.pcal[PCAL_INPUT0 as usize] = PWR_GOOD_PIN;
    let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
    assert_eq!(power.preflight_low_voltage().await, Err(PowerError::PhysicalPowerGoodAlreadyHigh));
    assert_eq!(power.state(), PowerState::Uninitialized);
    assert_eq!(power.initialize().await, Err(PowerError::PhysicalPowerGoodAlreadyHigh));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    assert!(!i2c.events.iter().any(|e| matches!(e, Event::Write(..))));
}
run_test!(preflight_rejects_physical_pgood_without_writes, preflight_rejects_physical_pgood_without_writes_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn preflight_rejects_pgood_configured_as_output_body() {
    let mut i2c = FakeI2c::new();
    i2c.pcal[PCAL_CONFIG0 as usize] &= !PWR_GOOD_PIN;
    let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
    assert_eq!(power.preflight_low_voltage().await, Err(PowerError::PowerGoodPinNotInput));
    let (i2c, _) = power.release();
    assert!(!i2c.events.iter().any(|e| matches!(e, Event::Write(..))));
}
run_test!(preflight_rejects_pgood_configured_as_output, preflight_rejects_pgood_configured_as_output_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn preflight_rejects_interrupted_power_on_controls_body() {
    for bit in [GMOD, SPV, WAKEUP] {
        let mut i2c = FakeI2c::new();
        i2c.pcal[PCAL_CONFIG0 as usize] &= !bit;
        i2c.pcal[PCAL_OUTPUT0 as usize] |= bit;
        // Physical PGOOD can still be low during an interrupted ramp.
        assert_eq!(i2c.pcal[PCAL_INPUT0 as usize] & PWR_GOOD_PIN, 0);
        let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
        assert_eq!(power.preflight_low_voltage().await, Err(PowerError::ActiveControlPins));
        let (i2c, _) = power.release();
        assert!(!i2c.events.iter().any(|e| matches!(e, Event::Write(..))));
    }
}
run_test!(
    preflight_rejects_interrupted_power_on_controls,
    preflight_rejects_interrupted_power_on_controls_body
);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn preflight_leaves_the_board_unchanged_when_idle_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    let snapshot = power.preflight_low_voltage().await.unwrap();
    assert!(!snapshot.pgood_pin_high());
    assert_eq!(power.state(), PowerState::Uninitialized);
    let (i2c, _) = power.release();
    assert!(!i2c.events.iter().any(|e| matches!(e, Event::Write(..))));
}
run_test!(preflight_leaves_the_board_unchanged_when_idle, preflight_leaves_the_board_unchanged_when_idle_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn timeout_never_enables_vcom_or_oe_body() {
    let mut i2c = FakeI2c::new();
    i2c.rails_ready = false;
    let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    assert_eq!(
        power.enable().await,
        Err(PowerError::PowerGoodTimeout(0))
    );
    assert_eq!(power.state(), PowerState::Faulted);
    assert_eq!(power.enable().await, Err(PowerError::InvalidState(PowerState::Faulted)));
    let (i2c, delay) = power.release();
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
    assert!(!i2c.events.iter().any(|e|
        matches!(e, Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, bytes)
            if bytes[0] & (OE | VCOM) != 0)
    ));
    assert!(delay.total_ns >= u64::from(STARTUP_TIMEOUT_MS) * 1_000_000);
}
run_test!(timeout_never_enables_vcom_or_oe, timeout_never_enables_vcom_or_oe_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn i2c_failure_attempts_shutdown_and_latches_fault_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.i2c.fail_sequence_write_once = true;
    assert_eq!(power.enable().await, Err(PowerError::I2c(FakeError)));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
}
run_test!(
    i2c_failure_attempts_shutdown_and_latches_fault,
    i2c_failure_attempts_shutdown_and_latches_fault_body
);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn every_power_up_write_failure_shuts_off_controls_and_latches_body() {
    // There are nine distinct register writes from logic preparation
    // through the OE assertion. Fail each one in
    // isolation, then require the compensating shutdown to run.
    for offset in 1..=9 {
        let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
        power.initialize().await.unwrap();
        power.configure_clock_gate().await.unwrap();
        power.i2c.fail_on_write_attempt = Some(power.i2c.write_attempts + offset);
        assert_eq!(power.enable().await, Err(PowerError::I2c(FakeError)), "write {offset}");
        assert_eq!(power.state(), PowerState::Faulted, "write {offset}");
        let (i2c, _) = power.release();
        assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & (OE | VCOM | PWRUP), 0, "write {offset}");
        assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0, "write {offset}");
    }
}
run_test!(
    every_power_up_write_failure_shuts_off_controls_and_latches,
    every_power_up_write_failure_shuts_off_controls_and_latches_body
);


#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn pgood_i2c_failure_blocks_panel_drive_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.i2c.fail_pgood_read_once = true;
    assert_eq!(power.enable().await, Err(PowerError::I2c(FakeError)));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & (OE | VCOM | PWRUP), 0);
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
}
run_test!(pgood_i2c_failure_blocks_panel_drive, pgood_i2c_failure_blocks_panel_drive_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn discharge_timeout_latches_fault_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    power.i2c.stuck_high_after_shutdown = true;
    assert_eq!(
        power.disable().await,
        Err(PowerError::DischargeTimeout(PGOOD_ALL_RAILS))
    );
    assert_eq!(power.state(), PowerState::Faulted);
    assert_eq!(power.enable().await, Err(PowerError::InvalidState(PowerState::Faulted)));
    let (i2c, _) = power.release();
    // Even with a broken power-good reading, we attempted all safe pin
    // and PMIC disable writes. An actual rail failure remains unsafe.
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
}
run_test!(discharge_timeout_latches_fault, discharge_timeout_latches_fault_body);
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn physical_pgood_must_match_pmic_before_vcom_and_oe_body() {
    let mut i2c = FakeI2c::new();
    i2c.pgood_pin_stuck_low = true;
    let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    assert_eq!(power.enable().await, Err(PowerError::PhysicalPowerGoodLow));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & (OE | VCOM | PWRUP), 0);
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
    assert!(!i2c.events.iter().any(|e|
        matches!(e, Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, bytes)
            if bytes[0] & (OE | VCOM) != 0)
    ));
}
run_test!(
    physical_pgood_must_match_pmic_before_vcom_and_oe,
    physical_pgood_must_match_pmic_before_vcom_and_oe_body
);


#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn physical_pgood_stuck_high_after_pmic_shutdown_latches_fault_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    // Simulate a broken PCAL P0.7 input while PMIC's register reads 0.
    power.i2c.pgood_pin_stuck_high = true;
    assert_eq!(power.disable().await, Err(PowerError::PhysicalPowerGoodStillHigh));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, delay) = power.release();
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
    assert!(delay.total_ns >= u64::from(SHUTDOWN_TIMEOUT_MS) * 1_000_000);
}
run_test!(
    physical_pgood_stuck_high_after_pmic_shutdown_latches_fault,
    physical_pgood_stuck_high_after_pmic_shutdown_latches_fault_body
);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn sleeping_pmic_rejects_i2c_and_factory_delays_survive_cycles_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    assert_eq!(power.read(PMIC_ADDR, PMIC_ENABLE).await, Err(PowerError::I2c(FakeError)));
    power.configure_clock_gate().await.unwrap();
    for _ in 0..2 {
        power.enable().await.unwrap();
        assert_eq!(power.read(PMIC_ADDR, PMIC_UPSEQ0).await.unwrap(), 0xe4);
        assert_eq!(power.read(PMIC_ADDR, PMIC_UPSEQ1).await.unwrap(), 0x55);
        assert_eq!(power.read(PMIC_ADDR, PMIC_DWNSEQ0).await.unwrap(), 0x1b);
        assert_eq!(power.read(PMIC_ADDR, PMIC_DWNSEQ1).await.unwrap(), 0x20);
        power.disable().await.unwrap();
        assert_eq!(power.state(), PowerState::Idle);
        assert_eq!(power.read(PMIC_ADDR, PMIC_ENABLE).await, Err(PowerError::I2c(FakeError)));
    }
}
run_test!(sleeping_pmic_rejects_i2c_and_factory_delays_survive_cycles,
    sleeping_pmic_rejects_i2c_and_factory_delays_survive_cycles_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn physical_pwrup_high_with_low_latch_blocks_wake_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.i2c.pcal[PCAL_INPUT0 as usize] |= PWRUP;
    assert_eq!(power.enable().await, Err(PowerError::ActiveControlPins));
    assert_eq!(power.state(), PowerState::Faulted);
    assert_eq!(power.i2c.physical_controls() & WAKEUP, 0);
}
run_test!(physical_pwrup_high_with_low_latch_blocks_wake,
    physical_pwrup_high_with_low_latch_blocks_wake_body);

#[test]
fn shutdown_budget_accounts_for_factory_delay_multiplier() {
    assert_eq!(shutdown_poll_budget(0), SHUTDOWN_TIMEOUT_MS);
    assert_eq!(shutdown_poll_budget(0xff), 2410);
}

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn unsafe_input_configuration_prevents_wake_body() {
    for (reg, bit) in [
        (PCAL_POLARITY0, PWR_GOOD_PIN), (PCAL_INPUT_LATCH0, PWR_GOOD_PIN),
        (PCAL_POLARITY0, PWRUP), (PCAL_POLARITY1, GPIO0_ENABLE),
        (PCAL_INPUT_LATCH1, GPIO0_ENABLE),
    ] {
        let mut i2c = FakeI2c::new();
        i2c.pcal[reg as usize] = bit;
        let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
        assert_eq!(power.initialize().await, Err(PowerError::ExpanderInputConfig));
        assert_eq!(power.state(), PowerState::Faulted);
        assert!(!power.i2c.events.iter().any(|event| matches!(event, Event::Write(..))));
    }
}
run_test!(unsafe_input_configuration_prevents_wake,
    unsafe_input_configuration_prevents_wake_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn cached_idle_is_revalidated_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.i2c.pcal[PCAL_INPUT0 as usize] |= PWRUP;
    assert_eq!(power.disable().await, Err(PowerError::ActiveControlPins));
    assert_eq!(power.state(), PowerState::Faulted);
}
run_test!(cached_idle_is_revalidated, cached_idle_is_revalidated_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn timed_power_cycle_waits_for_wake_ramp_and_enable_clear_body() {
    let clock = Rc::new(Cell::new(0));
    let mut i2c = FakeI2c::new();
    i2c.clock = Some(clock.clone());
    i2c.factory_down_delay = 0xff;
    i2c.pmic[PMIC_DWNSEQ1 as usize] = 0xff;
    let delay = FakeDelay { clock: Some(clock.clone()), ..FakeDelay::default() };
    let mut power = Inkplate5v2Power::new(i2c, delay);
    power.initialize().await.unwrap();
    assert!(clock.get() >= 5_000_000);
    power.configure_clock_gate().await.unwrap();
    for _ in 0..2 {
        let start = clock.get();
        power.enable().await.unwrap();
        assert!(clock.get() - start >= 33_000_000);
        let start = clock.get();
        power.disable().await.unwrap();
        assert!(clock.get() - start >= 850_000_000);
        assert!(power.i2c.logic_off_after_rail_request_ns.unwrap() >= 800_000_000);
        assert_eq!(power.state(), PowerState::Idle);
    }
}
run_test!(timed_power_cycle_waits_for_wake_ramp_and_enable_clear,
    timed_power_cycle_waits_for_wake_ramp_and_enable_clear_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn post_side_effect_startup_failures_are_cleaned_up_body() {
    for offset in 1..=9 {
        let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
        power.initialize().await.unwrap();
        power.configure_clock_gate().await.unwrap();
        power.i2c.fail_after_write_attempt = Some(power.i2c.write_attempts + offset);
        assert_eq!(power.enable().await, Err(PowerError::I2c(FakeError)), "write {offset}");
        assert_eq!(power.state(), PowerState::Faulted);
        assert_eq!(power.i2c.physical_controls(), 0, "write {offset}");
        assert_eq!(power.i2c.pmic[PMIC_ENABLE as usize], 0);
    }
}
run_test!(post_side_effect_startup_failures_are_cleaned_up,
    post_side_effect_startup_failures_are_cleaned_up_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn pmic_fault_flags_block_scanning_and_survive_sleep_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    power.i2c.pmic[PMIC_INT2 as usize] = 0x04; // VCOMF
    assert_eq!(power.verify_live_rails().await, Err(PowerError::PmicFault { int1: 0, int2: 4 }));
    assert_eq!(power.state(), PowerState::Faulted);
    power.disable().await.unwrap();
    assert_eq!(power.state(), PowerState::Faulted);
    assert_eq!(power.pmic_fault_snapshot().int2, Some(4));
    assert_eq!(power.i2c.pmic[PMIC_INT2 as usize], 0);
}
run_test!(pmic_fault_flags_block_scanning_and_survive_sleep,
    pmic_fault_flags_block_scanning_and_survive_sleep_body);

#[cfg(not(feature = "blocking"))]
#[test]
fn cancelled_shutdown_never_reuses_on_state() {
    use core::future::Future;
    use core::task::{Context, Poll, Waker};
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    pollster::block_on(async {
        power.initialize().await.unwrap();
        power.configure_clock_gate().await.unwrap();
        power.enable().await.unwrap();
    });
    power.delay.suspend_once = true;
    {
        let mut future = core::pin::pin!(power.disable());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(future.as_mut().poll(&mut cx), Poll::Pending));
    }
    assert_eq!(power.state(), PowerState::Faulted);
    assert_eq!(pollster::block_on(power.enable()), Err(PowerError::InvalidState(PowerState::Faulted)));
    pollster::block_on(power.disable()).unwrap();
    assert_eq!(power.i2c.physical_controls(), 0);
    assert_eq!(power.state(), PowerState::Faulted);
}

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn unsafe_vcom_modes_prevent_rail_startup_body() {
    for mode in [0x20, 0x40, 0x80] {
        let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
        power.initialize().await.unwrap();
        power.configure_clock_gate().await.unwrap();
        power.i2c.pmic[PMIC_VCOM2 as usize] = mode;
        assert_eq!(power.enable().await, Err(PowerError::InvalidVcomMode(mode)));
        assert_eq!(power.state(), PowerState::Faulted);
        assert_eq!(power.i2c.physical_controls(), 0);
        assert!(!power.i2c.events.iter().any(|e|
            matches!(e, Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, bytes)
                if bytes[0] & PWRUP != 0)
        ));
    }
}
run_test!(unsafe_vcom_modes_prevent_rail_startup, unsafe_vcom_modes_prevent_rail_startup_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn polling_deadline_counts_i2c_time_body() {
    let clock = Rc::new(Cell::new(0));
    let mut i2c = FakeI2c::new();
    i2c.clock = Some(clock.clone());
    i2c.transaction_ns = 10_000_000;
    i2c.rails_ready = false;
    let delay = FakeDelay { clock: Some(clock), ..FakeDelay::default() };
    let mut power = Inkplate5v2Power::new(i2c, delay);
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    let first = power.i2c.events.len();
    let result = power.enable().await;
    assert_eq!(result, Err(PowerError::PowerGoodTimeout(0)));
    let (i2c, delay) = power.release();
    // Iteration-count polling would wait ~5.5 seconds here. The ramp
    // phase consumes its real 500 ms budget, including I2C latency.
    let polls = i2c.events[first..].iter().filter(|e|
        matches!(e, Event::Read(PMIC_ADDR, PMIC_PWRGOOD, _))).count();
    assert!(polls < 65, "too many PG reads: {polls}");
    // Exclude the intentional settling dwell from the poll budget check.
    assert!(delay.total_ns < 700_000_000);
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
}
run_test!(polling_deadline_counts_i2c_time, polling_deadline_counts_i2c_time_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn retained_power_recovery_never_rearms_body() {
    let mut original = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    original.initialize().await.unwrap();
    original.configure_clock_gate().await.unwrap();
    original.enable().await.unwrap();
    let (mut i2c, _) = original.release();
    i2c.events.clear();
    let mut recovered = Inkplate5v2Power::new(i2c, FakeDelay::default());
    recovered.recover_retained_power().await.unwrap();
    assert_eq!(recovered.state(), PowerState::Faulted);
    let next = recovered.enable().await;
    assert_eq!(next, Err(PowerError::InvalidState(PowerState::Faulted)));
    let (i2c, _) = recovered.release();
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
    assert_eq!(i2c.pcal[PCAL_OUTPUT1 as usize] & GPIO0_ENABLE, 0);
    assert!(!i2c.events.iter().any(|event| matches!(event,
        Event::Write(PMIC_ADDR, PMIC_UPSEQ0 | PMIC_DWNSEQ0, _))));
    assert!(!i2c.events.iter().any(|event| matches!(event,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, values)
            if values[0] & (OE | VCOM | PWRUP) == (OE | VCOM | PWRUP))));
}
run_test!(retained_power_recovery_never_rearms, retained_power_recovery_never_rearms_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn retained_power_recovery_rejects_unknown_directions_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    let result = power.recover_retained_power().await;
    assert_eq!(result, Err(PowerError::LowVoltageReadbackMismatch));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    assert!(!i2c.events.iter().any(|e| matches!(e, Event::Write(..))));
}
run_test!(retained_power_recovery_rejects_unknown_directions,
    retained_power_recovery_rejects_unknown_directions_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn late_good_read_cannot_enable_vcom_or_oe_body() {
    let clock = Rc::new(Cell::new(0));
    let mut i2c = FakeI2c::new();
    i2c.clock = Some(clock.clone());
    let delay = FakeDelay { clock: Some(clock), ..FakeDelay::default() };
    let mut power = Inkplate5v2Power::new(i2c, delay);
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    // Artificially slow transactions make the first all-good reading
    // arrive after the deadline (including the PWRUP write).
    power.i2c.transaction_ns = 175_000_000;
    let first = power.i2c.events.len();
    let result = power.enable().await;
    assert_eq!(result, Err(PowerError::PowerGoodTimeout(PGOOD_ALL_RAILS)));
    assert_eq!(power.state(), PowerState::Faulted);
    let evidence = power.pmic_fault_snapshot().ramp.unwrap();
    assert_eq!(evidence.stage, RampStage::WaitForPowerGood);
    assert_eq!(evidence.last_pg, Some(PGOOD_ALL_RAILS));
    assert_eq!(evidence.last_pgood_pin, None);
    assert!(evidence.first_all_good_us.unwrap() >= 500_000);
    let (i2c, _) = power.release();
    assert!(!i2c.events[first..].iter().any(|event| matches!(event,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, values) if values[0] & (OE | VCOM) != 0)));
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
}
run_test!(late_good_read_cannot_enable_vcom_or_oe, late_good_read_cannot_enable_vcom_or_oe_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn shutdown_deadline_counts_i2c_time_body() {
    let clock = Rc::new(Cell::new(0));
    let mut i2c = FakeI2c::new();
    i2c.clock = Some(clock.clone());
    let delay = FakeDelay { clock: Some(clock), ..FakeDelay::default() };
    let mut power = Inkplate5v2Power::new(i2c, delay);
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    power.i2c.transaction_ns = 10_000_000;
    power.i2c.stuck_high_after_shutdown = true;
    let first = power.i2c.events.len();
    let result = power.disable().await;
    assert_eq!(result, Err(PowerError::DischargeTimeout(PGOOD_ALL_RAILS)));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    let polls = i2c.events[first..].iter().filter(|e|
        matches!(e, Event::Read(PMIC_ADDR, PMIC_PWRGOOD, _))).count();
    assert!(polls < 30, "too many shutdown PG reads: {polls}");
    assert!(!i2c.events[first..].iter().any(|e|
        matches!(e, Event::Write(PMIC_ADDR, PMIC_ENABLE, _))));
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
}
run_test!(shutdown_deadline_counts_i2c_time, shutdown_deadline_counts_i2c_time_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn boot_preflight_contains_retained_active_state_body() {
    let mut original = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    original.initialize().await.unwrap();
    original.configure_clock_gate().await.unwrap();
    original.enable().await.unwrap();
    let (mut i2c, _) = original.release();
    i2c.events.clear();
    let mut recovered = Inkplate5v2Power::new(i2c, FakeDelay::default());
    let result = recovered.boot_preflight().await;
    assert_eq!(result, Err(PowerError::RetainedPowerContained));
    assert_eq!(recovered.state(), PowerState::Faulted);
    let (i2c, _) = recovered.release();
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
    assert_eq!(i2c.pcal[PCAL_OUTPUT1 as usize] & GPIO0_ENABLE, 0);
}
run_test!(boot_preflight_contains_retained_active_state, boot_preflight_contains_retained_active_state_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn clean_boot_preflight_never_writes_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.boot_preflight().await.unwrap();
    assert_eq!(power.state(), PowerState::Uninitialized);
    let (i2c, _) = power.release();
    assert!(!i2c.events.iter().any(|e| matches!(e, Event::Write(..))));
}
run_test!(clean_boot_preflight_never_writes, clean_boot_preflight_never_writes_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn standby_sequencer_writes_only_volatile_order_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    let programmed = power.check_standby_sequencer().await.unwrap();
    assert_eq!(programmed, [0xe4, 0x55, 0x1b, 0x20]);
    let factory = power.idle_pmic_snapshot().unwrap();
    assert_eq!(factory.configured_vcom_mv(), -3000);
    assert_eq!(factory.upseq0, 0);
    assert_eq!(factory.dwnseq0, 0);
    let snapshot = power.inspect_expander().await.unwrap();
    assert_eq!(snapshot.direction_port0 & ALL_CONTROL, PANEL_CONTROL);
    assert_eq!(snapshot.input_port0 & (PMIC_CONTROL | PWR_GOOD_PIN), 0);
    assert!(!snapshot.clock_enabled());
    let (i2c, _) = power.release();
    let writes: Vec<_> = i2c.events.iter().filter_map(|event| match event {
        Event::Write(PMIC_ADDR, reg, values) => Some((*reg, values.as_slice())),
        _ => None,
    }).collect();
    assert_eq!(writes, [(PMIC_UPSEQ0, &[0xe4, 0x55][..]),
        (PMIC_DWNSEQ0, &[0x1b, 0x20][..])]);
    assert!(!i2c.events.iter().any(|event| matches!(event,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, values)
            if values[0] & (OE | GMOD | SPV | PWRUP | VCOM) != 0)));
}
run_test!(standby_sequencer_writes_only_volatile_order, standby_sequencer_writes_only_volatile_order_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn standby_sequencer_write_failure_contains_power_body() {
    let mut i2c = FakeI2c::new();
    i2c.fail_sequence_write_once = true;
    let mut power = Inkplate5v2Power::new(i2c, FakeDelay::default());
    let result = power.check_standby_sequencer().await;
    assert_eq!(result, Err(PowerError::I2c(FakeError)));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    assert_eq!(i2c.pcal[PCAL_OUTPUT0 as usize] & ALL_CONTROL, 0);
    assert_eq!(i2c.pcal[PCAL_OUTPUT1 as usize] & GPIO0_ENABLE, 0);
    assert!(!i2c.events.iter().any(|event| matches!(event,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, values)
            if values[0] & (OE | GMOD | SPV | PWRUP | VCOM) != 0)));
}
run_test!(standby_sequencer_write_failure_contains_power,
    standby_sequencer_write_failure_contains_power_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn logic_supply_precedes_idle_and_rail_requests_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    let start = power.i2c.events.len();
    power.enable_logic_supply().await.unwrap();
    assert_eq!(power.state(), PowerState::LogicReady);
    assert_eq!(power.i2c.physical_controls(), WAKEUP);
    power.enable_after_logic().await.unwrap();
    let (i2c, _) = power.release();
    let events = &i2c.events[start..];
    let logic = events.iter().position(|e| matches!(e,
        Event::Read(PMIC_ADDR, PMIC_ENABLE, V3P3_ENABLE))).unwrap();
    let signal = events.iter().position(|e| matches!(e,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, v) if v[0] & (GMOD | SPV) != 0)).unwrap();
    let hv = events.iter().position(|e| matches!(e,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, v) if v[0] & PWRUP != 0)).unwrap();
    assert!(logic < signal && signal < hv);
}
run_test!(logic_supply_precedes_idle_and_rail_requests, logic_supply_precedes_idle_and_rail_requests_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn partial_power_wedge_never_enables_or_retries_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.i2c.wedge_on_pwrup = true;
    let start = power.i2c.events.len();
    let result = power.enable().await;
    assert_eq!(result, Err(PowerError::PowerGoodTimeout(0xa0)));
    assert_eq!(power.state(), PowerState::Faulted);
    let evidence = power.pmic_fault_snapshot();
    let partial = evidence.partial_power.unwrap();
    assert_eq!(partial.power_good, 0xa0);
    assert_eq!(partial.enable, Some(0x20));
    assert_eq!(evidence.int1, Some(0));
    assert_eq!(evidence.int2, Some(0));
    let retry = power.enable().await;
    assert_eq!(retry, Err(PowerError::InvalidState(PowerState::Faulted)));
    let (i2c, _) = power.release();
    assert!(i2c.partial_power_wedge);
    assert_eq!(i2c.physical_controls(), 0);
    assert!(!i2c.events[start..].iter().any(|e| matches!(e,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, v) if v[0] & (VCOM | OE) != 0)));
    assert!(!i2c.events[start..].iter().any(|e| matches!(e,
        Event::Write(PMIC_ADDR, PMIC_ENABLE, v) if v[0] == 0)));
}
run_test!(partial_power_wedge_never_enables_or_retries, partial_power_wedge_never_enables_or_retries_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn partial_power_during_shutdown_is_not_idle_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    power.initialize().await.unwrap();
    power.configure_clock_gate().await.unwrap();
    power.enable().await.unwrap();
    power.i2c.partial_power_wedge = true;
    let start = power.i2c.events.len();
    let result = power.disable().await;
    assert_eq!(result, Err(PowerError::DischargeTimeout(0xa0)));
    assert_eq!(power.state(), PowerState::Faulted);
    assert_eq!(power.pmic_fault_snapshot().partial_power.unwrap().enable, Some(0x20));
    let (i2c, _) = power.release();
    assert_eq!(i2c.physical_controls(), 0);
    assert!(!i2c.events[start..].iter().any(|e| matches!(e,
        Event::Write(PMIC_ADDR, PMIC_ENABLE, _))));
}
run_test!(partial_power_during_shutdown_is_not_idle, partial_power_during_shutdown_is_not_idle_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn logic_only_check_releases_without_hv_body() {
    let mut power = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    let ready = power.check_logic_supply().await.unwrap();
    assert_eq!(ready.input_port0 & ALL_CONTROL, WAKEUP);
    assert!(!ready.pgood_pin_high());
    assert!(!ready.clock_enabled());
    assert_eq!(power.state(), PowerState::Idle);
    let final_snapshot = power.inspect_expander().await.unwrap();
    assert_eq!(final_snapshot.direction_port0 & ALL_CONTROL, PANEL_CONTROL);
    assert!(!final_snapshot.clock_enabled());
    let (i2c, _) = power.release();
    let writes: Vec<_> = i2c.events.iter().filter_map(|event| match event {
        Event::Write(PMIC_ADDR, PMIC_ENABLE, values) => Some(values[0]),
        _ => None,
    }).collect();
    assert_eq!(writes, [V3P3_ENABLE, 0]);
    assert!(!i2c.events.iter().any(|event| matches!(event,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, values)
            if values[0] & (PWRUP | VCOM | OE | GMOD | SPV) != 0)));
    assert!(!i2c.events.iter().any(|event| matches!(event,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT1, values)
            if values[0] & GPIO0_ENABLE != 0)));
}
run_test!(logic_only_check_releases_without_hv, logic_only_check_releases_without_hv_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn logic_only_check_contains_ambiguous_enable_write_body() {
    // Determine the write index from a successful trace, so adding a
    // preflight transaction cannot silently change the injected fault.
    let mut good = Inkplate5v2Power::new(FakeI2c::new(), FakeDelay::default());
    good.check_logic_supply().await.unwrap();
    let (i2c, _) = good.release();
    let write_index = i2c.events.iter().filter(|event| matches!(event, Event::Write(..)))
        .position(|event| matches!(event,
            Event::Write(PMIC_ADDR, PMIC_ENABLE, v) if v[0] == V3P3_ENABLE))
        .unwrap() + 1;
    let mut fake = FakeI2c::new();
    fake.fail_after_write_attempt = Some(write_index);
    let mut power = Inkplate5v2Power::new(fake, FakeDelay::default());
    assert_eq!(power.check_logic_supply().await, Err(PowerError::I2c(FakeError)));
    assert_eq!(power.state(), PowerState::Faulted);
    let (i2c, _) = power.release();
    assert_eq!(i2c.physical_controls(), 0);
    assert_eq!(i2c.pmic[PMIC_ENABLE as usize], 0);
    assert!(!i2c.events.iter().any(|event| matches!(event,
        Event::Write(EXPANDER_ADDR, PCAL_OUTPUT0, v)
            if v[0] & (PWRUP | VCOM | OE | GMOD | SPV) != 0)));
}
run_test!(logic_only_check_contains_ambiguous_enable_write,
    logic_only_check_contains_ambiguous_enable_write_body);

