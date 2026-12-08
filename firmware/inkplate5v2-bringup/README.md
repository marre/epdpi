# Inkplate 5 Gen 2 Rust board example and bring-up diagnostics

## Recommended full-refresh build

The native-resolution chart and its inverse completed on one bus on 0e94f96:
first refresh 3,423,613 us (scan 2,492,517 us); second 3,420,636 us
(scan 2,492,975 us). Both completed 58 frames with verified shutdown,
and the framebuffer record was verified before the second ramp and at
completion. The operator judged both images successful.

The normal framebuffer example now builds with the unmodified pinned
esp-hal. From this directory:

```sh
bash build-prepared-row-check.sh library-refresh
espflash flash --monitor target/inkplate5v2-library-christmas.elf
```

Arm `ARM DIRECT LIBRARY CHRISTMAS` or `ARM DIRECT LIBRARY NATIVE`.
The native mode offers a separately armed `ARM DIRECT NATIVE INVERT`
after successful shutdown. The old direct-library-refresh build spelling
is still an alias (with its historical output filename). The separate
comparison-refresh mode retains the old patched-HAL comparisons.
The sections below preserve the chronological diagnostic history;
older patched library-refresh build instructions and ARM LIBRARY
CHRISTMAS commands there are historical, except in comparison-refresh.

The tested blocking driver supports full clear and eight-level grayscale
full refresh. Async, partial refresh and physical signal measurements
remain outside the hardware validation. No power checks, watchdog,
waveform, scan timing or library implementation changed in this
promotion. Historical diagnostics are still present; remove them in a
separate reviewed cleanup rather than changing the proven path at once.


Experimental classic ESP32 WROVER-E (Inkplate 5V2 / ED052TC4) firmware linking
`epdpi-esp`'s real Inkplate board/power implementation.

> Before flashing, follow [the flash backup and ROM recovery procedure](../../docs/inkplate5v2-recovery.md)
> on your actual board first. A successful build does not prove hardware safety.

## Modes

| Mode | Build command | Board behavior |
| --- | --- | --- |
| Default | `cargo build --release --target xtensa-esp32-none-elf -Zbuild-std=core,alloc` | Reads only PCAL6416A registers over I2C, prints snapshots over UART |
| `low-voltage-prep` | Same command with `--features low-voltage-prep` | Performs one preparation/shutdown cycle, including read-only PMIC standby inspection, with HV disabled |
| `low-voltage-cycles` | Same command with `--features low-voltage-cycles` | Runs 100 preparation/shutdown cycles on one bus instance, then stays in the released state |
| `pmic-standby-check` | Same command with `--features pmic-standby-check` | Tests volatile PMIC sequencing writes while awake with all rails disabled; no display GPIO or DMA |
| `pmic-logic-check` | Same command with `--features pmic-logic-check` | Switches on the logic supply for one cycle with display bias off |
| `pmic-bias-check` | Same command with `--features pmic-bias-check` | Experimental one-shot panel bias cycle armed over serial; OE stays low and no scanning runs |

This is intentionally a separate workspace from the independent
`firmware/inkplate5v2-diagnostic`. The first-stage diagnostic does not
link any display library and should remain the safest first firmware test.

The read-only and low-voltage modes leave panel bias off.
`Inkplate5v2Bus::set_power(true)` continues to return `HardwareNotValidated`.
The standby check writes volatile sequencer registers and the logic-only
check exercises ENABLE=20/00. The separate bias build is described below.

The UART is the board's CH340C serial bridge. A 5-second snapshot shows
PCAL input/output levels and configurations, including P0.7 PGOOD and
P1.0 GPIO0 clock-enable state. The logic readback is **not** a voltage
measurement.

The opt-in build performs a **read-only preflight before configuring any
display control outputs or I2S pins**. It rejects asserted physical PGOOD,
an incorrectly configured PGOOD input, or an actively driven PCAL power/control
output (including WAKEUP, GMOD and SPV). Its board library repeats that check
before changing direct GPIO. A failed setup halts rather than retrying. On a dirty boot with a known
configured expander, the opt-in modes attempt shutdown-only containment
before halting. The default image remains strictly read-only.

**Unresolved before scanning:** the HAL's I2S
`send()` start code still has unbounded waits, I2C can stall, and arbitrary
cancellation/reset cannot guarantee cleanup. GPIO high-Z shutdown is
implemented but its electrical behavior remains unmeasured. See the
[PMIC hardening notes](../../docs/inkplate5v2-pmic-hardening.md).

## Isolated I2S1 DMA check

After the low-voltage cycle test passes, use this separate image to exercise
100 transfers of 336 bytes through the pinned HAL on I2S1.
It leaves the I2S clock and data unrouted and makes no panel GPIO, PCAL or
PMIC writes. The serial log checks internal transfer completion only.

Build on Ubuntu from this directory:

```sh
cargo +esp build --release --features dma-check --bin inkplate5v2-dma-check \
  --target xtensa-esp32-none-elf -Zbuild-std=core,alloc
```

Copy `target/xtensa-esp32-none-elf/release/inkplate5v2-dma-check` to Windows as
`inkplate5v2-dma-check.elf`. Flash from PowerShell with the board's COM port:

```powershell
espflash flash --chip esp32 --port COM5 --monitor .\inkplate5v2-dma-check.elf
```

The test starts on a power-on reset and ends with
`PASS: 100/100 isolated I2S1 DMA rows`. If I2S stalls inside the HAL, the
timer-group watchdog resets the ESP32 and the diagnostic reports the reset
reason without starting another run. Save the last row logged and the reset
reason if that happens.

## Logic-only board row check

After the isolated DMA check passes, build with `--features board-row-check
--bin inkplate5v2-bringup`. The app uses the board’s routed I2S clock and data
and the real SPH, CKV and LE row sequence. It enables only the logic supply,
keeps PWRUP, VCOM and OE low, and leaves SPV and GMOD low throughout. This
checks one row, without a vertical scan or a visible refresh.

At the serial prompt, enter `ARM BOARD ROW` within 60 seconds. Expect
`PASS: one board DMA row; bias never requested; shutdown verified.` The app
then halts. A hardware watchdog covers startup, the row and shutdown.
After a reset the diagnostic runs boot preflight, including shutdown-only
containment for recognized retained states. It never retries a row
automatically. Capture the full serial log if it fails or resets.

### Prepared-start variant

This uses the same logic-only one-row diagnostic with a local patch to
the pinned HAL. The patch primes DMA and the TX FIFO while SPH is high,
then changes SPH and CKV immediately before the TX_START register write.
Both startup polls share a 1 ms deadline before the row control edges.
The end-of-row and clock routing paths are unchanged.

On Ubuntu, load the ESP toolchain environment and run
`bash build-prepared-row-check.sh` from this directory. The script fetches
the pinned HAL into a temporary checkout and applies the tracked patch.
Copy `target/inkplate5v2-prepared-row-check.elf` to Windows and flash it
with the same `espflash flash --chip esp32 --port COM5 --monitor` command.
Check for the `Prepared I2S start` banner before entering `ARM BOARD ROW`.
A pass confirms completion and shutdown; serial output cannot establish
the physical SPH-to-clock timing.

### Unpatched direct I2S probe

Build with `bash build-prepared-row-check.sh direct-clock-probe` and flash
`target/inkplate5v2-direct-clock-probe.elf` using the existing recovery
procedure. This build uses the pinned **unmodified** esp-hal. It accepts
only `ARM PROBE REFERENCE`, runs one row with panel bias and OE off,
and prints the same pad counts plus I2S1 register values sampled after the
latch. No powered refresh feature can be combined with this experiment.

The dedicated sender owns FIFO reset, DMA descriptor linking, TX start
and EOF handling. The initialization profile follows Soldered's LCD
mode, divider 5/2, FIFO threshold 1 and channel configuration. HAL
peripheral ownership, clock enabling and DMA allocation are retained.
The existing patched clock-probe build remains available for comparison.

