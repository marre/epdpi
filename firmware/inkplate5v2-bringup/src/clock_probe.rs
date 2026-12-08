//! Count edges at the ESP32 pads during a single logic-only DMA row.

use esp_hal::{
    gpio::{Flex, InputSignal},
    pcnt::{Unit, channel::{CtrlMode, EdgeMode}},
};
#[cfg(feature = "clock-probe")]
use esp_println::println;

#[cfg(feature = "clock-probe")]
#[derive(Clone, Copy, Debug)]
pub(super) enum ProbeMode {
    Ws,
    Bck,
    BckEof,
    Reference,
    #[cfg(feature = "direct-stop-probe")]
    Repeat,
    #[cfg(feature = "direct-stop-probe")]
    Frame,
}

pub(super) struct Capture([Unit<'static>; 5]);

impl Capture {
    pub(super) fn new(units: [Unit<'static>; 5], sph: &mut Flex<'_>, le: &mut Flex<'_>) -> Self {
        // The I2S transport connects CL and the two data inputs when it arms
        // their pads. The board owns SPH and LE separately.
        sph.set_input_enable(true);
        InputSignal::PCNT1_CTRL_CH0.connect_to(sph);
        le.set_input_enable(true);
        InputSignal::PCNT4_SIG_CH0.connect_to(le);

        let gates = [
            (CtrlMode::Keep, CtrlMode::Keep),     // CL regardless of pin levels
            (CtrlMode::Keep, CtrlMode::Disable),  // CL while SPH is low
            (CtrlMode::Disable, CtrlMode::Keep),  // CL while D0 is high
            (CtrlMode::Disable, CtrlMode::Keep),  // CL while D1 is high
            (CtrlMode::Keep, CtrlMode::Keep),     // LE rising edges
        ];
        for (unit, (low, high)) in units.iter().zip(gates) {
            unit.pause();
            unit.channel0.set_ctrl_mode(low, high);
            unit.channel0.set_input_mode(EdgeMode::Hold, EdgeMode::Increment);
            unit.channel1.set_input_mode(EdgeMode::Hold, EdgeMode::Hold);
            unit.clear();
        }
        Self(units)
    }

    pub(super) fn start(&self) {
        for unit in &self.0 {
            unit.resume();
        }
    }

    pub(super) fn stop(&self) {
        // Freeze all five channels at once. In Reference the clock can
        // continue after DMA EOF, so serial pauses skew the readings.
        esp_hal::peripherals::PCNT::regs().ctrl().modify(|_, w| {
            for index in 0..5 {
                w.cnt_pause_u(index).set_bit();
            }
            w
        });
    }

    #[cfg(any(feature = "direct-stop-probe", all(feature = "direct-clear-dry", not(feature = "direct-clear-powered"))))]
    pub(super) fn sample(&self) -> [i16; 5] {
        self.stop();
        self.0.each_ref().map(|unit| unit.counter.get())
    }

    #[cfg(any(feature = "direct-stop-probe", all(feature = "direct-clear-dry", not(feature = "direct-clear-powered"))))]
    pub(super) fn restart(&self) {
        for unit in &self.0 {
            unit.clear();
        }
        self.start();
    }

    #[cfg(feature = "clock-probe")]
    pub(super) fn report(&self, mode: ProbeMode) {
        self.stop();
        let [cl, sph_low, d0_high, d1_high, le] = self.0.each_ref().map(|unit| unit.counter.get());
        println!("Pad counts ({mode:?}): CL={cl}; CL while SPH low={sph_low}; CL with D0 high={d0_high}; CL with D1 high={d1_high}; LE={le}");
        println!("Sent 320 bytes of 0xAA and 16 bytes of 0x00. Counts are at the ESP32 pads.");
    }
}
