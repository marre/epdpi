# Inkplate 5 Gen 2 physical bring-up record

## Maintainer-reported results, 2026-11-25

One classic ESP32 Inkplate 5 Gen 2 unit. Recovery (flash and restore) was
reported successful before the diagnostic tests. These are serial log
observations, not voltage or waveform measurements. No high-voltage
activation was requested by either diagnostic.

### Independent read-only diagnostic

Three consecutive snapshots were identical:

```text
INPUT0=00 INPUT1=04
OUTPUT0=FF OUTPUT1=FF
CONFIG0=FF CONFIG1=FF
Physical PWR_GOOD=LOW
```

All expander pins were inputs and the physical PMIC control pins read low.
No configuration writes were made by this diagnostic.

### Single-cycle low-voltage preparation and shutdown

```text
Read-only power-entry preflight passed.
Low-voltage preparation succeeded; panel HV remains LOCKED.
TPS65186 standby: REVID=0x66 ENABLE=0x00 PG=0x00 VADJ=0x03
Factory VCOM=-2520 mV (configured, not measured); VCOM1=0xFC VCOM2=0x00
Factory sequencer UP=E4/55 DOWN=1E/E0
Panel GPIO shutdown complete; HV never enabled.
PCAL INPUT0=0x00 OUTPUT0=0xC0 DIR0=0xC7
PCAL OUTPUT1=0xFE DIR1=0xFE; PWR_GOOD=LOW CLOCK_GATE=OFF
```

Final snapshots were stable. The final expander direction/latch values
match the expected shutdown configuration. The factory VCOM and sequencer
bytes are retained as reference observations for this unit, not global
constants for other panels. The single-cycle firmware did not write PMIC
calibration or sequencer registers.

## Repeated low-voltage test, 2026-11-25

Maintainer reported a complete 100-cycle run using the explicit
`low-voltage-cycles` firmware. No reboot between cycles, no failures,
and no requests to enable HV or send display data. The fresh PMIC
standby snapshot was identical across all 100 cycles, including the
previously recorded VCOM and sequencer settings.

| Register | Prepared | Released |
| --- | --- | --- |
| PCAL INPUT0 | 0x00 | 0x00 |
| PCAL OUTPUT0 | 0xC0 | 0xC0 |
| PCAL DIR0 | 0xC0 | 0xC7 |
| PCAL OUTPUT1 | 0xFF | 0xFE |
| PCAL DIR1 | 0xFE | 0xFE |
| PWR_GOOD | LOW | LOW |
| Clock gate | ON | OFF |

| Software timing | Prepare | Shutdown |
| --- | --- | --- |
| First cycle | 34688 us | 15403 us |
| All cycles, minimum | 30478 us | 15136 us |
| All cycles, maximum | 34688 us | 15403 us |
| Cycles 3 through 100, range | 30478-30483 us | 15136-15141 us |

```text
PASS cycle 100/100: prep=30479 us shutdown=15137 us
PASS: 100/100 low-voltage cycles; PMIC configuration unchanged; HV never enabled.
Preparation min/max: 30478/34688 us; shutdown min/max: 15136/15403 us
Panel GPIO shutdown complete; no further cycles.
PCAL INPUT0=0x00 OUTPUT0=0xC0 DIR0=0xC7
PCAL OUTPUT1=0xFE DIR1=0xFE; PWR_GOOD=LOW CLOCK_GATE=OFF
```

The final snapshot was stable across repeated serial reports. The test
exercised initialization, repeated rearm, fresh standby reads, clock gate
configuration and release. Its software timings do not measure energized
rail ramps or discharge, and readback does not establish electrical high-Z.

## PMIC standby sequencer test, 2026-11-25

Maintainer reported a successful `pmic-standby-check` run with the
20 ms HAL software transaction timeout configured. The observed diagnostic
bootloader was ESP-IDF v6.1-829-g9a97f6c54ec, ESP32 revision v3.1,
4 MB flash, DIO at 40 MHz. The experimental factory app booted at
0x10000 (length 0x3f0000). This identifies the current experimental
image layout, not the original vendor firmware's partition table.

```text
Mode: PMIC STANDBY SEQUENCER CHECK; HV LOCKED
Volatile sequencer verified: UP=E4/55 DOWN=1B/E0
TPS65186 standby: REVID=0x66 ENABLE=0x00 PG=0x00 VADJ=0x03
Factory VCOM=-2520 mV (configured, not measured); VCOM1=0xFC VCOM2=0x00
Factory sequencer UP=E4/55 DOWN=1E/E0
PASS: factory standby configuration restored; no HV, VCOM or OE request.
PCAL INPUT0=0x00 OUTPUT0=0xC0 DIR0=0xC7
PCAL OUTPUT1=0xFE DIR1=0xFE; PWR_GOOD=LOW CLOCK_GATE=OFF
```

