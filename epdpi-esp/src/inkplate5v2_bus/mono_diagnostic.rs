//! Logic-only rehearsal of Soldered's Inkplate5V2 `display1b()` waveform.

use super::{
    I2c, Inkplate5v2Bus, Inkplate5v2BusError, Inkplate5v2ControlPin, Inkplate5v2Dma,
    INKPLATE5V2_ROW_BYTES, INKPLATE5V2_ROWS, PowerDelay,
};

const PIXEL_BYTES: usize = INKPLATE5V2_ROW_BYTES - 16;
type Row = [u8; INKPLATE5V2_ROW_BYTES];

#[derive(Clone, Copy)]
enum Pass {
    Uniform(u8),
    Checkerboard { white: u8 },
}

// Source: Soldered Inkplate-Arduino-library 5d2e310, EPDDriver::display1b.
// The values are four repeated 2-bit drive commands in each pixel byte.
const PASSES: [(Pass, usize); 11] = [
    (Pass::Uniform(0xaa), 1),
    (Pass::Uniform(0x55), 11),
    (Pass::Uniform(0x00), 1),
    (Pass::Uniform(0xaa), 11),
    (Pass::Uniform(0x00), 1),
    (Pass::Uniform(0x55), 11),
    (Pass::Uniform(0x00), 1),
    (Pass::Uniform(0xaa), 11),
    (Pass::Checkerboard { white: 0xff }, 3),
    (Pass::Checkerboard { white: 0xaa }, 1),
    (Pass::Uniform(0x00), 1),
];

impl Pass {
    fn rows(self) -> [Row; 2] {
        let mut rows = [[0; INKPLATE5V2_ROW_BYTES]; 2];
        for (index, row) in rows.iter_mut().enumerate() {
            match self {
                Self::Uniform(code) => row[..PIXEL_BYTES].fill(code),
                Self::Checkerboard { white } => {
                    let [left, right] = if index == 0 { [0x55, white] } else { [white, 0x55] };
                    let (left_half, right_half) = row[..PIXEL_BYTES].split_at_mut(PIXEL_BYTES / 2);
                    left_half.fill(left);
                    right_half.fill(right);
                }
            }
        }
        rows
    }
}

/// Timing measured on the CPU around complete passes of the dry waveform.
#[derive(Debug)]
pub struct MonoDryTiming {
    /// Number of completed passes.
    pub passes: usize,
    /// Shortest pass, including vertical start and inter-pass delay.
    pub min_pass_us: u64,
    /// Longest pass.
    pub max_pass_us: u64,
    /// Total scan time, including between-pass checks.
    pub scan_us: u64,
}

type DryResult<I, P, T> = Result<MonoDryTiming, Inkplate5v2BusError<I, P, T>>;

impl<TX: Inkplate5v2Dma, I2C: I2c, DELAY: PowerDelay, P: Inkplate5v2ControlPin>
    Inkplate5v2Bus<TX, I2C, DELAY, P>
{
    /// Run one complete monochrome waveform with logic power only.
    /// The caller must arm the diagnostic and supervise it with a watchdog.
    pub fn check_mono_dry(&mut self) -> DryResult<I2C::Error, P::Error, TX::Error> {
        if self.faulted {
            return Err(Inkplate5v2BusError::Faulted);
        }
        let result = self.run_mono_dry();
        let shutdown = self.shutdown_panel();
        self.faulted = true;
        shutdown.and(result)
    }

    fn run_mono_dry(&mut self) -> DryResult<I2C::Error, P::Error, TX::Error> {
        self.prepare_logic_row_diagnostic()?;
        let started = self.power.now_us();
        let mut timing = MonoDryTiming {
            passes: 0,
            min_pass_us: u64::MAX,
            max_pass_us: 0,
            scan_us: 0,
        };
        for (pass, repeat) in PASSES {
            let rows = pass.rows();
            for _ in 0..repeat {
                self.power.verify_logic_ready(true).map_err(Inkplate5v2BusError::Power)?;
                let start = self.power.now_us();
                self.start_frame_inner()?;
                for y in 0..INKPLATE5V2_ROWS {
                    self.write_row_inner(&rows[usize::from(y >= INKPLATE5V2_ROWS / 2)])?;
                    self.next_row_inner()?;
                }
                self.end_frame_inner()?;
                let elapsed = self.power.now_us().saturating_sub(start);
                timing.passes += 1;
                timing.min_pass_us = timing.min_pass_us.min(elapsed);
                timing.max_pass_us = timing.max_pass_us.max(elapsed);
                // Return SPV low for the logic-only power readback before the
                // next pass. It stays low in the final prepared state as well.
                self.power.set_spv(false).map_err(Inkplate5v2BusError::Power)?;
            }
        }
        self.power.verify_logic_ready(true).map_err(Inkplate5v2BusError::Power)?;
        timing.scan_us = self.power.now_us().saturating_sub(started);
        Ok(timing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monochrome_pattern_uses_both_vendor_drawing_passes() {
        let [top, bottom] = Pass::Checkerboard { white: 0xff }.rows();
        assert_eq!([top[0], top[160], bottom[0], bottom[160]], [0x55, 0xff, 0xff, 0x55]);
        let [top, bottom] = Pass::Checkerboard { white: 0xaa }.rows();
        assert_eq!([top[0], top[160], bottom[0], bottom[160]], [0x55, 0xaa, 0xaa, 0x55]);
        assert_eq!(top[320..], [0; 16]);
    }
}