First hardware run (7389453, logic only): CL=1069, SPH-low=509,
D0-high=0, D1-high=319, LE=1; shutdown verified. The register dump
showed CONF1=0x09 and LC_CONF=0xB00, rather than the vendor's 0x08
and 0xA00. The PAC write default introduced TX_PCM_CONF and
OUT_EOF_MODE bits. The follow-up explicitly starts these writes from
zero. The second hardware run (723d579) confirmed CONF1=0x08 and
LC_CONF=0xA00, but measured CL=1444, SPH-low=905, D0-high=0,
D1-high=320 and LE=1. Shutdown was verified again. Matching these
registers is not sufficient to match the vendor's clock window.

The next diagnostic reports cumulative PCNT counts at five row stages:
before DMA start, before TX start, first observed EOF, after the SPH
callback and after stopping the DMA link. The existing final count is
still sampled after the latch. This distinguishes setup clocks, the
TX/EOF interval and software overhead after EOF. The consecutive
counter reads perturb timing slightly; use the stage counts as a
diagnostic rather than a cycle-exact waveform.

The third run (32c38d5) measured CL=1417, SPH-low=575, D0-high=0,
D1-high=319 and LE=1, with shutdown verified. Cumulative CL counts:
before DMA 0, before TX 0, EOF observed 443, after SPH high 575,
after stopping DMA 707. The large tail and changing SPH-low count
suggest software latency and measurement overhead; the location of
the actual hardware EOF edge is not established by these samples.

Build the separate fast comparison using
`bash build-prepared-row-check.sh direct-fast-probe` and flash
`target/inkplate5v2-direct-fast-probe.elf`. Use the same
`ARM PROBE REFERENCE` command. It puts the sender in instruction RAM,
avoids mid-row PCNT samples and reduces timer-poll frequency. It
keeps the register profile, DMA timeout, latch delays, final capture
and logic-only interlocks unchanged. The ordinary direct-clock-probe
remains available to localize delays. Compare repeated boots of both
before deciding how to change the row/latch contract.

The first fast run (e6c7212) measured CL=927, SPH-low=319,
D0-high=0, D1-high=320 and LE=1, with shutdown verified. SPH timing
is now close to the vendor measurement (315), but 608 rising edges
occur after SPH returns high. The capture ends after the latch and
cannot establish how many of those edges precede LE.

Build `bash build-prepared-row-check.sh direct-stop-probe` and flash
`target/inkplate5v2-direct-stop-probe.elf` for an isolated comparison.
The command is again `ARM PROBE REFERENCE`. This sets CONF1.TX_STOP_EN
(readback 0x108 instead of 0x08) to test whether hardware stops the
clock after draining the row. The fast sender, data, DMA EOF handling,
latch delays and shutdown remain unchanged. This is intentionally a
deviation from Soldered, not a validated production configuration.
If the transfer times out or the data/clock counts are truncated, do
not promote it. The original fast probe remains the baseline.

The first stop-probe run (3bf6ff3) measured exactly 336 CL edges,
319 with SPH low, 320 with D1 high, zero with D0 high and one LE.
CONF1 read back 0x108; shutdown was verified. The follow-up explicitly
waits for TX idle after EOF/SPH release with the existing 25 ms
deadline, before latching the row. The same stop-probe binary accepts
`ARM PROBE REPEAT`, a bounded 32-row logic-only test alternating
0xAA, 0x55, 0x00 and 0xFF with 16 zero pad bytes per row.
It validates CL, D0, D1 and LE counts for every row, reports the
SPH-low range and checks shutdown. The panel bias and OE remain off;
no vertical scan start is issued. Counts are at the ESP32 pads and
do not establish bit order or panel-side signal integrity. Re-run
 `ARM PROBE REFERENCE` on a separate boot to compare the idle-wait change.

Hardware run fa68fa8: all 32 rows passed all data/clock/latch count
checks; SPH-low min/max=320/320; shutdown verified. The follow-up
adds `ARM PROBE FRAME` to the same direct-stop-probe image.
It performs the ordinary vertical frame start, exactly 720 rows of
the same alternating patterns, frame settle, SPV return to low and
logic-ready verification before shutdown. PMIC bias and OE remain
off. PCNT counts are checked per row; the summary prints the first
four rows, the first mismatch if any, the SPH range and elapsed frame
time including capture overhead. This is not a powered timing
benchmark. The original 32-row mode is retained.

Compare the results with the vendor probe using the same measurement
window. Register readback and pad counts are necessary but do not prove
electrical equivalence at the panel. Do not energize the display using
this transport until the logic-only results have been reviewed.

### Uninstrumented direct clear, logic only

Hardware run eb516bf: 720/720 rows, zero count mismatches, SPH-low
320/320, 45,872 us including PCNT sampling and settle. Final PGOOD low,
clock gate off. This is ESP32 pad evidence, not a physical voltage or
panel-side signal measurement.

The next diagnostic uses the same automatic-stop direct I2S profile,
with BCK routed to CL and SPH released at DMA EOF. It sends the 48
conditioning frames from ED052TC4::CLEAR_SEQUENCE plus the normal
discharge frame (49 frames, 35,280 rows) without requesting bias or OE.
There is no PCNT capture or per-row timing; only frame boundary timing.
The HAL remains unpatched. The general powered refresh restriction
remains in force.

Build `bash build-prepared-row-check.sh direct-clear-dry` and flash
`target/inkplate5v2-direct-clear-dry.elf` after CI passes. Enter
`ARM DIRECT CLEAR DRY` once. Expect 49 passes, zero row timing samples,
and verified shutdown. The panel image should not change. This is
a timing measurement and a multi-frame transport test, not a powered
clear. A failure is not permission to retry with bias enabled.

Hardware run dd40380: PASS, 49 direct clear dry passes, 0 row timing
samples, min/max 27,028/27,270 us, scan 1,608,848 us. Final PCAL
INPUT0=00 OUTPUT0=C0 DIR0=C7 OUTPUT1=FE DIR1=FE; PGOOD low and
clock gate off. This completes the logic-only multi-frame gate.

### Explicit one-shot powered direct clear

The experimental `direct-clear-powered` build reuses the exact dry
clear sequence, prepacked DMA rows, automatic TX stop, BCK route and
EOF/SPH ordering. It changes only the power path and adds the existing
powered scan deadline (4 s), rail/control readback before each frame
and after the final frame, and the established bias shutdown with awake
PMIC off verification and PGOOD pull restoration. The firmware watchdog
is 8 s, armed only on an explicit command. Ordinary set_power(true)
and general powered refresh features remain unavailable with direct I2S.
There is no automatic retry or arbitrary image command.

After successful CI and review, start from a visible contrasting image
(such as the Christmas image already used for the previous comparison).
Use the verified USB recovery setup, supervise the single run, and do
not repeat on an error or uncertain shutdown. Build and flash:

```sh
bash build-prepared-row-check.sh direct-clear-powered
espflash flash --monitor target/inkplate5v2-direct-clear-powered.elf
```

Enter `ARM DIRECT CLEAR POWERED` once. Expected: 49 completed passes,
zero row timing samples, PGOOD low, clock gate off, awake PMIC off and
shutdown verified. Inspect the resulting white screen for retained
image or unevenness. Report the serial log and visual result. Digital
readbacks and visible success cannot verify actual rail voltages or
panel-side signal integrity. On any failure, stop testing, preserve
the log and disconnect power if shutdown is uncertain.

