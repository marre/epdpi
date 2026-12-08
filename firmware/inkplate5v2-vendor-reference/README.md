# Inkplate 5 Gen 2: Soldered optical reference

This firmware is a separate Arduino sketch, not a Rust transport.
It calls the original, unmodified InkplateLibrary 11.2.2 (commit
`b603e2434de2b37286dbad7a4516774aac578523`) with Soldered board core
3.0.0. The board index is pinned in the workflow. The only added code
draws fixed test bands through the public vendor API and accepts explicit
serial arming. This is not the vendor's continuous demo.

## Build and download

Open the Actions workflow **Inkplate 5 Gen 2 (Soldered optical reference)**.
Download the artifact `inkplate5v2-vendor-reference` from a successful run
on the intended commit. Extract the ZIP. It contains an application binary,
the sketch, build provenance and SHA-256 checksums. The workflow can be
run manually after it is present on the default branch and also runs on
changes to these files.

## Flash

For the maintainer's already verified classic ESP32 WROVER-E, 4 MiB flash,
with a factory app partition at 0x10000, use the same application-only
method as the previous vendor probe. This does not install a bootloader,
change the partition table, or deliberately erase NVS. Check that the
current app partition starts at 0x10000 and is large enough for the
actual binary; the build checks the image chip and physical flash limit,
not your partition table. Preserve your verified original full-flash
backup. Do not use this on an ESP32-S3 or another board.

Verify the binary's SHA-256 against SHA256SUMS before flashing, then
replace PORT with the actual USB serial port:

```sh
espflash write-bin --chip esp32 --port PORT 0x10000 inkplate5v2-vendor-reference.bin
espflash monitor --port PORT --baud 115200
```

If the current partition layout is uncertain or the reference does not
boot, stop and consult [the recovery guide](../../docs/inkplate5v2-recovery.md)
in the repository. Do not erase all flash or change eFuses.

## Test

After boot, send one command within 60 seconds, followed by Enter:

- `ARM VENDOR MONO`: eight alternating black and white vertical bands.
- `ARM VENDOR GRAY`: eight vertical bands from physical shade 0 (black)
  to shade 7 (white).

One refresh per boot, no repeat. The vendor API handles all power
sequencing and requests shutdown through display(false); its void
return does not prove that the panel is powered down or that a refresh
occurred. Stop on a failure, unexpected behavior or uncertain shutdown.
If shutdown is uncertain, disconnect power and do not immediately retry.
Inspect the image and record the log. Reboot for the next command.
Compare under the same lighting to the Rust bands. No extra cleaning
passes, VCOM writes or custom rail or timing changes are added by the sketch.

To return to Rust, close the serial monitor and use the previously
validated Rust firmware flashing procedure, for example from
`firmware/inkplate5v2-bringup`:

```sh
bash build-prepared-row-check.sh direct-image-powered
espflash flash --monitor target/inkplate5v2-direct-image-powered.elf
```

Do not arm another Rust powered test until the optical reference has been
assessed.

## Instrumented reference (separate artifact)

The original stock reference is still built unchanged. The separate
`inkplate5v2-vendor-trace` artifact adds CPU timestamps and a single
read-only active PMIC snapshot to the vendor clean loop. Flash its
application binary by the same verified partition procedure above, using
`inkplate5v2-vendor-trace.bin`, and arm `ARM VENDOR GRAY` once. The
instrumented result must still look good before drawing conclusions.
The report follows display(false); no serial output is added during
scanning. The snapshot does not measure voltages or certify rail state;
0xFF may indicate an I2C read error in the vendor API. Frame timings
include the 230 us settle. Row times are relative to frame start; vendor
send-return includes link stop. Only four rows of each of the first two
clean frames are timed. No waveform, pin, PMIC setting or delay changes
are intentionally made, but instrumentation itself adds overhead.

The instrumented artifact also accepts `ARM VENDOR GAP GRAY`.
This explicitly selects a single 6,135 us delay between consecutive
cleaning frames (before frames 1–47), modeling the Rust trace gap.
Drawing and the post-drawing skip are unchanged. Compare the white
band and residual artwork against the normal `ARM VENDOR GRAY`
result. No continuous refresh, voltage or waveform code changes.
This test intentionally perturbs timing; the stock artifact remains
unchanged.

## Equal-sequence clear-only controls

The instrumented artifact also accepts `ARM VENDOR CLEAR` and
`ARM VENDOR GUARDED CLEAR`. These explicitly select the existing vendor
48 cleaning frames followed immediately by the existing FF skip frame,
then normal vendor power-off, omitting the nine drawing frames. They
are intended to compare directly with Rust's 49-frame clear, rather
than using a full grayscale refresh as its control. The guarded variant
inserts the same three nominal 1 us latch guards as Rust within clean()
only. No extra frames, rail changes, VCOM programming or continuous
refresh. The command buffer is 32 bytes including its terminator.
Run from an existing grayscale ramp; use ordinary ARM VENDOR GRAY
on a separate boot to restore the ramp before a second clear test.
Capture optical appearance and the trace. The vendor API does not
certify shutdown and MCU timing traces are not electrical measurements.

The trace artifact also prints eight I2S configuration words,
twelve GPIO matrix output selections, the first DMA descriptor
control word and three row data words before the first AA frame.
This adds no register writes or waveform changes. Use ARM VENDOR
CLEAR to compare with the Rust bias-off register snapshot. The
stock reference remains unchanged.

## DMA descriptor and padding controls

The hardware comparison on c5c0cce matched all 12 GPIO matrix words,
seven of eight I2S words, and both sampled pixel words. Rust had
CLKM 00104005, descriptor C0150150 and zero padding; vendor had
CLKM 00004005, descriptor E0150150 and final padding C9E1BAD6.
The clock difference is CLK_EN bit 20, not the divider. The descriptor
difference is SOSF bit 29. The vendor allocates its line buffer without
initializing the trailing 16 bytes, so their contents are not a defined
waveform and must not be copied as a supposed reference value.

Two separate explicitly armed clear-only controls use the same
49 frames as ARM VENDOR CLEAR. ARM VENDOR ZERO PAD initializes all
16 padding bytes to zero, leaving SOSF and the clock unchanged.
ARM VENDOR NO SOSF clears only SOSF in each cleaning-group descriptor,
leaving the normal vendor padding and clock unchanged. Each operation
uses the ordinary vendor latch sequence and shutdown; no added frames,
voltage changes or continuous refresh. The existing commands are
unchanged. Restore a visible grayscale ramp using ARM VENDOR GRAY
before each control, reboot, then run exactly one control. Compare the
white screen and the TRACE DMA word. If any failure occurs, stop rather
than repeatedly arming the operation. The vendor API does not certify
shutdown. Neither experiment measures physical waveforms.