Four final snapshots agreed. The volatile write/readback and subsequent
factory reload are now verified on this unit. The factory delay and VCOM
bytes match the previous tests. No powered rail operation or scanline was
requested. Both [source CI](https://github.com/marre/epdpi/actions/runs/45690571489)
and [firmware CI](https://github.com/marre/epdpi/actions/runs/45690571532)
passed for the tested branch revision c45bbece4c4be7fae44edbcb3088dd2e5ef1c095.

## Next gate

All planned standby-only physical checks have passed on this unit.
Review the ED052TC4 electrical power sequencing constraints before
implementing a separately gated powered PMIC diagnostic. A powered test
without scanning must still respect all panel rail, idle-signal and
VCOM requirements; OE low alone does not establish that it is safe.
The diagnostic must have explicit one-shot authorization, bounded
execution, fault cleanup and no automatic restart or DMA activity.

Physical I2C fault/reset containment, electrical high-Z, actual HV
ramp/discharge, and panel timing remain unverified. The HAL I2S start
stall remains a blocker for scanning. No HV activation is authorized by
this record; the existing interlock remains in place.

Follow-up source review selected the panel-specific E4/1E sequence instead of the vendor E4/1B override, and added a logic-supply settling dwell. The earlier E4/1B diagnostic result is retained as historical evidence, not the current expected programmed order. No energized operation has been tested. See the PMIC hardening notes.

2026-11-26 historical review restores the previously tested vendor E4/1B
baseline provisionally and corrects direct/expander signal ordering before
logic supply. Low-voltage SPH is now low. New physical tests are pending;
the earlier 100-cycle result applies to the previous SPH-high preparation.
See PMIC hardening notes for issue #297 and outstanding analogue constraints.

## Logic supply and repeated preparation, 2026-12-06

The maintainer reported two more runs on the same board using the
`7549047` build instructions:

- `pmic-logic-check` passed. The captured logic-only state was ENABLE=20,
  PG=00, PCAL INPUT0=08 / OUTPUT0=C8 / DIR0=C0, PWR_GOOD low and the clock
  gate off. Shutdown returned ENABLE=00 and PG=00; factory VCOM remained
  configured at -2520 mV and the factory sequencer returned to E4/55 and
  1E/E0. The whole diagnostic took 700982 us.
- The second `low-voltage-cycles` run passed 100/100 with the current
  SPH-low preparation. Preparation took 31192–35533 us and shutdown
  15444–15737 us. The PMIC snapshot remained unchanged.

Both runs ended with stable released snapshots: PCAL INPUT0=00 /
OUTPUT0=C0 / DIR0=C7 and OUTPUT1=FE / DIR1=FE. PWR_GOOD remained low
and the clock gate was off. These are digital observations on one board.
Rail voltages, analogue discharge and the physical clock waveform remain
unmeasured.

## First armed panel bias attempt, 2026-12-06

The maintainer ran the `pmic-bias-check` image built from `2f57384`.
The run stopped at `PowerGoodTimeout(250)`. The last PMIC status
value was `0xFA`, which has all monitored converter status bits set.
The log did not record when that value was read, the last physical
PWR_GOOD input, or how far verification had progressed. The interrupt
reads reported INT1=00 and INT2=00.

Shutdown returned the generic `Faulted` status. That image reused the
ramp fault latch as a shutdown status, so the log could not distinguish
a successfully checked shutdown from an unknown shutdown. There were
no final shutdown readbacks in the log. This run does not pass the
powered hardware check. Fully remove board power before further USB
diagnostics and leave the bias command unarmed while investigating.

## Second armed panel bias attempt, 2026-12-06

The `06c2bf6` image passed the unarmed boot test, then timed out during
`CheckPhysicalPowerGood` on a separate armed boot. The PMIC first
reported all six status bits high (`PG=0xFA`) 34507 us after the PWRUP
request. The last PCAL P0.7 sample was low and VCOM activation was not
reached. Ramp elapsed time was 510101 us, including the logic precheck.
INT1=00 and INT2=00 were captured. Shutdown readbacks passed with
PWR_GOOD low and the clock gate off.

The [V1.1.0 PCB](https://github.com/SolderedElectronics/Soldered-Inkplate-5-Gen2-hardware-design/blob/7450a321c3beac884dd3053d08eb61ed80828e30/CAD/V1.1.0/Soldered%20Inkplate%205%20Gen2.kicad_pcb)
connects PWR_GOOD only to U1 pin 24, U10 pin 8 (P0.7) and TP40.
There is no discrete pull-up on that net. The TPS65186 output is
open-drain. The follow-up bias image enables the documented PCAL6416A
internal pull-up on P0.7 and verifies that the awake PMIC holds it
low with the bias rails off. It still requires both PG and PWR_GOOD
for readiness. This explains a plausible failure mechanism, pending a
supervised run with the pull-up enabled.

## Bias readiness with the internal pull-up, 2026-12-06

The `6853108` image observed PMIC `PG=0xFA` and physical PWR_GOOD high.
The bias-ready sample was ENABLE=3F, INPUT0=BE, OUTPUT0=FE, DIR0=C0.
The PMIC first reported all converter status bits set at 34426 us.
No scans ran. The run failed overall with `LowVoltageReadbackMismatch`
during expander pin release, after the awake PMIC shutdown sequence had
returned success. That image omitted the final expander snapshot on error.

The next image keeps the diagnostic pull-up through the awake shutdown
checks, then restores the previous P0.7 pull before PMIC sleep. It logs
the final expander registers on a shutdown error and separately reports
whether the awake shutdown checks passed. The exact pin release mismatch
on the physical board remains unknown.

## First complete panel bias cycle, 2026-12-06

The maintainer's board passed the supervised one-shot bias diagnostic using
the pull-restoration build (`bc43685`). The first all-good PMIC reading
occurred 34421 us after PWRUP. At bias readiness ENABLE=3F, PG=FA and
physical PWR_GOOD was high. The ramp took 60335 us. OE remained low and
the firmware sent no scanlines.

Awake shutdown verification passed. The final PCAL snapshot was INPUT0=00,
OUTPUT0=C0, DIR0=C7, OUTPUT1=FE, DIR1=FE, with PWR_GOOD low and the clock
gate off. INT1 and INT2 both read zero. The firmware reported PASS and halted.
This demonstrates one digitally verified bias cycle on this board. Analogue
rail timing and visible refresh remain unverified.

## Isolated I2S1 DMA with the pinned HAL, 2026-12-06

The `f36d7a5` low-voltage image passed all 100 preparation and shutdown
cycles after the HAL update. Preparation took 31260–36041 us and shutdown
15491–15872 us. The PMIC snapshot remained unchanged, and the final PCAL
snapshots showed PWR_GOOD low and the clock gate off.

The separate `142a0b5` image then completed all 100 transfers of 336 bytes
on the same classic ESP32 using esp-hal revision
`7d89defe15b838fd0171f168c84c5d684748b65a`. No error or watchdog reset
was reported. The longest call to the scanline transmitter took 317 us,
including packing, DMA startup and transfer completion.

The test kept the I2S clock and data unrouted and made no panel power or
GPIO writes. It exercises internal transfer completion on one board.
Physical clock and data timing, the panel control sequence during a row,
and visible refresh remain to be validated.

## Logic-only routed board row, 2026-12-06

The `717db98` image passed one armed 336-byte row using the board's I2S
clock/data routes and SPH, CKV and LE controls. The app requested only
the logic supply and kept OE inactive. No vertical scan was requested.
Shutdown verification passed, with PCAL INPUT0=00, OUTPUT0=C0, DIR0=C7,
OUTPUT1=FE and DIR1=FE. PWR_GOOD was low and the clock gate was off.

The pass confirms software completion with the board pins routed. At the
[pinned HAL revision](https://github.com/esp-rs/esp-hal/blob/7d89defe15b838fd0171f168c84c5d684748b65a/esp-hal/src/i2s/parallel.rs#L444),
`send()` still resets TX and its FIFO, prepares and starts DMA, and
waits for the FIFO before starting TX. On this path all of that follows
SPH assertion. The FIFO wait has no software deadline inside the HAL.
The watchdog is a recovery limit, not a row timing bound. The physical
SPH-to-XCL interval, XCL waveform and end-of-row timing remain unmeasured.

## Prepared-start routed row, 2026-12-06

The `0e55994` image reported the prepared-start banner and completed one
armed row with the panel logic supply enabled, OE inactive and no bias
request. The DMA and FIFO priming deadline did not trip. Shutdown
verification passed. Final readbacks were INPUT0=00, OUTPUT0=C0, DIR0=C7,
OUTPUT1=FE and DIR1=FE, with PWR_GOOD low and the clock gate off.

This run exercises the reordered start on hardware. It leaves the
physical clock waveform, data ordering and end-of-row timing unmeasured.
No vertical scan or visible refresh was attempted.

## Full monochrome dry waveform, 2026-12-06

The `a31a08a` image completed all 53 passes (38,160 rows) with the
prepared-start transport and logic supply only. Pass times were
95,505–95,963 us. Total scan time, including between-pass checks, was
5,386,176 us. Shutdown passed. Final PCAL readbacks were INPUT0=00,
OUTPUT0=C0, DIR0=C7, OUTPUT1=FE and DIR1=FE, with PWR_GOOD low and the
clock gate off.

The pass time works out to about 133 us per row averaged over the whole
pass. It includes vertical start, row control, transfer work and the
inter-pass delay. At the configured 16 MHz, 336 samples would account
for 21 us per row on the wire if the clock behaves as expected. Split
the software timing into row packing, DMA/FIFO priming, TX completion
and row latch before using this cadence for a powered refresh. Neither
the effective pin clock nor the time the panel would see each drive
state was measured by this run.

## Per-row timing of the monochrome dry waveform, 2026-12-06

The instrumented `f820f0b` image completed all 38,160 rows. Pass times
were 114,976–115,549 us, with a total of 6,418,923 us. Bias was never
requested and shutdown readbacks passed. This run adds timestamp and
aggregation overhead relative to the earlier 5,386,176 us run.

| Phase | Total (us) | Mean per row (us) | Maximum (us) |
| --- | ---: | ---: | ---: |
| Pack and set length | 2,681,317 | 70.3 | 134 |
| DMA/FIFO priming | 658,715 | 17.3 | 189 |
| SPH/CKV hook to observed TX idle | 1,080,081 | 28.3 | 92 |
| Reclaim | 274,542 | 7.2 | 55 |
| Latch | 852,404 | 22.3 | 55 |

Another 871,864 us fell outside the measured row phases. Per-row packing
was the largest measured cost. The next image packs the templates once
per pass group, separately measuring the copy into the DMA buffer as
`stage`. The timing run measured software boundaries and did not verify
physical edge timing.

## Prepacked monochrome dry waveform, 2026-12-06

The `1590859` image completed all 38,160 rows in 4,174,387 us, down
from 6,418,923 us with per-row packing. Pass times were 72,597–73,168 us.
The staging phase took 290,400 us total (7.6 us per row) versus
2,681,317 us (70.3 us per row) for the former packing phase.

| Phase | Total (us) | Mean per row (us) | Maximum (us) |
| --- | ---: | ---: | ---: |
| Stage | 290,400 | 7.6 | 16 |
| DMA/FIFO priming | 796,855 | 20.9 | 184 |
| SPH/CKV hook to observed TX idle | 1,081,349 | 28.3 | 93 |
| Reclaim | 278,656 | 7.3 | 51 |
| Latch | 852,683 | 22.3 | 54 |

Another 874,444 us fell outside the measured row phases. Bias was never
requested. Shutdown readbacks passed with PWR_GOOD low and the clock
gate off. The pinned HAL defaults to 80 MHz on ESP32. The 240 MHz dry
image compares CPU overhead while using the same requested I2S rate
and waveform.

## 240 MHz monochrome dry waveform, 2026-12-06

The `e024129` image completed all 38,160 rows in 2,283,244 us.
Pass times were 37,267–37,854 us. Phase totals for stage, priming, TX,
reclaim and latch were 95,420, 324,673, 896,900, 76,614 and 356,236 us.
Another 533,401 us fell outside the measured phases. No bias was
requested and shutdown readbacks passed. The first visible refresh uses
this CPU setting and the same prepared-start monochrome waveform.

## First visible monochrome refresh, 2026-12-06

The `733e58a` image completed one armed 53-pass monochrome refresh
at 240 MHz. The maintainer observed the intended four fields: black
then white on the top row, white then black on the bottom row. This
confirmed the complete visible diagnostic on the tested board.

The scan transferred 38,160 rows in 2,251,150 us, with pass times of
36,482–37,002 us. Stage, priming, TX, reclaim and latch phase totals
were 82,886, 286,973, 899,011, 103,175 and 271,905 us. Another
607,200 us fell outside the measured row phases. The firmware reported
verified shutdown. Final readbacks were INPUT0=00, OUTPUT0=C0, DIR0=C7,
OUTPUT1=FE and DIR1=FE, with PWR_GOOD low and the clock gate off.

This records one visible full refresh from the fixed diagnostic.
Repeatability, fine pixel ordering, grayscale and partial refresh remain
untested here. The general display API still denies power-on.

## First visible grayscale refresh, 2026-12-06

The `f301300` image completed the armed Christmas illustration at
240 MHz. The maintainer reported that the image looked good. This
confirms one visible full-screen grayscale refresh on the tested board.
The artwork uses all eight target levels. The report did not separately
assess whether each neighboring pair of levels was distinguishable.

All 58 passes and 41,760 rows finished in 2,845,373 us, with pass times
of 37,592–72,541 us. Stage, priming, TX, reclaim and latch totals were
122,912, 314,092, 968,189, 115,571 and 318,965 us. Another 1,005,644 us
fell outside the measured phases. Shutdown verified with final PCAL
readbacks INPUT0=00, OUTPUT0=C0, DIR0=C7, OUTPUT1=FE and DIR1=FE,
PWR_GOOD low and the clock gate off.