Hardware run ce9cf5c: PASS, 49 powered passes, frame min/max
27,879/28,114 us, total scan 1,657,356 us, zero row timing samples,
awake PMIC off and shutdown verified. A subsequent clear of the
Christmas image removed all visible traces. The operator perceived
slower flashes and possibly a slightly greyer white than Soldered.
Absolute whiteness remains unquantified. Soldered's earlier uniform
scan measured about 17.45 ms per frame, against 28 ms here.

### Direct eight-shade image and optional timing breakdown

The dedicated `direct-image-powered` build adds two explicitly armed
fixed images, using the existing eight-shade LUT and the same direct
auto-stop sender, 4 s scan deadline and verified bias shutdown. It
does not unlock the general display API. Build and flash after CI and
review pass:

```sh
bash build-prepared-row-check.sh direct-image-powered
espflash flash --monitor target/inkplate5v2-direct-image-powered.elf
```

Per boot choose exactly one command:

| Command | Expected frames |
| --- | ---: |
| `ARM DIRECT GRAYSCALE` | 58 |
| `ARM DIRECT CHRISTMAS` | 58 |
| `ARM DIRECT CLEAR POWERED` | 49 |

First inspect the departure board and its eight-shade ramp, then
reboot and clear without reflashing. Stop on any failure or uncertain
shutdown. No automatic retries.

The separate `direct-clear-dry` build now also accepts
`ARM DIRECT PROFILE DRY`. This runs the same 49-frame sequence without
bias, but records CPU-observed stage, prime, TX, reclaim and latch
times for 35,280 rows. The normal `ARM DIRECT CLEAR DRY` remains
uninstrumented. The profile includes timestamp overhead and must not
be interpreted as physical pin timing. It is intended to identify the
largest software costs before changing clock or gate timing. The
nominal 16 MHz clock takes 21 us for 336 samples, about 15.12 ms of
wire time per frame; the actual pin frequency is not measured.

Hardware run d200d8a: dry profile completed 35,280 rows, total
1,898,784 us, 32,928–33,248 us per frame. Stage/prime/TX/reclaim/latch
totals 103,545/130,915/811,444/37,860/305,033 us. Outside measured
phases 509,987 us (including timestamp overhead). Powered departure
image completed 58 frames, 28,172–62,033 us, 2,288,932 us total,
awake PMIC off and verified shutdown. Operator reports shade 5 white
and shade 6 mottled. Eight distinct shades are not validated.

### Isolate grayscale cadence

The existing ED052TC4 LUT matches Soldered's WAVEFORM3BIT exactly.
Their previously measured drawing frames were ~64 ms, versus
~17.45 ms uniform frames. Our observed 62 ms maximum alone is not
evidence of excessive drawing time relative to that reference.

Both direct image builds now accept `ARM DIRECT BANDS`: eight
full-height bars from physical shade 0 (left) to 7 (right), using
the same nine drawing phases and 48 cleaning frames. All rows
within a frame are identical and prepacked, so this removes
per-row image conversion and provides a spatially uniform test
of the light shades.

First build `direct-image-powered` (existing size-optimized
baseline). After CI and review pass, run the bands once and
record appearance and scan statistics. Then compare a separately
built `direct-image-speed` image using Cargo release opt-level 3
instead of s, with identical waveform, power, I2S clock, latch
delays and explicit arming. Its ELF is
`target/inkplate5v2-direct-image-speed.elf`. Compare the same
command under the same lighting and starting state; clear first
if needed, with a fresh boot for each operation. Stop if scan or
shutdown fails. This is a controlled software optimization
experiment, not a change to the panel's electrical settings.
Absolute white level and the cause of the light-shade defect
remain unverified.

Hardware run e654096, baseline unpaced bands: 58 frames, 27,749–28,022 us,
1,953,189 us total, verified shutdown. Operator saw a uniform slightly
gray image, not eight bands. The departure image had visible features at
~62 ms drawing-frame maximum. Do not proceed to the speed build as the
next test. This is a functional grayscale failure, not a shutdown failure.

After CI and review pass, use the normal `direct-image-powered` build,
not the speed build, for two separately armed runs:

- `ARM DIRECT MONO BANDS`: alternating black and white vertical bars,
  vendor's existing 53-frame monochrome sequence. A spatial control
  independent of the grayscale LUT.
- `ARM DIRECT BANDS PACED`: identical nine drawing-phase bytes to
  `ARM DIRECT BANDS`, but insert a 45 us inter-row gap after the preceding
  row was drained and latched, only in the nine drawing frames. About
  32.4 ms extra per drawing frame approaches the previously exercised
  ~62 ms cadence, with no change to the 48 cleaning frames, I2S register
  settings, latch delays, LUT, PMIC configuration or 4 s scan deadline.
  This is a fixed diagnostic, not a new qualified waveform.

The serial log now includes each of the nine drawing-frame times after
shutdown. Host tests check the DMA-bound first row of every frame,
including all eight bands and the final discharge, for both grayscale
variants. These tests do not establish physical pad timing or actual
rail voltages. Stop on any failure or uncertain shutdown. Record both
visual results and logs. A fresh reboot and explicit arming are required
for each test; no automatic repeat.

Hardware run 625fa9f: mono bands completed 53 passes, min/max
27,641/27,903 us, scan 1,779,267 us, but showed only faint gray bands.
Paced grayscale completed 58 passes, drawing phases 61,223–61,273 us,
scan 2,249,565 us, but showed only faint gray in the middle. Both
verified awake-off shutdown. The optical defect persists independently
of the grayscale LUT and total frame duration. Do not further tune
delays or speed until a transport control is established.

### Patched-HAL transport control

The existing `comparison-refresh` build now offers the exact same
prepacked mono and eight-shade bands as the direct sender, but using
the older patched HAL. No per-row timing instrumentation, no added
pacing, no LUT, PMIC, or row-latch changes. The 240 MHz CPU setting,
four-second scan deadline and eight-second diagnostic watchdog are
retained. Host tests check the first DMA-bound row of each frame.

After CI and review pass, build and flash:

```sh
bash build-prepared-row-check.sh comparison-refresh
espflash flash --monitor target/inkplate5v2-image-comparison.elf
```

First run `ARM HAL MONO BANDS` (53 frames, standard HAL WS route).
After successful shutdown, reboot and run `ARM HAL GRAY BANDS` (58
frames, standard HAL WS route). Report appearance and full logs.
The optional `ARM HAL EOF MONO BANDS` and `ARM HAL EOF GRAY BANDS`
use the HAL BCK route and release SPH at DMA EOF; use those only
if the baseline comparison justifies it. These controls distinguish
the older sender configuration from the new sender, not one register
setting in isolation. If both transports fail, first re-establish
the known-working Soldered optical reference on this board before
further powered experiments. Stop on any failure or uncertain
shutdown. No changes to the previously tested direct sender.

The pinned Soldered 11.2.2 reference artifact (eedd074) was tested
on the same physical board: the operator reports beautiful mono and
gray bands. This establishes normal optical function under the vendor
driver. The patched HAL mono result from 9aad27b was faint bands,
53 passes, 31,927–32,208 us/frame, 2,008,530 us scan, verified
awake-off shutdown. The panel and LUT are therefore not sufficient
explanations for the shared Rust optical failure.

### Vendor GPIO drive strength comparison

Soldered's UtilI2S.cpp::setI2S1pin explicitly sets IO_MUX FUN_DRV=3
on CL and D0..D7. The pinned esp-hal OutputConfig default is
DriveStrength::_20mA (FUN_DRV=2). Both Rust transports use this
default. The direct-image-powered firmware now has a separately
armed `ARM DIRECT MONO DRIVE` command, which selects the vendor
FUN_DRV=3 setting (approximately 40 mA drive class, not a constant
output current) on these nine pins only. It displays the same 53
mono passes as `ARM DIRECT MONO BANDS`. No power settings, LUT,
clock, latch delays or pin mapping are changed. This does not claim
that signal integrity is the cause; an optical comparison is needed.
The original default remains available.

