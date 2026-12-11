#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
extern crate std;
use super::*;
use std::vec;
use std::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    Le(bool),
    Ckv(bool),
    Sph(bool),
    Spv(bool),
    Wait(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fault;

#[derive(Default)]
struct Fake {
    events: Vec<Event>,
    fail_on_spv_low: bool,
}

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
impl Inkplate5v2Signals for Fake {
    type Error = Fault;
    async fn set_le(&mut self, high: bool) -> Result<(), Fault> {
        self.events.push(Event::Le(high)); Ok(())
    }
    async fn set_ckv(&mut self, high: bool) -> Result<(), Fault> {
        self.events.push(Event::Ckv(high)); Ok(())
    }
    async fn set_sph(&mut self, high: bool) -> Result<(), Fault> {
        self.events.push(Event::Sph(high)); Ok(())
    }
    async fn set_spv(&mut self, high: bool) -> Result<(), Fault> {
        self.events.push(Event::Spv(high));
        if !high && self.fail_on_spv_low { return Err(Fault); }
        Ok(())
    }
    fn busy_wait_us(&mut self, us: u32) {
        self.events.push(Event::Wait(us));
    }
}

macro_rules! both_modes {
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
async fn vendor_frame_and_row_edges_body() {
    let mut fake = Fake::default();
    idle_before_power(&mut fake).await.unwrap();
    frame_start(&mut fake).await.unwrap();
    row_start(&mut fake).await.unwrap();
    // I2S DMA transfer occurs here, between row_start and row_end.
    row_end(&mut fake).await.unwrap();
    frame_end(&mut fake).await;
    assert_eq!(fake.events, vec![
        Event::Le(false), Event::Sph(false), Event::Ckv(false),
        Event::Ckv(true), Event::Wait(7), Event::Spv(false),
        Event::Wait(10), Event::Ckv(false), Event::Wait(1), Event::Ckv(true),
        Event::Wait(8), Event::Spv(true), Event::Wait(10),
        Event::Ckv(false), Event::Wait(1), Event::Ckv(true), Event::Wait(18),
        Event::Ckv(false), Event::Wait(1), Event::Ckv(true), Event::Wait(18),
        Event::Ckv(false), Event::Wait(1), Event::Ckv(true),
        Event::Sph(false), Event::Ckv(true),
        Event::Sph(true), Event::Ckv(false), Event::Wait(1),
        Event::Le(true), Event::Wait(1),
        Event::Le(false), Event::Wait(1), Event::Wait(230),
    ]);
}
both_modes!(vendor_frame_and_row_edges, vendor_frame_and_row_edges_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn guarded_frame_start_preserves_edges_and_guards_all_four_low_pulses_body() {
    let mut fake = Fake::default();
    frame_start(&mut fake).await.unwrap();
    assert_eq!(fake.events, vec![
        Event::Ckv(true), Event::Wait(7), Event::Spv(false),
        Event::Wait(10), Event::Ckv(false), Event::Wait(1), Event::Ckv(true),
        Event::Wait(8), Event::Spv(true), Event::Wait(10),
        Event::Ckv(false), Event::Wait(1), Event::Ckv(true), Event::Wait(18),
        Event::Ckv(false), Event::Wait(1), Event::Ckv(true), Event::Wait(18),
        Event::Ckv(false), Event::Wait(1), Event::Ckv(true),
    ]);
    let mut failed = Fake { fail_on_spv_low: true, ..Fake::default() };
    assert_eq!(frame_start(&mut failed).await, Err(Fault));
    assert_eq!(failed.events, vec![Event::Ckv(true), Event::Wait(7), Event::Spv(false)]);
}
both_modes!(guarded_frame_start_preserves_edges_and_guards_all_four_low_pulses,
    guarded_frame_start_preserves_edges_and_guards_all_four_low_pulses_body);

#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
async fn expander_failure_stops_frame_sequence_body() {
    let mut fake = Fake { fail_on_spv_low: true, ..Fake::default() };
    assert_eq!(frame_start(&mut fake).await, Err(Fault));
    assert_eq!(fake.events, vec![
        Event::Ckv(true), Event::Wait(7), Event::Spv(false)
    ]);
}
both_modes!(expander_failure_stops_frame_sequence, expander_failure_stops_frame_sequence_body);