After CI and review pass, flash the ordinary direct-image-powered
build and run `ARM DIRECT MONO DRIVE` once. The existing preflight,
one-shot arming, scan deadline, watchdog and verified shutdown
remain in force. Stop on failure or uncertain shutdown. If contrast
is still poor, do not increase drive strength further; compare
actual row/latch duty cycle and active PMIC register evidence against
the successful vendor reference before another powered change.

The vendor pad drive test on 224ea7c did not restore black bands;
the operator saw only faint remnants of the preceding Soldered
grayscale image. However, the operator reports that
`ARM DIRECT CHRISTMAS` on the previous build looks quite good.
That observation changes the priority: the artwork uses per-row
bitmap conversion and repacking, whereas bands reuse a prepacked
template. Both ultimately stage and transmit the same kind of row.
A complex image looking good does not certify all eight shades.

### Compare identical bands through the artwork path

The `ARM DIRECT BANDS BITMAP` command now uses a normal 640x360
Gray3 source bitmap of the same vertical bands, through the same
lookup and every-second-row packing path as Christmas. It uses
the existing 58-frame sequence, default pad drive and no added
delay. Host tests compare each logical and packed row of every
drawing phase to the prepacked band pattern and check the complete
frame sequence with simulated DMA. No electrical or waveform
changes. After CI and review pass, use the normal
`direct-image-powered` build and arm the new command once.
Record appearance and individual grayscale phase durations.
Compare with the already recorded prepacked and paced results.
If this also fails, use comparative vendor/Rust instrumentation
rather than adjusting drive, bias or waveform blindly.

Hardware result for 9a4220b: ordinary bitmap bands look great
except shade 7, which retained part of the preceding Christmas
image and looked about as gray as shade 4. Shade 7 has nine hold
codes in the vendor LUT. It depends on the initial cleaning cycle
to reach white; drawing cannot repair residual artwork in that
band. This points to incomplete conditioning, not a reason to
modify the shade-7 LUT.

### Clean via the successful bitmap path

`ARM DIRECT BANDS CLEAN BITMAP` keeps the successful bitmap drawing
path and applies its ordinary per-two-row lookup and packing to
the final 23 cleaning frames (11 darken, one hold, 11 lighten).
The first 25 cleaning frames and final discharge are unchanged.
The entire sequence remains exactly 58 frames; host tests compare
the bytes for every row of every pass against the previous bitmap
test and verify fake DMA frame samples. No new voltage, LUT, frame
count, clock, GPIO or latch change. This intentionally changes the
row execution cadence for a complete dark/light cleaning cycle,
not just one polarity. It is an experiment, not a validated drive
duration. Existing four-second scan deadline and watchdog remain
unchanged; stop on timeout or uncertain shutdown. New serial output
reports the 23 cleaning frame timing range and nine drawing frame
durations. After CI and review pass, test once from the current image
and compare whiteness, ghosts and all other shades. If no improvement,
obtain vendor/Rust instrumentation rather than add more frames or
change VCOM.

### Vendor-style uniform scanner (bias off only)

The successful bitmap-clean test on abebdd0 completed 58 frames
in 3,069,046 us with 23 bitmap cleaning frames at 61,447–61,792 us
and drawing frames at 61,903–62,186 us. The operator reported a
beautiful image. Preserve that powered path as the optical baseline.

The separate `ARM VENDOR CLEAR DRY` command builds only in the
bias-off `direct-clear-dry` configuration. It stages the uniform
row and prepares the descriptor once per frame, then directly
loops over 720 rows with vendor automatic TX stop disabled,
DMA EOF releases SPH, DMA link stop, CKV low, and LE high/low
without the extra three 1 us waits. The pin handles remain owned
by the Rust bus. Unlike Soldered, it retains bounded EOF polling,
descriptor-error checking, stops TX at each frame boundary before
buffer reuse, and verifies the logic-only rails between frames.
Existing SPV I2C access and frame-start delays are unchanged.
The generic GPIO pin calls are retained pending measured timing;
no fixed GPIO addresses are assumed. No HV or OE request is
possible through this diagnostic; the scanner is compiled out
of powered builds. No optical claim is made for this variant.

After CI and review pass, build and run:

```sh
bash build-prepared-row-check.sh direct-clear-dry
espflash flash --monitor target/inkplate5v2-direct-clear-dry.elf
```

Arm `ARM VENDOR CLEAR DRY`. Expect 49 logic-only passes, no
bias request and verified shutdown. Compare frame duration with
Soldered's 17.45 ms and the original Rust 27–28 ms. Do not use
this scanner for powered refresh until its timing and safety
have been evaluated. In particular, the vendor LE pulse duration
is not verified against the panel minimum by this test.

Hardware 033be3e: unguarded vendor dry scanner completed 49
frames at 18,742–18,860 us/frame, total scan 1,221,534 us, no
bias and verified shutdown. General, board and vendor CI passed;
Codex reported no major issues on that commit. Frame duration is
within about 8% of the vendor's 17.45 ms. There is no need to
optimize SPV/I2C or replace owned GPIO handles yet.

### Guarded vendor pad check (still bias off)

`ARM VENDOR GUARDED DRY` is the same scanner with the existing
conservative 1 us waits before LE rise, before LE fall and after
LE fall restored. Automatic stop remains disabled, the descriptor
is reused throughout a frame, and the per-row and frame-boundary
stops/checks remain as before. The first four rows of the first
lightening frame (0xAA) sample CL, SPH-low CL, D0/D1-high CL
and LE counts at the MCU pads using PCNT. Capture stops after
four rows. The timing range includes this small instrumentation
overhead; the remaining frames are not sampled. Free-running CL
outside SPH can affect total counts; compare SPH-low and LE
counts especially. These are digital counts, not measured
pulse widths, panel-side waveforms, or optical validation.

Run the same direct-clear-dry firmware, once, with
`ARM VENDOR GUARDED DRY` after CI/review. Report the four rows,
frame timing and shutdown. Expected 49 bias-off frames and
one LE rise per sampled row. Do not treat a scan PASS alone as
electrical equivalence. The new scanner remains compiled out of
powered builds. The existing bitmap-clean powered path is intact.

### Guarded vendor-style powered clear

Hardware dea2e37: four first-frame AA rows had CL counts
431/462/473/462, SPH-low 319 each, D0-high 0, D1-high 320
and LE=1 each. All 49 logic-only passes completed at
23,348–23,467 us/frame, total 1,456,775 us, with bias never
requested and shutdown verified. These samples are consistent
with the vendor free-running clock profile, but are not proof
of physical pulse alignment or width. The vendor reference
previously had SPH-low 315 in a single sampled white row.

The `ARM VENDOR CLEAR POWERED` command in direct-image-powered
uses the guarded scanner, with the three 1 us latch delays,
and the existing 49-frame clear sequence. No PCNT sampling
while biased. The power preparation, verified rails between
frames, awake-off shutdown, one-shot lockout and existing
watchdog are unchanged. The new scanner also has a 100 ms
frame limit, a 25 ms per-row EOF timeout and the existing
4 s scan budget. The immutable frame buffer is stopped before
reuse; no unguarded powered path is exposed. No changes to
VCOM, rail configuration, clock frequency, drive codes or
the successful bitmap-clean command. This is a supervised
optical diagnostic, not validation of physical voltages.

After CI and review pass, use the direct-image-powered build.
Start from an existing visible image to assess ghost removal.
If the panel is already white, the result is inconclusive.
Arm `ARM VENDOR CLEAR POWERED` once. Expect 49 frames and
verified shutdown. Report the serial log and whether the
previous image disappears and the panel becomes clean white.
Stop on any timeout, abnormal display behavior, or unverified
shutdown; do not immediately retry or change the waveform.

### Comparative vendor/Rust trace after failed fast clear

Hardware 8a170c3: 49 guarded vendor-style powered clear frames,
23,347–23,489 us/frame, total 1,433,947 us, verified awake-off
shutdown; the operator still saw dim remnants of the grayscale
ramp. Matching frame speed and pad counts did not establish
optical equivalence. Do not remove rail checks or change timing
or voltages on this evidence alone.

The separate Soldered instrumented artifact records active PMIC
registers, frame-start duration, frame duration, between-frame
gap and four row timestamps in each of the first two cleaning
frames, printed only after display(false). The original stock
artifact remains unchanged. First confirm that the instrumented
Soldered grayscale result is still good.

The Rust `ARM VENDOR TRACE POWERED` command runs the same guarded
49-frame clear with one non-destructive active PMIC register
snapshot and comparable CPU timestamps. It keeps existing
watchdog, timeouts, rail checks and verified shutdown. Use after
CI and review, starting with the vendor grayscale image. Trace
fields are register values and CPU times, not analog measurements.
Vendor row timestamps surround sendDataI2S and vscan_end; Rust
timestamps surround callbacks within the sender, so use successive
row interval and frame gate/gap measurements rather than treating
individual substage durations as identical. No drive sequence or
configuration changes. The original bitmap-clean fallback is intact.
The new trace may perturb timing; record appearance and full log.

### Matched live PMIC, distinct timing

The comparative traces on 7224989 read identical live PMIC bytes:
3F 03 FC 00 E4 55 1B E0 FA (configured VCOM -2520 mV, not
a physical measurement). Vendor gate start about 802 us, frame
about 17,502 us, gap usually 0–1 us; Rust gate start about
1,656 us, frame about 23,906 us, gap about 6,135 us. The vendor
frame 48 gap of 509,158 us includes nine grayscale drawing frames
and is not a cleaning-to-cleaning gap. The vendor and Rust row
trace timestamp boundaries are not identical, but successive
starts differ by about 24–25 us versus 35–36 us.

Two separate diagnostic variants test measured differences:

* `ARM VENDOR CACHED SPV` in the Rust direct-image-powered build
  uses the already verified Port 0 output latch for only the two
  SPV writes in frame_start. No extra reads while CKV is high.
  It preserves every other latch bit, discards the value before
  the next frame and faults on a failed write. All existing rail
  checks between frames, latch guards and timeouts are retained.
  Host tests exercise two writes, unchanged other bits and failure
  lockout. No electrical setting or waveform change.
* `ARM VENDOR GAP GRAY` in the separate instrumented Soldered
  artifact inserts 6,135 us before cleaning frames 1–47, leaving
  the original drawing and final skip alone. This is a one-shot
  timing perturbation, not a production setting. Regular vendor
  gray and mono commands are unchanged.

Run only after CI and review. For the vendor gap test, start with
visible artwork and compare the white band and overall contrast
with the ordinary instrumented vendor result. For the Rust cached
SPV clear, start from a known visible image, report the trace and
whether ghosting remains. Do not remove rail checks based on
timing alone. Stop on failure or unverified shutdown.

### Negative timing results and equal-sequence reference control

Hardware 7b8d3db: cached SPV reduced steady gate initialization
to 728 us (from 1656 us), frame duration to about 22978 us,
with 6125 us gaps, 49 frames and verified shutdown. Optical
result still dim remnants of gray bars. Vendor gap experiment
had 6135–6147 us gaps, about 17502 us frames, matching live
PMIC registers and a perfect image. These results rule out the
tested changes as sufficient explanations; they do not prove
that all gate timing or inter-frame electrical states are equal.

A comparison limitation remains: Rust clears with 48 cleaning
frames and one FF skip, whereas the vendor grayscale reference
also has nine drawing frames before its FF skip. The new
instrumented vendor commands ARM VENDOR CLEAR and
ARM VENDOR GUARDED CLEAR skip those drawing frames and use
the same 49-frame code sequence as Rust. Guarded mode adds
three nominal 1 us latch guards only in clean(), matching
the intentional Rust latch sequence. Normal vendor modes
remain available. Start with a visible ramp, clear once,
restore the ramp with a normal grayscale refresh, then run
the guarded comparison. Observe both whiteness and ghosting.
No new Rust powered test is needed until the vendor controls
clarify whether the same sequence and guards suffice. Previous
working Rust bitmap path remains unchanged.

### Clear-only controls passed; compare the actual TX configuration

Hardware ffeb29b: vendor CLEAR and GUARDED CLEAR both produced
a super-white, clear screen. The exact 49-frame sequence works
without drawing; the three nominal 1 us latch delays alone do
not prevent cleaning. Vendor baseline frame about 17,572 us,
guarded about 19,925 us. Live PMIC bytes still identical.

The low-level source comparison exposes a remaining discrepancy:
Soldered explicitly sets lldesc.sosf=1, while HAL's TX prepare
sets owner and EOF but does not explicitly set that bit. Also
compare actual GPIO matrix selections, inversion/output-enable
fields, I2S configuration and row padding rather than assume
the source-level profile matches. The new read-only snapshots
capture eight I2S configuration registers, twelve GPIO matrix
output registers, the first descriptor word and three row data
words for the initial AA frame before TX. No changes to the
descriptor or signal configuration. Dynamic register bits and
slightly different capture boundaries need interpretation.

Rust: build direct-clear-dry, arm ARM VENDOR REGISTER DRY.
No PCNT sampling or HV. Existing powered trace commands also
include this snapshot if explicitly run, but no new powered Rust
test is needed. Vendor: use the updated trace artifact and
ARM VENDOR CLEAR once from a visible ramp. Print only after
the refresh. No waveform or rail changes. Compare the three
TRACE register/data lines and optical result after CI/review.

### One-row GPIO pulse probe

Build with `bash build-prepared-row-check.sh clock-probe` and flash
`target/inkplate5v2-clock-probe.elf`. This image runs the logic-only board
row check at 240 MHz. It sends one row of `0xAA` plus the 16 zero pad bytes
with panel bias off. Send one of the following commands per boot:

| Command | Clock output | SPH release |
| --- | --- | --- |
| `ARM PROBE WS` | I2S1 WS | After TX idle |
| `ARM PROBE BCK` | I2S1 BCK | After TX idle |
| `ARM PROBE EOF` | I2S1 BCK | At DMA EOF |
| `ARM PROBE REFERENCE` | I2S1 BCK, Soldered FIFO settings | At DMA EOF, with TX still running |

The ESP32 pulse counter logs rising edges on CL, how many of those edges
arrived with SPH low or data bits D0 and D1 high, and rising edges on LE.
All counters stop together after the row latch. These are digital measurements
at the ESP32 pads, before the board's clock gate and panel.

The reference mode uses the TX settings and DMA start/EOF ordering from
[Soldered InkplateLibrary 11.2.2](https://github.com/SolderedElectronics/Inkplate-Arduino-library/blob/5d2e310c7b479e1df8862d64738da229cd520ce2/src/system/UtilI2S/UtilI2S.cpp).
The Rust probe retains its zero-filled padding and latch delays, so the total
and data-dependent counts may differ from the vendor capture. On the board,
the working vendor white refresh measured 315 CL edges with SPH low and
49 uniform frames at 17.42–17.49 ms each. The prior Rust probe measured 337
CL edges with SPH low for WS, BCK, and BCK with the HAL EOF hook.

### Full monochrome dry run

Build with `bash build-prepared-row-check.sh mono-dry` and copy
`target/inkplate5v2-mono-dry-check.elf` to the flashing machine. Send
`ARM MONO DRY RUN` within 60 seconds of the prompt. The firmware runs all
53 passes from Soldered's `display1b()` using a four-quadrant checkerboard
and the prepared-start I2S transport. It exercises SPV, CKV, SPH and LE
with logic power only. PWRUP, VCOM and OE remain low throughout.

On success the diagnostic logs the minimum and maximum complete pass
times, total scan time and verified shutdown. A 30-second watchdog covers
the run and recovery starts with boot preflight. There is no visible
refresh. Each pass group's row templates are packed once and copied
into the owned DMA buffer for each transfer. After shutdown the UART
prints sums and maxima for staging that copy, DMA/FIFO priming, the
SPH/CKV hook through observed TX idle, buffer reclaim and latch. The
remainder includes template packing, vertical start, between-pass
checks, row bookkeeping and measurement overhead. These are elapsed
times measured by the CPU; physical clock waveform and data order still
require observation at the panel pins.

To measure the effect of CPU speed, build with
`bash build-prepared-row-check.sh mono-dry-240` and flash
`target/inkplate5v2-mono-dry-240.elf`. Look for `CPU clock: 240 MHz`
before arming with the same command. This variant uses the same 53 passes,
prepacked rows, requested I2S sample rate and logic-only power path.
Compare the timing block to the default 80 MHz run.

## Experimental first visible refresh

This test produced the expected four fields in one armed run on the
maintainer's board. See the [hardware validation record](../../docs/inkplate5v2-hardware-validation.md#first-visible-monochrome-refresh-2026-12-06).

After the 240 MHz logic-only scan passes, build and flash the separate
`mono-first-refresh` variant. It performs a complete 53-pass monochrome
or 58-pass grayscale waveform on a selected fixed image, using the previously tested
panel-bias entry and shutdown path. The power controller verifies bias
readbacks before asserting OE and rechecks the rails before each pass.
The scan has a four-second software budget and the armed operation has
an eight-second watchdog. A watchdog reset runs boot preflight before
accepting any new command.

```sh
bash build-prepared-row-check.sh mono-first-refresh
```

Copy `target/inkplate5v2-first-refresh.elf` to the flashing machine. At the
`EXPERIMENTAL ONE-SHOT PANEL REFRESH` prompt, send one command:

| Command | Expected image |
| --- | --- |
| `ARM FIRST REFRESH` | Black–white over white–black |
| `ARM INVERT` | White–black over black–white |
| `ARM DISPLAY DEMO` | Stockholm City departure board with an illustrated train and static example times |
| `ARM GRAYSCALE` | Stockholm City in eight target shades with a labeled ramp from black (0) to white (7) |
| `ARM CHRISTMAS` | Full-screen Christmas illustration with two tomtar, an oversized star and a fox in a scarf |

![Expected Stockholm City demo in grayscale](../../epdpi-esp/assets/inkplate-departures-gray.png)

[Preview the eight-tone Christmas image](../../epdpi-esp/assets/inkplate-christmas-gray.png).

The illustrations use 640 × 360 source images at 2× scale. Each selection runs
one full update and stops after shutdown, including on scan failure.
Expect `PASS: 53 monochrome powered passes` or `PASS: 58 grayscale powered
passes`. The grayscale mode uses the ED052TC4's nine drawing passes after
the same 48 conditioning passes, followed by one uniform skip pass.
Reset the ESP32 to choose another image. Report the actual image and complete serial output even
if the image is blank. If shutdown is unverified, remove board power and
capture the error before another attempt. The diagnostic uses the general
display API's default power lock.

## Christmas through the epdpi library

The `library-refresh` build draws the same Christmas artwork into a
full-resolution `EpdFrameBuffer<Ed052tc4>`. The current Gray4 framebuffer
and the previous-image buffer passed to `EpdDisplayBuilder` are both in
the WROVER-E's PSRAM. Its row buffer and DMA allocation stay in internal
memory. `EpdDisplay::refresh(..., RefreshMode::Quality16)` produces the
panel's full conditioning sequence, nine eight-shade drawing phases
and final skip pass, then shuts down the panel through the bus.

```sh
bash build-prepared-row-check.sh library-refresh
```

Flash `target/inkplate5v2-library-christmas.elf` and wait for
`EPDPI FRAMEBUFFER CHRISTMAS EXAMPLE`. Send `ARM LIBRARY CHRISTMAS`
once. Expect the same rendered scene and
`PASS: EpdDisplay Christmas refresh; shutdown verified.`

The opt-in `inkplate-full-refresh` bus path needs the same prepared-start
HAL patch as the diagnostics. The example starts a watchdog after the
serial command and performs a single refresh. The previous buffer starts
white and the full `Quality16` refresh performs its own conditioning,
independent of what was previously displayed.

## Four-way direct versus epdpi comparison

To compare the established direct diagnostic path with `EpdDisplay` using
the same two images, build one deliberately armed image:

```sh
bash build-prepared-row-check.sh comparison-refresh
```

Flash `target/inkplate5v2-image-comparison.elf`. It offers these four
one-shot image choices for the first 60 seconds after boot:

| Serial command | Renderer | Image |
| --- | --- | --- |
| `ARM DIRECT CHRISTMAS` | Existing direct board diagnostic | Christmas illustration |
| `ARM DIRECT GRAYSCALE` | Existing direct board diagnostic | Eight-shade test/departure image |
| `ARM LIBRARY CHRISTMAS` | `EpdDisplay::refresh(Quality16)` | Christmas illustration |
| `ARM LIBRARY GRAYSCALE` | `EpdDisplay::refresh(Quality16)` | Eight-shade test/departure image |

`ARM LIGHT SHADES` uses the normal library refresh to show six full-height
bands in order `5, 6, 7, 5, 6, 7` from left to right. These are the physical
shades used in the sky above the train. Shades 5 and 6 have active drawing
pulses. Shade 7 holds after the shared cleaning sequence. Check which
bands end up bright and whether the previous image remains visible within
each one. Repeating the pattern lets you compare each shade in two places.

`ARM LIBRARY CLEAR` runs `EpdDisplay::clear()` as a separate white-screen
test. It runs the same 48 conditioning passes and one final discharge
pass, with no grayscale image drawn. After displaying Christmas, reset
the board and run this command to check whether the previous image is
still visible on the white screen. If the screen clears, reset again and
run `ARM LIBRARY GRAYSCALE` to check the test image from a white baseline.

`ARM BCK CLEAR` runs the same white clear with GPIO0 routed to I2S1 BCK,
the signal selected by Soldered's Inkplate 5V2 driver. `ARM LIBRARY CLEAR`
continues to use I2S1 WS. Start both tests from the same Christmas image
and compare the remaining ghosting. The two commands use identical frame
data, clock dividers, power sequencing and shutdown checks. The pin
waveforms and the effect on cleaning still need hardware verification.

`ARM EOF CLEAR` uses the BCK route and releases SPH at DMA EOF, as Soldered
does. The transport still waits for I2S TX idle before latching the row.
Compare it with `ARM BCK CLEAR` to isolate the source-start pulse timing.

After the library command returns, `Panel scan` reports the completed
frames and the minimum, maximum and total scan durations, excluding bias
ramp and shutdown. Timing is sampled at frame boundaries. The direct
diagnostic and dry mode retain their detailed per-row profiling.

`ARM RECOVERY CLEAR` runs one 70-pass cycle of Soldered's Inkplate 5V2
`burnInClean()` sequence, followed by the normal discharge pass and
power-off checks. For a comparison, show the same Christmas image before
each clear and inspect the resulting white screen. Both clears use the
same bus, clock and shutdown path. The recovery command does one cycle
per boot and is only part of this diagnostic firmware.

Each boot accepts exactly one command, starts its watchdog only after that
command, and verifies the normal shutdown state before halting. This makes
the visual comparison repeatable without combining two high-voltage refreshes
in one boot.

## Repeated low-voltage test

Only after the read-only and single-cycle tests succeed, build and flash
with the verified backup/recovery procedure (adjust the serial port):

```sh
cargo +esp build --release --features low-voltage-cycles \
  --target xtensa-esp32-none-elf -Zbuild-std=core,alloc
espflash flash --chip esp32 --port /dev/ttyUSB0 --monitor \
  target/xtensa-esp32-none-elf/release/inkplate5v2-bringup
```

The firmware reads the PMIC afresh on each wake, compares all standby
registers against the first cycle, verifies prepared and released PCAL
states including unrelated latch/direction preservation, and logs each
cycle plus minimum/maximum durations. It waits 100 ms between cycles,
then stays released and prints snapshots every five seconds. Any error
stops the test; do not repeatedly reset on failure. Capture the entire
serial log. Expected final line begins `PASS: 100/100 low-voltage cycles`.
No HV or DMA row transfers are requested.

## PMIC-only standby check

After the 100-cycle test passes, this independent opt-in mode verifies
the same sequence register writes used by future power-up, without
writing ENABLE or asserting PWRUP/VCOM/OE. It never configures direct
display pins, the clock gate stays off and no I2S is instantiated.
The factory snapshot is read again after sleep and must match the
initial snapshot exactly. Use the same flash procedure as above, replacing
the feature with `pmic-standby-check`. Expected output includes
`Volatile sequencer verified: UP=E4/55 DOWN=1B/E0` on the tested unit,
then the original factory `UP=E4/55 DOWN=1E/E0` and a PASS line.
Do not enable or attempt a powered refresh based on this test.

## PMIC logic supply check

After the successful standby diagnostic, select `pmic-logic-check`
instead of `pmic-standby-check`. It performs one cycle per boot with
ENABLE=20, verifies PG=00 and inactive PWRUP/VCOM/OE/GMOD/SPV, holds
the logic-only state for 10 ms, then uses the normal verified shutdown
and factory reload. No direct GPIO or I2S is configured; the clock gate
remains off. Diagnostics are printed only after shutdown on success.
Expected captured logic-ready INPUT0=08, OUTPUT0=C8, DIR0=C0, gate off.
Final snapshots should match the earlier released state. Any failure halts;
do not repeatedly reset on error. This verifies digital readback only.

## Experimental one-shot panel bias check

The bias build is awaiting hardware validation. Start with an unarmed
boot and let its 60-second serial arming window expire. It should report
`Arming cancelled. No bias request. Halted.`. For a supervised powered
attempt, use a serial terminal at 115200 baud and, after the prompt,
send the exact line `ARM PANEL BIAS` followed by Enter. A different line,
a receive error or a timeout leaves the check unarmed. There is one attempt
per boot and no automatic restart.

After arming, the firmware holds CL and data low as GPIO with I2S disconnected.
It brings up the logic supply first, enables the internal pull-up on the
open-drain PWR_GOOD input, and verifies that the awake PMIC still holds it
low with the bias rails off. It then applies the powered idle levels and
requests the existing PMIC rail and VCOM sequence. OE stays low.
PG register, physical PWR_GOOD, ENABLE, control pins and fault bits must
agree within the software ramp deadline (500 ms from the PWRUP request).
Shutdown starts immediately after verification or error and uses the
existing bounded polls and settling waits. The firmware prints ramp
readbacks and shutdown status after the attempt.

Expect `Bias-ready readbacks` with `PG=0xFA` and physical PWR_GOOD high,
then released pin readbacks with PWR_GOOD low and the clock gate off.
Only a verified shutdown can produce `PASS: one panel bias cycle`.
A failure can leave the rail state unknown. Capture the complete serial
log and remove board power if shutdown is uncertain. An ESP32 reset
alone may leave the external GPIO expander and PMIC powered.

This experiment observes digital state. Actual rail ordering, voltage,
discharge and fault cleanup during loss of I2C or CPU execution remain
unverified. Consult the [PMIC hardening notes](../../docs/inkplate5v2-pmic-hardening.md)
before arming an energized run.

## Design notes

- Chip: classic ESP32, not ESP32-S3.
- I2C0: SDA GPIO21, SCL GPIO22.
- Direct panel controls: LE GPIO2 (low), CKV GPIO32 (low),
  SPH GPIO33 (low until logic supply is enabled in a future powered mode).
- I2S1 source clock: GPIO0; eight data pins in board order:
  GPIO4, 5, 18, 19, 23, 25, 26, 27.
- DMA capacity: 336 bytes per row (320 source data + 16 padding clocks).
- Existing `esp-hal` I2S driver is retained; no DMA rewrite.
- The maintainer's board passed the read-only, PMIC standby, PMIC logic-supply and repeated low-voltage tests. See the [hardware log](../../docs/inkplate5v2-hardware-validation.md).

For the stages after low-voltage integration see the
[implementation plan](../../docs/inkplate5v2-implementation-plan.md).

### Confirmed register differences (c5c0cce)

Rust: CLKM=00104005, descriptor=C0150150, first and last pixel
words=AAAAAAAA, final padding=00000000. Vendor: CLKM=00004005,
descriptor=E0150150, first and last pixel words=AAAAAAAA, final
padding=C9E1BAD6. All other sampled I2S words and all twelve GPIO
matrix output registers matched. CLKM differs only in CLK_EN bit
20 (ESP-IDF classic ESP32 i2s_reg.h); dividers match. Descriptor
bit 29 is SOSF, set explicitly by Soldered, not by HAL. The vendor
padding is uninitialized, so do not adopt any observed arbitrary
word as a fixed waveform. The prior dry Rust scanner completed
49 frames and verified shutdown.

Use the separate vendor trace artifact to isolate the two data-side
differences first: ARM VENDOR ZERO PAD (zero all 16 padding bytes,
retain SOSF) and ARM VENDOR NO SOSF (clear SOSF, retain vendor
padding). Both are clear-only, one operation per boot, unchanged
power sequence and 49 frames. Restore the same visible gray ramp
before each test. Verify the three TRACE register lines and optical
result; report only the register lines and final status if all 49
frames complete normally. Rust is unchanged. Do not copy random
padding or alter the clock enable on the basis of register matching
alone. The observed register values are not physical waveform proof.

### Vendor zero-pad and SOSF controls passed; explicit gate low guard

Hardware 3ce8426: vendor ZERO PAD (descriptor E0150150, trailing
word 00000000) and NO SOSF (descriptor C0150150, trailing word
C961BADE) both cleared successfully, about 17,580 us/frame. The
individual DMA differences are not necessary for vendor cleaning.
No change to the Rust descriptor, padding or CLK_EN bit is justified
by these results. Interactions between differences remain possible.

ED052TC4 v2.0 section 6-5 (p.10) specifies CKV minimum low and high
pulse width 0.5 us. Page 11 shows the first gate output on the fifth
CKV cycle. The Rust frame start has four back-to-back low/high
transitions with no requested delay; the vendor calls
delayMicroseconds(0) between these transitions. In upstream Arduino
ESP32 3.0.0 esp32-hal-misc.c this call still reads esp_timer_get_time.
Actual pulse widths on the board remain unmeasured. See
https://www.laskakit.cz/user/related_files/ed052tc4_final_ver_2.pdf
and https://github.com/espressif/arduino-esp32/blob/3.0.0/cores/esp32/esp32-hal-misc.c.

ARM VENDOR GATE GUARD is the prior cached-SPV powered trace with
one nominal 1 us low delay added at each of those four gate-start
transitions. No changes to row latch guards, row data, I2S, PMIC,
inter-frame checks, timeout, watchdog or shutdown. The normal
frame-start path and successful bitmap fallback remain unchanged.
Blocking and async host tests check the exact guarded edge sequence
and abort on an SPV error. This is a fixed one-shot experiment,
not physical verification of timing. After green CI and review,
use the direct-image-powered build, starting from a visible ramp.
Report optical appearance and final status; stop on a fault.
If this is not sufficient, compare inter-frame TX stop/reset and
actual digital pulse widths rather than add more guessed waveforms.

### Hardware-confirmed CKV gate-start correction

Hardware 16b0d20 ARM VENDOR GATE GUARD: cleared the previously
visible grayscale image. 49 passes, 22,743–24,016 us/frame,
1,406,702 us scan, awake PMIC off and verified shutdown. Steady
frame gate start about 688 us; DMA configuration, zero padding,
GPIO matrix and live PMIC register words unchanged. The only
intentional change relative to VendorCachedSpv was four nominal
1 us CKV low dwells in each frame's vertical start. This is strong
optical evidence of a gate timing issue, not a physical measurement
of the failing pulse widths or proof of the exact gate-driver fault.

The shared timing::frame_start now always requests all four low
dwells. No optional unsafe timing variant remains in Rust. Both
blocking and async event tests verify the low pulses and SPV error
abort. ARM VENDOR GATE GUARD remains an alias of cached-SPV clear.
All existing drawing paths inherit the same timing correction;
no waveform, DMA configuration, rail, latch-guard, timeout or
shutdown changes are made. Prior bitmap-clean path remains available
with the corrected frame start.

Next hardware validation: after CI/review, build direct-image-powered
and run ARM DIRECT BANDS once, starting with a known visible image
if possible. This is the original prepacked 58-frame grayscale
path, not the slower bitmap workaround. Inspect all eight bands,
especially white shade 7, and send the timing/verified shutdown.
If successful, follow with ARM DIRECT CHRISTMAS on a separate boot
for a nonuniform image. No claim yet that drawing is fixed. Do not
remove power checks or optimize the scanner until those pass.

### Direct I2S through the public framebuffer API

Hardware a2b0ee4: ARM DIRECT BANDS produced super nice grayscale
(58 passes, 27965–28211 us, total 1965345 us). ARM DIRECT CHRISTMAS
looked fine (58 passes, 27935–62044 us, total 2274452 us; drawing
phases 61560/62044/61707/61938/61714/61925/61704/61922/61707 us).
Both verified awake PMIC off and shutdown. Neither used the slow
bitmap-clean workaround. The mandatory vertical CKV low guards
correct the optical failures on these tested fixed patterns.

The opt-in inkplate-direct-full-refresh feature connects the existing
EpdDisplay full-refresh API to the same direct I2S1 BCK route,
EOF source-start release and automatic TX stop used by the successful
fixed-image tests. The pinned upstream HAL is built without our patch.
The existing public bus authorization, per-frame rail checks, row count,
6 s scan deadline and shutdown/fault handling remain unchanged; the
firmware arms its 10 s watchdog. The old patched-HAL example and fixed
image diagnostics are retained separately. The new feature cannot be
combined with the direct fixed-image diagnostics.

After CI/review pass, build from firmware/inkplate5v2-bringup:

```sh
bash build-prepared-row-check.sh direct-library-refresh
espflash flash --monitor target/inkplate5v2-direct-library-christmas.elf
```

Arm `ARM DIRECT LIBRARY CHRISTMAS` once. The existing public EpdDisplay
example allocates two full-size 1280x720 Gray4 framebuffers in PSRAM
and uses Quality16 (eight physical levels, nine drawing phases).
The sample source art is still 640x360 upscaled, so this is not a
native-resolution detail test. Expected 58 frames, correct image,
verified shutdown. Host tests exercise two complete public refreshes
and deadline fault cleanup; CI compiles the stock-HAL example.
No claim of optical validation for this new integration until tested.
If it fails, stop and preserve the log. Do not remove the watchdog
or extend the deadline just to complete a failing test. Uniform-frame
scanner optimization and diagnostic cleanup are intentionally deferred
until the public path works on hardware.

### Public framebuffer hardware baseline and grayscale conversion optimization

Hardware dcc89e4 ARM DIRECT LIBRARY CHRISTMAS looked good; public
refresh 4892116 us, scan 3962847 us, 58 frames (48477–176544 us),
awake PMIC off and verified shutdown. This validates the stock-HAL
public framebuffer integration for the sample image. It is not yet a
native-resolution detail test. The fixed diagnostic scanned in 2274452 us.

The first optimization is independent of I2S: the public driver now
builds a 256-entry two-pixel waveform table once per drawing phase
for Quality16 and M5Quality, preserving the existing scalar waveform
engine as a reference. Host tests enumerate all four-pixel combinations
for both panels and the M5 quality/erase tables; existing driver tests
cover bus ordering and masks. No changes to cleaning, frame counts,
DMA, power, deadlines or watchdog. Retest the same direct-library-refresh
Christmas command after CI/review to measure its effect. Uniform-frame
optimization is separate and still pending. No performance gain is
claimed until the hardware benchmark is repeated.

### Repeated-frame transport optimization

Hardware 6d98f1f: public Christmas image still looked good, refresh
4296819 us, scan 3365369 us, 58 frames (48589–109559 us), verified
shutdown. The per-phase LUT reduced scan time by 597478 us (15.1%).

The next optimization adds a default EpdParallelBus::write_repeated_frame
method. All existing buses use the old start/write/next/end sequence
unless they override the method. The opt-in direct Inkplate transport
uses the hardware-tested immutable 720-row vendor scanner for each
of the 48 cleaning frames and final idle frame. Reuse the same bounded
DMA buffer/descriptor throughout a frame, stop TX/DMA on return and
restore automatic TX stop before normal drawing. All 9 drawing frames
still follow the existing row path. The row latch guards and corrected
vertical timing remain unchanged. The public frame entry/exit retain
rail checks, frame accounting, 6 s overall budget, 100 ms maximum scanner
budget (limited by remaining refresh time), 25 ms row timeout and
verified emergency shutdown. The existing watchdog is unchanged.
Tests cover the default fallback, exact 49 repeated frames per refresh,
mid-frame DMA failure and invalid geometry. The board CI path filter
now also covers core driver changes.

Repeat the existing direct-library-refresh build and ARM DIRECT LIBRARY
CHRISTMAS after CI and review. Expect 58 frames with an optically
correct image and verified shutdown. Report complete timing. The new
public combination still needs hardware validation, although the
underlying scanner was validated separately. Do not retry on a fault.

### Fast public refresh verified; native detail and bus reuse test

Hardware 28cac8b ARM DIRECT LIBRARY CHRISTMAS looked good; complete
refresh 3410151 us, scan 2480993 us, 58 frames (30517–109662 us),
awake PMIC off and verified shutdown. The repeated-frame transport
reduced scan time by 884376 us from 6d98f1f and by 37.4% from the
original public path. No further performance changes in this test.

The direct-library-refresh example now also accepts ARM DIRECT LIBRARY
NATIVE. It draws a generated 1280x720 Gray4 chart without upscaling.
From top to bottom: eight gray bands (80 rows); vertical, horizontal
and checkerboard line pairs, each with 1-pixel patterns in the left
half, 2-pixel patterns in the next quarter and 4-pixel patterns in the
right quarter; white bottom with asymmetric black corner/line marks.
The 1-pixel patterns may visually merge at normal viewing distance.
Inspect positioning, orientation, shades and fine detail up close.
After a successful first refresh with verified shutdown, 58 frames
and matching recorded framebuffer, the firmware offers ARM DIRECT
NATIVE INVERT within 60 seconds. It inverts every pixel and performs
one second refresh on the same bus (no reboot or transport rebuild),
with the same previous-image buffer and fresh 10 s watchdog. No
second ramp if any verification fails or the command is not received.
The final status also verifies the framebuffer record. No third
refresh or automatic repetition. Existing Christmas command remains.
No library timing, waveform or power changes in this validation step.
After CI/review, use the same direct-library-refresh build. Report both
optical results and both serial status blocks; stop on any failure.
