# Inkplate 5 Gen 2 Rust board example

Blocking full-refresh example for the classic ESP32 WROVER-E, ED052TC4,
PCAL6416A and TPS65186. The normal display path uses direct I2S1 DMA
with the stock pinned esp-hal. No local HAL patch is required.

## Current status

Full-refresh bring-up and performance optimization are complete on the
tested board. The standard size-optimized framebuffer example uses the
stock pinned esp-hal, direct I2S1 DMA and 400 kHz I2C. Native and inverse
refreshes have been confirmed by the operator. The latest measured
profiled native refresh is 2.924 s (618838b). The promoted unprofiled
build (181d5c3) also worked, with no new numeric timing log supplied.
See the [build instructions](#build-and-run) for current commands and
the final performance conclusion below. The intervening experiments
are historical records, including retired build commands.

## Hardware validation

The promoted build (8a6168f) passed all three operator-observed tests:

| Image | Full refresh | Panel scan | Frames |
| --- | ---: | ---: | ---: |
| Native 1280 x 720 chart | 3,421,566 us | 2,491,772 us | 58 |
| Inverse on the same bus | 3,419,937 us | 2,492,144 us | 58 |
| Christmas | 3,428,188 us | 2,497,104 us | 58 |

All three verified shutdown. The inverse also verified the framebuffer
record. The operator reported good optical results. These tests cover
blocking full refresh, native pixel rendering and repeated use of the
same bus. They do not measure physical pulse widths or rail voltages,
establish long-term reliability, or validate async/partial updates.

## Refactoring regression, 2026-12-11

Operator reported good optical results on revision `22d9c01` for all three
images. The native and inverse refreshes ran consecutively on the same bus.

| Image | Full refresh (us) | Panel scan (us) | Min/max frame (us) | Frames |
| --- | ---: | ---: | ---: | ---: |
| Christmas | 3419728 | 2485486 | 30824 / 108428 | 58 |
| Native | 3416770 | 2482404 | 30824 / 108240 | 58 |
| Inverse | 3413652 | 2482768 | 30824 / 108258 | 58 |

All three reported INPUT0=00, OUTPUT0=C0, DIR0=C7, OUTPUT1=FE, DIR1=FE,
PWR_GOOD low and clock gate off. The inverse verified the framebuffer
record. No optical or timing regression was reported. This is operator
evidence on one board, not physical voltage or pulse-width measurement.

## Refresh profiling baseline

The operator ran the instrumented build at `a64e7e3` on 2026-12-11.
Both native and inverse refreshes passed with good optical results and
verified shutdown. The inverse verified the framebuffer record.

| Phase (us) | Native | Inverse |
| --- | ---: | ---: |
| Full refresh | 3403942 | 3400631 |
| Logic preparation | 57419 | 53974 |
| Bias preparation | 67171 | 67227 |
| Panel scan | 2472148 | 2472216 |
| Completed frames (58) | 2471007 | 2471069 |
| Between frames | 1141 | 1147 |
| Shutdown | 716424 | 716435 |
| Unattributed | 90780 | 90779 |

Shutdown includes the intentional 500 ms pre-VDD-off panel settling
dwell and 50 ms post-sleep guard. Preserve these and the validated
waveforms. The remaining refresh time includes framebuffer recording
after power-off; it has not yet been measured directly.

### Uniform versus image frames

The operator reported a successful native chart refresh with the frame-group
instrumentation at `de96e23`, with verified shutdown.

| Measurement | Result |
| --- | ---: |
| Full refresh | 3392076 us |
| Panel scan | 2461322 us |
| Uniform frames (49) | 1501860 us |
| Image frames (9) | 958314 us |
| Logic preparation | 57474 us |
| Bias preparation | 67164 us |
| Shutdown | 715321 us |

Uniform frames averaged 30.65 ms and image frames 106.48 ms. Individual
row profiling measures preparation (including framebuffer access and
encoding), DMA staging, prepared transport, and latching. It adds
timestamp overhead to the individual row path, so compare these
measurements against the uninstrumented baseline rather than treating
them as exact physical timing. Uniform frames using the accelerated
transport are excluded from the individual row counters; a transport
that falls back to individual writes will include those rows.

### Individual row profiling baseline

The operator reported a successful native chart refresh on `e2d08e9`
with verified shutdown. Total refresh was 3450986 us; uniform frames
1501693 us (49); image frames 1016286 us (9).

| Individual row phase (6480 rows) | Total (us) |
| --- | ---: |
| Preparation (framebuffer access, encoding, driver overhead) | 519235 |
| DMA staging | 164391 |
| Prepared transport | 167427 |
| Latch | 62290 |

### SRAM staging experiment (negative result)

On revision `4c7f2d3`, both native chart refreshes completed all 58
frames and verified shutdown. The operator ran the direct framebuffer
build and the optional 640-byte internal SRAM staging build.

| Measurement (us) | Direct | SRAM staging |
| --- | ---: | ---: |
| Full refresh | 3448598 | 3453603 |
| Panel scan | 2518901 | 2523959 |
| Uniform frames (49) | 1499972 | 1496790 |
| Image frames (9) | 1017737 | 1025990 |
| Row preparation | 525175 | 526823 |
| DMA staging | 165137 | 166064 |
| Transport | 172866 | 171615 |
| Latch | 56992 | 61113 |

No benefit was demonstrated in this single A/B comparison. Copying
each source row may offset faster reads from SRAM. This does not isolate
PSRAM latency from encoding cost. The scratch-buffer API, feature and
associated firmware have been removed; the experiment remains in Git
history. The operator did not explicitly report optical quality for
these two runs.

### Compiler optimization experiment

The standard release build uses size optimization (`s`).
The historical alternative build modes at 4439349 overrode only Cargo's release optimization
level to 2 or 3 for the same firmware feature set. Fat LTO, codegen-units,
waveform, power-management constants and detailed profiling are unchanged.
Separate ELF names avoid accidentally flashing the wrong variant.

```sh
bash build-prepared-row-check.sh library-refresh
bash build-prepared-row-check.sh library-refresh-o2
bash build-prepared-row-check.sh library-refresh-o3
```

Flash each ELF separately, run ARM DIRECT LIBRARY NATIVE, and save
the timings and optical observations. The standard ELF is
`target/inkplate5v2-library-christmas.elf`; the alternatives are
`target/inkplate5v2-library-o2.elf` and
`target/inkplate5v2-library-o3.elf`. Stop on any failure or unexpected
display behavior. Compiler settings can affect software-driven signal
timing even though explicit delay constants are unchanged. The new
builds are not yet hardware validated.

### Compiler optimization results

Operator ran both speed-optimized native chart builds on `4439349`.
All 58 frames completed and shutdown was verified. Optical equivalence
was not explicitly reported. The size-optimized comparator is the
direct framebuffer run on `4c7f2d3`.

| Measurement (us) | Size (s) | Level 2 | Level 3 |
| --- | ---: | ---: | ---: |
| Full refresh | 3448598 | 3429245 | 3414891 |
| Uniform frames | 1499972 | 1483686 | 1455528 |
| Image frames | 1017737 | 1015203 | 1027703 |
| Row preparation | 525175 | 528007 | 531585 |
| DMA staging | 165137 | 162147 | 166541 |
| Transport | 172866 | 165553 | 173885 |

No meaningful grayscale improvement was demonstrated. Keep size
optimization as the default. The alternative build commands are retired;
use 4439349 to reproduce this historical experiment.

### CPU-only encoder benchmark

After a verified panel shutdown, flash the standalone benchmark. It
runs automatically and does not configure panel GPIO, I2C, I2S or DMA.
Do not start from a dirty or uncertain power state.

```sh
bash build-prepared-row-check.sh encoder-bench
espflash flash --monitor target/inkplate5v2-encoder-bench.elf
```

At 240 MHz and release optimization s it compares the existing GrayPass
encoder with split lookup tables, four-output unrolling and an
ED052TC4-specific 12-bit physical-shade lookup table (4096 bytes).
All candidates must match every reference output byte over all nine
phases, including padding. The PSRAM source covers all 65536 four-pixel
input combinations plus pseudo-random data. Three timed trials rotate
variant order. Times exclude table creation, which is reported in
aggregate separately, and include loop/black-box overhead. No panel
scan is attempted. This is a microbenchmark, not a measured live
refresh speedup.

#### Hardware benchmark results

The operator ran the isolated benchmark from revision `00e6749`.
PSRAM capacity was 4194304 bytes; source size was 460800 bytes. All
candidates matched the reference across all 720 rows and nine phases,
including padding and all 65536 four-pixel input combinations. The
benchmark completed without requesting panel power.

| Trial (us) | Current | Split | Unrolled | Physical 12-bit | Combined setup |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 535457 | 482635 | 446553 | 552928 | 11879 |
| 2 | 535458 | 482641 | 446547 | 552930 | 11874 |
| 3 | 535456 | 482640 | 446549 | 552931 | 11874 |
| Mean | 535457.0 | 482638.7 | 446549.7 | 552929.7 | 11875.7 |

| Encoder | Mean us/row | Change in elapsed time | Trial range (us) |
| --- | ---: | ---: | ---: |
| Current | 82.63 | baseline | 2 |
| Split | 74.48 | -9.86% | 6 |
| Unrolled | 68.91 | -16.60% | 6 |
| Physical 12-bit | 85.33 | +3.26% | 3 |

The split tables reduce per-output work; four-output unrolling further
reduces loop overhead. The compact physical-shade lookup did not
outperform the baseline, consistent with the cost of constructing its
index. These are hypotheses about the mechanism, not instruction-level
measurements. All three trials were on one board in one benchmark run.

The preferred candidate is the generic split-table unrolled encoder.
It needs 512 bytes of lookup storage rather than 256 bytes. For generic
panel widths, a production implementation must handle trailing output
bytes when the pixel scanline length is not divisible by four; the
fixed ED052TC4 benchmark has 320 pixel bytes and needs no tail path.
Preserve existing padding and short-slice semantics and verify against
the reference for all supported panels and both API modes.

The measured encoding saving is 88907 us per nine-frame workload.
If that absolute saving transferred to the 3448598 us profiled direct
refresh unchanged, the projected duration would be about 3359691 us
(2.58% reduction). This excludes changes in table setup, integration,
compiler layout, and signal timing. Faster live rows may affect optical
quality even with identical drive codes. Validate the integrated
encoder on hardware before adopting it, including native and inverse
charts and shutdown checks. If faster encoding changes optical quality,
preserve validated row timing rather than assuming byte equivalence is
sufficient.

Combined setup measures all experimental tables together; it cannot
establish the winning encoder's own initialization cost. No live
refresh improvement or optical equivalence has been demonstrated by
this CPU-only test. Production encoder was unchanged at the time of this benchmark.

The subsequent generic GrayPass implementation combines the split tables
and four-output unrolling, with a scalar tail. The standalone benchmark
now retains the original encoder as `legacy` and reports the integrated
`production` path separately. The previously reported combined setup time
covers the original four variants only. Live optical and timing validation
of the integrated path is still required.

#### Integrated split-table and unrolled encoder

On revision `78c8f41`, the operator ran the size-optimized native chart
and its inverse consecutively on the same bus. The comparator is the
direct framebuffer run on `4c7f2d3`, with the original encoder and the
same detailed profiling and release optimization level.

| Measurement (us) | Previous native | Optimized native | Optimized inverse |
| --- | ---: | ---: | ---: |
| Full refresh | 3448598 | 3379192 | 3376116 |
| Panel scan | 2518901 | 2449626 | 2449887 |
| Completed frames | 2517709 | 2448353 | 2448611 |
| Between frames | 1192 | 1273 | 1276 |
| Minimum frame | 30592 | 30527 | 30527 |
| Maximum frame | 113413 | 106142 | 106141 |
| Uniform frames (49) | 1499972 | 1496737 | 1496756 |
| Image frames (9) | 1017737 | 951616 | 951855 |
| Row preparation | 525175 | 453386 | 453682 |
| DMA staging | 165137 | 165151 | 165204 |
| Transport | 172866 | 170027 | 170031 |
| Latch | 56992 | 61006 | 60971 |
| Logic preparation | 57216 | 56788 | 53404 |
| Bias preparation | 66981 | 66564 | 66601 |
| Shutdown | 714717 | 715431 | 715437 |

Both optimized refreshes completed 58 frames and 6480 individual
rows. PCAL INPUT0=0x00, OUTPUT0=0xC0, DIR0=0xC7, OUTPUT1=0xFE,
DIR1=0xFE, PWR_GOOD=LOW, and CLOCK_GATE=OFF were reported after each
refresh. The second run also verified the framebuffer record.

Compared with the original native run, row preparation fell by
71789 us (13.67%, from 81.05 to 69.97 us/row), image-frame time by
66121 us (6.50%), panel scan time by 69275 us (2.75%), and full
refresh time by 69406 us (2.01%). The live preparation saving is
about 81% of the isolated benchmark's 88907 us encoding saving;
the workloads and measurement boundaries are not identical.
DMA staging changed by only 14 us. Latch time increased by 4014 us,
but the aggregate image-frame time still improved.

The optimized native and inverse scan times differ by 261 us
(0.011% of the native scan). These are two consecutive runs on
one board, not a population-level repeatability test. Keep the
generic split-table/unrolled implementation as the preferred candidate.
The operator supplied passing diagnostic logs but did not explicitly
confirm optical quality. The readbacks are logic observations, not
physical rail-voltage or waveform measurements. Optical equivalence
remains to be confirmed before treating the hardware validation as
complete. No explicit timing constants or waveform data changed.

Next, investigate DMA staging and the per-row transport overhead
without weakening power checks or the validated signal sequence.
Retain the detailed profiling for comparisons; make it optional
before final production performance measurements.

### Fused grayscale DMA-layout experiment

The combined split-table/unrolled core encoder is retained. The next
experiment combines grayscale encoding and the Inkplate-specific pixel
reversal and I2S word ordering in a single board-specific CPU pass.
It generates the 336-byte packed row (including zero padding) directly
from the 640-byte Gray4 source row. It needs two 256-byte lookup tables.
The live refresh path is unchanged, including uniform transport.

The existing CPU-only encoder benchmark also compares the production
encoder followed by uncached packing against the fused candidate.
It checks exact DMA bytes across all nine phases before timing three
rotated trials. Separate setup timings are logged. The two-stage
comparison does not model the live transport's identical-row cache,
descriptor sizing, DMA or electrical timings. The result is a CPU
upper-bound experiment, not evidence of live refresh savings.
The native chart has repeated rows, so any future integration must
consider cache behavior and avoid applying packing a second time.
No panel power is requested by this benchmark.

```sh
bash build-prepared-row-check.sh encoder-bench
espflash flash --monitor target/inkplate5v2-encoder-bench.elf
```

Uniform-frame performance work is deferred until the grayscale
optimization sequence is concluded.

#### Fused DMA-layout benchmark results

The operator ran the CPU-only benchmark at revision `b593d43`.
PSRAM capacity was 4194304 bytes; the 460800-byte source covered
720 rows and nine waveform phases. All candidates matched the legacy
encoder, and the fused DMA layout matched production encoding followed
by packing across all source rows and phases. No panel power was
requested.

| Trial (us) | Legacy | Split | Unrolled | Physical 12-bit | Production | Combined setup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 543264 | 492281 | 446567 | 553174 | 427751 | 12311 |
| 2 | 543264 | 492279 | 446565 | 553173 | 427742 | 12316 |
| 3 | 543269 | 492279 | 446561 | 553173 | 427744 | 12315 |
| Mean | 543265.7 | 492279.7 | 446564.3 | 553173.3 | 427745.7 | 12314.0 |

The integrated generic encoder reduces elapsed time by 21.26% relative
to the legacy encoder and by 4.21% relative to the experimental unrolled
implementation within this benchmark. Retain the combined generic
encoder for ordinary logical scanlines.

| Trial (us) | Two-stage | Fused | Setup two-stage | Setup fused |
| --- | ---: | ---: | ---: | ---: |
| 1 | 580152 | 454232 | 647 | 497 |
| 2 | 580191 | 454221 | 648 | 491 |
| 3 | 580147 | 454232 | 646 | 493 |
| Mean | 580163.3 | 454228.3 | 647.0 | 493.7 |

Fused encoding reduces combined elapsed time by 125935 us (21.71%),
from 89.53 to 70.10 us per row. Table initialization is also about
153 us shorter across all nine phases. These are three trials on
one board with a deterministic synthetic input, not a population test.

If the absolute saving transferred to the latest 3379192 us native
refresh unchanged, the projected duration would be 3253257 us
(3.73% reduction). This is only a projection. The benchmark excludes
the identical-row cache, descriptor sizing, transfer and latch
operations. Cache behavior on real images, code generation, extra
dispatch and row cadence may change the result.

The fused implementation merits an opt-in live grayscale path.
Keep the generic logical encoder, and leave the uniform-frame path
unchanged. Any direct DMA integration must preserve buffer ownership,
single-use preparation, fault shutdown, and cache invalidation when
switching between logical and packed rows. Verify exact DMA bytes,
native/inverse optical quality and timing before enabling by default.
No live-path changes or powered test are implied by this benchmark.

### Standalone DMA packer experiment

Prefer a localized packer optimization over adding an accelerated
framebuffer-to-DMA bus API unless the additional measured saving
justifies the abstraction change. The fused candidate remains a
benchmark control, not a planned default path. Retain the combined
generic encoder and defer uniform-frame transport changes.

The CPU-only encoder benchmark compares four complete row-conversion
paths in the same run:

- Existing generic encoder and scalar packer.
- Existing generic encoder and a 256-byte compile-time reversal LUT,
  with four-byte groups traversed in reverse order.
- Existing generic encoder and a portable four-byte bitwise transform
  using explicit little-endian byte conversion.
- Fused grayscale/DMA-layout candidate.

The two standalone candidates share length checks, reverse group
iteration and padding handling. Host tests compare every byte value
at every position against the current packer, with nonzero padding,
unaligned slices, length errors and output sentinels. The firmware
also verifies all DMA output bytes over nine waveform phases before
timing three trials. No live packing implementation, row cache,
DMA configuration, power sequencing or waveform has changed.

Build and run the existing `encoder-bench` mode after a verified
panel shutdown. Record the three DMA layout trial lines. The lookup
and bitwise timings include generic encoding, just like the original
two-stage timing. Neither needs per-phase table initialization
beyond the generic encoder. The benchmark excludes the identical-row
cache, so representative live-image testing and separate cache
evaluation remain necessary.

#### Standalone packer hardware results and selection

On revision `4da5d18`, all encoder and packed-layout comparisons
passed across all rows and phases. No panel power was requested.

| Trial (us) | Legacy | Split | Unrolled | Physical 12-bit | Production | Combined setup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 551465 | 474539 | 446298 | 552890 | 427827 | 12265 |
| 2 | 551466 | 474542 | 446298 | 552891 | 427826 | 12264 |
| 3 | 551468 | 474540 | 446294 | 552890 | 427823 | 12263 |

| Trial (us) | Scalar two-stage | Lookup | Bitwise | Fused | Setup two-stage | Setup fused |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 579741 | 509239 | 586534 | 454603 | 659 | 530 |
| 2 | 579769 | 509259 | 586532 | 454604 | 653 | 529 |
| 3 | 579774 | 509243 | 586538 | 454603 | 654 | 527 |
| Mean | 579761.3 | 509247.0 | 586534.7 | 454603.3 | 655.3 | 528.7 |

The lookup packer saves 70514 us (12.16%) compared with the scalar
two-stage path and recovers 56.34% of the fused candidate's measured
saving. The bitwise candidate is 1.17% slower than the scalar path.
The fused candidate saves an additional 54644 us compared with lookup
(1.62% of the last full refresh), insufficient to justify a new
framebuffer-to-DMA bus API at this stage.

Adopt the lookup implementation under the existing
`pack_inkplate5v2_scanline` name. The table is generated at compile
time from the original reversal function; no waveform or generic
encoder duplication is introduced. Retire the unused bitwise and
fused candidates from the library and retain their source in revision
`4da5d18`. The current benchmark keeps the old scalar packer as
its reference and measures the actual production lookup packer.
The independent host reference also checks padding, lengths and
untouched output bytes.

The generic combined encoder, row cache, DMA ownership, signal timing
and repeated-frame scanner are unchanged. Uniform preparation calls
the same packing helper as before, now using lookup; no uniform
transport tuning is attempted. If the measured uncached saving
transferred to the last native refresh unchanged, total time would
be about 3308678 us, or 2.09% less. This is a projection, not a
live measurement; repeated-row cache hits may reduce the benefit.
Validate native and inverse chart quality and shutdown before
proceeding to cache evaluation.

#### Live lookup-packer results

On revision `69b80d14`, the operator ran the native chart and inverse
on the same bus. Compare with the native result at `78c8f41` before
the lookup packer was adopted.

| Measurement (us) | Previous native | Lookup native | Lookup inverse |
| --- | ---: | ---: | ---: |
| Full refresh | 3379192 | 3360315 | 3355731 |
| Panel scan | 2449626 | 2429519 | 2429747 |
| Completed frames | 2448353 | 2428230 | 2428461 |
| Between frames | 1273 | 1289 | 1286 |
| Minimum frame | 30527 | 30582 | 30582 |
| Maximum frame | 106142 | 104979 | 105209 |
| Uniform frames (49) | 1496737 | 1499368 | 1499392 |
| Image frames (9) | 951616 | 928862 | 929069 |
| Row preparation | 453386 | 454486 | 454548 |
| DMA staging | 165151 | 140858 | 140828 |
| Transport | 170027 | 170530 | 170537 |
| Latch | 61006 | 60128 | 60305 |
| Logic preparation | 56788 | 57189 | 53769 |
| Bias preparation | 66564 | 66871 | 66898 |
| Shutdown | 715431 | 715994 | 714575 |

Both lookup runs completed 58 frames and 6480 individual rows.
After each run PCAL INPUT0=0x00, OUTPUT0=0xC0, DIR0=0xC7,
OUTPUT1=0xFE, DIR1=0xFE, PWR_GOOD=LOW and CLOCK_GATE=OFF were
reported. The inverse also passed framebuffer record verification.
Native staging decreased by 24293 us (14.71%), grayscale frames by
22754 us (2.39%), and full refresh by 18877 us (0.56%).
The native/inverse scan difference is 228 us. The isolated benchmark
predicted 70514 us saving without caching; the live staging saving
was about 34% of that. The difference may reflect repeated-row cache
hits and different measurement boundaries. Retain the lookup packer
for its localized improvement. Logs do not establish optical equivalence
or physical rail measurements; the operator has not explicitly reported
visual quality for these runs.

### Individual-row cache A/B experiment

Compare the normal firmware with a temporary build that bypasses the
identical-row cache only for individual row preparation. The repeated
frame scanner still uses the original cached preparation. The diagnostic
uses the same packer, buffer, descriptor setup, waveform, power checks,
timing constants and optimization level. The cache field is retained
in the diagnostic to avoid a larger structural change; uncached
preparation invalidates it and does not compare or copy the logical row.

Run the native chart and Christmas image with each build (separate
boot for each initial image), recording full logs and optical quality.
Use a successful shutdown before flashing the next image.

```sh
bash build-prepared-row-check.sh library-refresh
espflash flash --monitor target/inkplate5v2-library-christmas.elf
# ARM DIRECT LIBRARY NATIVE
# Reboot, then ARM DIRECT LIBRARY CHRISTMAS

bash build-prepared-row-check.sh library-refresh-no-cache
espflash flash --monitor target/inkplate5v2-library-no-cache.elf
# ARM DIRECT LIBRARY NATIVE
# Reboot, then ARM DIRECT LIBRARY CHRISTMAS
```

Compare individual-row staging and total image-frame time first.
The test does not directly count cache hits and does not remove
the cache storage from the diagnostic binary. Remove the temporary
feature and retain just the selected production policy once the
results are assessed. No uniform transport timing tuning is planned
until the grayscale work is complete.

#### First cache comparison: inconclusive

The operator identified the first set of runs on `9ca816b` as cached
and then supplied a second set reported as uncached. Row timing totals
matched exactly for every workload across the two sets, although total
refresh and shutdown times differed slightly.

| Run (us) | Cached full | Reported uncached full | Stage (both) | Image frames (both) |
| --- | ---: | ---: | ---: | ---: |
| Native | 3349163 | 3349166 | 138483 | 914446 |
| Inverse | 3346023 | 3344576 | 138370 | 914646 |
| Christmas | 3347616 | 3347620 | 136350 | 913025 |

Both sets passed shutdown diagnostics and the inverse framebuffer
verification. The first experiment lacked a firmware identity banner
and actual preparation counts. The unusually exact timing equality
does not establish that the uncached path executed or that caching
has no value. Do not select a production cache policy from these logs.

The follow-up prints the individual-row cache policy from the actual
library feature and the counts of successful cache hits and packing
operations. Counters include the 49 repeated-frame preparations,
so a successful native refresh should total 6529 preparations
(6480 individual plus 49 uniform). The uncached build can have at
most 49 cache hits, all from uniform-frame preparation. Counters are
per refresh in the log; inverse counts subtract the first refresh's
cumulative values. Instrumentation adds some CPU overhead to both
variants. The build script prints the selected feature, image and
SHA-256 checksum. Confirm different image hashes and the expected
serial policy and counts before comparing timings. No timing constants,
DMA configuration or uniform-frame path are changed.

#### Corrected cache comparison and production decision

The operator confirmed the duplicate measurements came from flashing
the cached image twice. They then flashed the correct uncached image
from the original A/B experiment (`9ca816b`), before the diagnostic
counters were introduced. The following comparison uses the first,
confirmed cached set and the corrected uncached set.

| Workload / measurement (us) | Cached | Uncached |
| --- | ---: | ---: |
| Native full refresh | 3349163 | 3304148 |
| Native scan | 2417473 | 2373906 |
| Native uniform frames | 1501675 | 1501879 |
| Native image frames | 914446 | 870737 |
| Native row preparation | 444493 | 441063 |
| Native staging | 138483 | 91395 |
| Native transport | 165266 | 172028 |
| Native latch | 63812 | 60292 |
| Inverse full refresh | 3346023 | 3302467 |
| Inverse scan | 2417734 | 2374211 |
| Inverse uniform frames | 1501731 | 1501937 |
| Inverse image frames | 914646 | 870969 |
| Inverse row preparation | 444711 | 441613 |
| Inverse staging | 138370 | 91184 |
| Inverse transport | 165254 | 172235 |
| Inverse latch | 63715 | 59320 |
| Christmas full refresh | 3347616 | 3304165 |
| Christmas scan | 2416000 | 2374019 |
| Christmas uniform frames | 1501653 | 1501881 |
| Christmas image frames | 913025 | 870881 |
| Christmas row preparation | 444145 | 440851 |
| Christmas staging | 136350 | 91752 |
| Christmas transport | 166279 | 172044 |
| Christmas latch | 63565 | 60397 |

All three corrected runs completed 58 frames (49 uniform and nine
drawing), with 6480 individual rows. Each reported PCAL INPUT0=0x00,
OUTPUT0=0xC0, DIR0=0xC7, OUTPUT1=0xFE, DIR1=0xFE, PWR_GOOD=LOW,
and CLOCK_GATE=OFF. The inverse verified the framebuffer record.
No explicit optical assessment or physical rail measurement was
supplied. Uncached minimum/maximum frame durations were
30634/96834 us (native), 30634/97038 us (inverse), and
30634/96857 us (Christmas).

Removing individual-row caching reduced staging by 47088 us
(34.00%), 47186 us (34.10%), and 44598 us (32.71%) respectively.
Full refreshes improved by 45015 us (1.34%), 43556 us (1.30%), and
43451 us (1.30%). The comparison and copy costs evidently outweigh
the avoided pack operations on these workloads, but the measurements
do not isolate those costs or establish a hit rate.

Remove the cache field, all cache comparison/copy logic, temporary
A/B features, counters and build variant. Keep the ELF checksum
output for future experiments. Prepare every individual row and
size the descriptor as before on a cache miss. The final simplified
implementation also packs once per repeated frame rather than
reusing a packed row across frames, so it differs slightly from the
tested uncached build (at most 49 additional row packs per refresh).
Within each repeated frame the existing immutable DMA buffer and
descriptor are still reused for all 720 rows. Do not change the
uniform scanner, signal guards, deadlines or power sequencing.
Retest the final production path on the native and inverse charts
and check optical quality before transport optimization.

The historical A/B commands above are retained as experiment
provenance and are no longer available on the current revision.
Use the normal `library-refresh` build for subsequent tests.

### Individual-row transport review and optional profiling

The corrected uncached native run measured 172028 us for 6480
individual transports (26.55 us per row). With the configured
16 MHz BCK and 336 bytes per row, nominal wire time alone is
21 us per row (136080 us total). This is an estimate based on
configuration, not a physical clock measurement. The difference
of roughly 36 ms includes descriptor preparation, FIFO/DMA/TX
resets, register operations, SPH/CKV callbacks, EOF handling,
waiting for TX idle, and instrumentation. These costs overlap
the transfer in places, so it is not an independently measured
CPU-only budget.

The reviewed sender already resides in IRAM, uses bounded polling,
checks descriptor errors and drains the FIFO before latching.
Avoid changing the validated reset sequence, removing descriptor
preparation or bypassing EOF/idle checks for this limited potential
gain. No individual or uniform transport register changes are
made in this step. Revisit only if a later measurement identifies
a worthwhile localized improvement.

Detailed row timing is now an opt-in library feature
`inkplate-row-profile`. The standard full-refresh build still
records frame/group/scan and power phase timings; row counts used
for correctness, fault handling, watchdog and all scan/transport
deadlines remain unchanged. The public timing struct retains its
row fields, which are zero when the feature is absent. The
instrumentation is compiled out of the hot path in the standard
build, rather than adding a runtime branch.

For a comparable cache-removal confirmation and profiling A/B,
build both variants at the same revision and size optimization
level. Check the printed ELF checksums and the serial row timing
line. Run the native chart and inverse on each; report optical
quality and the full logs.

```sh
bash build-prepared-row-check.sh library-refresh-profiled
espflash flash --monitor target/inkplate5v2-library-profiled.elf

bash build-prepared-row-check.sh library-refresh
espflash flash --monitor target/inkplate5v2-library-christmas.elf
```

The standard build prints "Individual-row profiling: DISABLED"
instead of the detailed row line. The profiled build still reports
all row totals. CI exercises both host policies and both ESP32
firmware builds. The earlier O2/O3 modes remain available for
experiments but the redundant O3 build is replaced in board CI
by the profiled variant.

Once the final uncached path and both profiling configurations
are validated, the grayscale optimization sequence can conclude.
Uniform-frame performance remains a separate investigation.

#### Final profiling A/B and grayscale optimization conclusion

On revision `7a6736e`, the operator tested the profiled and standard
builds, each with a native chart followed by an inverse on the same
bus. The standard build explicitly reported detailed row profiling
disabled. All three CI workflows passed on that revision.

| Measurement (us) | Profiled native | Profiled inverse | Standard native | Standard inverse |
| --- | ---: | ---: | ---: | ---: |
| Full refresh | 3290063 | 3285375 | 3264501 | 3261678 |
| Panel scan | 2358241 | 2358334 | 2332421 | 2333055 |
| Completed frames | 2356965 | 2357058 | 2331192 | 2331821 |
| Between frames | 1276 | 1276 | 1229 | 1234 |
| Minimum frame | 30631 | 30628 | 30738 | 30737 |
| Maximum frame | 95107 | 95323 | 91714 | 91963 |
| Uniform frames (49) | 1501617 | 1501628 | 1506961 | 1506968 |
| Image frames (9) | 855348 | 855430 | 824231 | 824853 |
| Row preparation | 440860 | 441125 | - | - |
| DMA staging | 93501 | 93531 | - | - |
| Transport | 164961 | 164751 | - | - |
| Latch | 56839 | 56797 | - | - |
| Logic preparation | 57416 | 54011 | 57890 | 54399 |
| Bias preparation | 67130 | 67174 | 67742 | 67771 |
| Shutdown | 716476 | 715057 | 715659 | 715664 |

All four refreshes completed 58 frames, including 49 uniform and
nine image frames. Both profiled runs counted 6480 individual rows.
All reported PCAL INPUT0=0x00, OUTPUT0=0xC0, DIR0=0xC7,
OUTPUT1=0xFE, DIR1=0xFE, PWR_GOOD=LOW, and CLOCK_GATE=OFF after
shutdown. Both inverse refreshes also passed framebuffer record
verification. The operator subsequently confirmed that both the native
chart and its inverse looked good. This closes the outstanding visual
acceptance check for the final grayscale optimization. The confirmation
is qualitative; no physical waveform or rail-voltage measurement was
performed, and the digital readbacks do not establish rail voltages.

Disabling detailed profiling reduced native image-frame time by
31117 us (3.64%) and full refresh time by 25562 us (0.78%).
The corresponding inverse reductions were 30577 us (3.57%) and
23697 us (0.72%). Uniform frames were about 5.34 ms slower in the
standard build. This is a whole-build comparison, not an isolated
measurement of timer-read overhead.

The standard native run took 3264501 us. Compared with the initial
public driver measurement of 4892116 us, the historical reduction
is 33.27%, or 1627615 us. Earlier revisions used different artwork
and instrumentation, so this is a development trend, not a controlled
A/B experiment. Retain the combined generic encoder, standalone
lookup packer, uncached preparation and optional detailed profiling.
No further individual-row transport register optimization is planned
without evidence of a substantial benefit. The grayscale optimization
work is concluded, with passing CI, successful native/inverse refreshes,
verified digital shutdown and operator-confirmed optical quality.

The next investigation is uniform-frame scanning. The standard
native measurement is 1506961 us for 49 uniform frames, versus the
previously recorded Soldered reference uniform scan of 853772 us
for 49 frames. These are historical measurements with potentially
different timing boundaries. The gap is 653189 us, or about 13.33 ms
per uniform frame. Use a matched measurement before attributing it
to a specific mechanism. Preserve the four validated vertical CKV
low guards, latch timing, power sequence, bounded polling and shutdown
checks. Do not equate logic readbacks with physical timing or rail
measurements.

## Uniform-frame investigation: separate safety cost from scanning

The 653189 us difference at b8ca5c0 is an end-to-end frame-group
comparison, not a pure I2S comparison. Rust's start_frame records time
before verify_live_rails; the vendor trace begins immediately before
vscan_start, after einkOn and buffer/descriptor setup. Both include the
230 us settle. Both use 720 rows of 336 bytes, nominal 16 MHz BCK, and
49 uniform frames (48 conditioning and one final idle). Vendor clean()
prepares the descriptor once per cleaning group; Rust once per frame.
Neither packs grayscale pixels per uniform row.

The existing guarded vendor control (ffeb29b) cleared correctly at
about 19925 us/frame versus 17572 us for its unguarded control. The
older guarded Rust dry scanner ran at 23348–23467 us/frame; the
7224989 traces showed about 23906 us/frame plus 6135 us between frames
and about 1656 us of gate start. Cached SPV reduced gate start to
728 us, but did not solve optical cleaning; the four CKV low guards
were the actual correction (16b0d20). Do not remove any guards or
repeat the padding, SOSF, clock or added-gap experiments.

The current Rust pre-frame verification performs 14 individual I2C
register reads (PGOOD, ten expander reads, ENABLE, INT1 and INT2).
The pinned esp-hal I2C config defaults to 100 kHz. At 36 SCL clocks
per one-byte combined register read, this alone accounts for a nominal
5.04 ms/frame, before START/STOP and software overhead. The two SPV
read-modify-writes add a nominal 1.26 ms within vertical start.
These are estimates, not measured bus timings. The previous 6.1 ms
gap is consistent with the safety checks now inside the frame timer.

The Rust uniform sender and pinned Soldered UtilI2S::sendDataI2S
both reset TX/FIFO/DMA, configure burst mode and the descriptor link,
start DMA, drive SPH/CKV and poll EOF for each row. Rust additionally
clears pending flags before start, checks descriptor errors, reads
frame/row clocks for bounded timeouts, invokes generic pin callbacks,
uses three explicit latch guards, counts rows and stops at frame end.
Do not remove those checks or assume compiler overhead without
measurement. The old unguarded dry result is not a powered target.

First experiment: use the existing optional profiling build, now
reporting uniform rail check, vertical start, sender (staging through
last row and transport cleanup) and residual frame overhead (including
settle). It adds only frame-level timestamps and counters; the standard
build has no added timing reads, and no signal, power, timeout or
encoder behavior changes. The measured sender includes the ordinary
row fallback if a transport does not support repeated frames. Compare
rail-excluded frame time against the guarded vendor reference, and
compare standard/profiling builds as a whole; instrumentation may
perturb timing. The new numbers are not yet hardware validated.

```sh
bash build-prepared-row-check.sh library-refresh-profiled
espflash flash --monitor target/inkplate5v2-library-profiled.elf
```

Arm `ARM DIRECT LIBRARY NATIVE`, then `ARM DIRECT NATIVE INVERT` only
following the verified first shutdown. Record both Uniform phases lines,
Frame groups, full scan, shutdown and optical observations. Stop on
any fault or unverified shutdown. For the uninstrumented control use
the standard build below. The next localized optimization candidate
is reducing I2C overhead without dropping checks, for example paired
register reads or a supported faster I2C rate; verify device and board
constraints and isolate changes before testing. If sender time dominates
the residual gap, profile the existing sender in small samples before
changing register or GPIO operations. No alternate scanner is needed.

### Measured phase breakdown (5a5dcd5, 2026-12-11)

The operator ran the profiled native chart and its inverse on the same
bus. Both completed 58 frames (49 uniform and nine image), with 6480
individual rows and verified shutdown. The inverse also verified the
framebuffer record. All three CI workflows passed on 5a5dcd5.

| Measurement (us) | Native | Inverse |
| --- | ---: | ---: |
| Full refresh | 3295972 | 3292689 |
| Panel scan | 2366394 | 2366463 |
| Uniform frames | 1496714 | 1496720 |
| Rail check | 284227 | 284226 |
| Vertical start | 74375 | 74372 |
| Sender | 1126362 | 1126363 |
| Other | 11750 | 11759 |
| Image frames | 868373 | 868414 |
| Shutdown | 715420 | 715417 |

Uniform frames differ by only 6 us. Per frame: 30.545 ms total,
5.801 ms rail check, 1.518 ms vertical start, 22.987 ms sender and
0.240 ms other. Excluding rail checks gives 24.745 ms/frame, about
4.82 ms slower than the historical guarded vendor control. That
comparison is approximate: the vendor starts its timer after
descriptor preparation and does not stop/reset the transmitter at the
frame boundary. The measured safety cost confirms the I2C hypothesis;
it is not a reason to remove checks. No optical observation was
supplied with these logs; digital success does not prove optical or
electrical equivalence.

### Next experiment: Fast-mode I2C, logic-only first

TI TPS65186 datasheet SLVSB04A section 7.6 and NXP PCAL6416A rev 7.1
table 35 both specify up to 400 kHz and a maximum Fast-mode rise time
of 300 ns. The V1.1.0 board BOM also lists a PCF85063A RTC, which
supports 400 kHz. See:

- https://www.ti.com/lit/ds/symlink/tps65186.pdf
- https://www.nxp.com/docs/en/data-sheet/PCAL6416A.pdf
- https://www.nxp.com/products/PCF85063A
- https://github.com/SolderedElectronics/Soldered-Inkplate-5-Gen2-hardware-design

The board revision, assembled pull-ups, capacitance and rise times have
not been electrically verified. The vendor source calls Wire.begin()
without specifying a higher rate. Do not treat datasheet device limits
as board-level validation. Disconnect any external Qwiic peripherals
before the experiment. No physical timing claim is made.

Increasing I2C speed could save approximately 3.78 ms/frame of nominal
rail-read wire time plus 0.945 ms/frame for the two SPV read-modify-writes
(about 274 ms across all 58 frames, before software overhead). It also
changes vertical timing and inter-frame cadence, so an eventual
powered comparison must check optical results. No CKV low guards or
other requested delays may be shortened.

The temporary clock-probe-fast-i2c build at dabd1ee4 selected 400 kHz instead of
100 kHz in the existing logic-only frame probe. The feature implies
clock-probe and cannot be combined with the powered modes. The
standard firmware remains at 100 kHz. The transaction timeout, preflight,
logic supply checks, pin/DMA control and verified shutdown are unchanged.
Both variants print the requested I2C frequency. No new scanner,
power state, register sequence or HAL patch is introduced.

Historical commands for dabd1ee4 (the temporary build is retired):

```sh
bash build-prepared-row-check.sh clock-probe-fast-i2c
espflash flash --monitor target/inkplate5v2-clock-probe-fast-i2c.elf
```

Check the boot log for 400 kHz and LOGIC SUPPLY ONLY. Arm
`ARM PROBE FRAME` once. Expect 720/720 rows, zero count mismatches,
SPH-low 320/320, no bias request and verified shutdown. Record the
entire log. Stop on any failure, do not arm a powered operation, and
disconnect power if shutdown is uncertain. This is a feasibility
check, not a benchmark of the repeated-frame sender or certification
of I2C signal integrity. If successful, consider a separate controlled
powered A/B at 400 kHz with the existing profiling firmware and
identical optical checks. If unsuccessful, retain 100 kHz and
investigate paired register reads instead. Remove temporary build
variants when the outcome has been documented.

### Logic-only Fast-mode result (dabd1ee4, 2026-12-11)

All three CI workflows and Codex review passed on dabd1ee4. The
operator reported 720/720 rows, zero count mismatches, SPH-low
320/320, and 37591 us for the frame with PCNT sampling and settle.
The first four AA/55/00/FF rows each had CL=336 and LE=1, with
D0/D1-high counts 0/320, 320/0, 0/0 and 320/320 respectively.
PCAL INPUT0=00 OUTPUT0=C0 DIR0=C7 OUTPUT1=FE DIR1=FE;
PGOOD low, clock gate off, bias never requested, verified shutdown.
The supplied excerpt omits the boot frequency banner, so attribution
to the 400 kHz build assumes the intended image was flashed. This
is digital feasibility evidence, not a measured SCL waveform, analog
rail verification, or a uniform-sender benchmark. The temporary
logic-only build is now retired; its source remains in dabd1ee4.

### Powered Fast-mode comparison (historical, 618838b)

The temporary build library-refresh-profiled-fast-i2c used the
same profiled native/inverse firmware, release size optimization,
scan deadlines, watchdog, power preflight, rail verification,
waveform, CKV and latch guards and shutdown path. Only the requested
I2C rate differs (400 instead of 100 kHz). The standard and profiled
control builds remain at 100 kHz. No new library feature or state
machine is introduced. I2C failures still fault the bus and attempt
verified shutdown; a bus failure can prevent software from verifying
that the panel is off. Do not attach external I2C peripherals during
this test. Use the verified backup/recovery procedure.

Historical comparison procedure (the temporary build is retired):
from 618838b, build the 100 kHz control and 400 kHz comparison:

```sh
bash build-prepared-row-check.sh library-refresh-profiled
bash build-prepared-row-check.sh library-refresh-profiled-fast-i2c
```

Flash the control first, verify the boot banner requests 100 kHz,
and run ARM DIRECT LIBRARY NATIVE followed by ARM DIRECT NATIVE INVERT
only after successful verified shutdown. Record the full logs and
optical quality (white/black, all eight shades, fine detail and
residual image). After verified shutdown, flash the comparison:

```sh
espflash flash --monitor target/inkplate5v2-library-profiled.elf
# Complete native/inverse and close monitor before the next flash.
espflash flash --monitor target/inkplate5v2-library-profiled-fast-i2c.elf
```

Verify the second boot banner requests 400 kHz. Repeat the same
native/inverse commands under comparable conditions, retaining the
logs and optical observations. Stop on any error, unexpected
appearance or unverified shutdown; disconnect power if shutdown is
uncertain and do not immediately retry. If necessary restore the
100 kHz firmware only after the panel is safely off. Compare
uniform rail, gate, sender and residual timings separately, along
with full refresh, all 58 frames, 6480 individual rows and shutdown.
A faster rail check must not be interpreted as faster DMA. The
estimated wire-time saving is about 274 ms across all 58 frames,
not a measured improvement. Promotion requires successful optical
and digital validation; remove the comparison feature after deciding.

### Powered Fast-mode result and promotion (618838b, 2026-12-11)

All three CI workflows and independent Codex review passed on 618838b.
The operator confirmed the boot banner requested 400 kHz and reported
good optical results for the native chart and its inverse. Both
completed 58 frames (49 uniform and nine drawing), 6480 individual
rows and verified digital shutdown. The inverse also verified the
framebuffer record on the same bus.

| Measurement (us) | 100 kHz native | 400 kHz native | 400 kHz inverse |
| --- | ---: | ---: | ---: |
| Full refresh | 3295972 | 2923714 | 2923363 |
| Panel scan | 2366394 | 2070383 | 2070707 |
| Uniform frames | 1496714 | 1246866 | 1246901 |
| Uniform rail check | 284227 | 83604 | 83603 |
| Uniform vertical start | 74375 | 24856 | 24850 |
| Uniform sender | 1126362 | 1126624 | 1126655 |
| Uniform other | 11750 | 11782 | 11793 |
| Image frames | 868373 | 822227 | 822500 |
| Logic preparation | 56813 | 25568 | 24855 |
| Bias preparation | 66538 | 44144 | 44181 |
| Shutdown | 715420 | 692809 | 692809 |
| Individual row prepare | 444875 | 444185 | 444395 |
| Individual row stage | 92588 | 92782 | 92730 |
| Individual row transport | 166318 | 165709 | 165648 |
| Individual row latch | 62696 | 63921 | 64059 |

The native comparison is against the earlier 5a5dcd5 profiled control,
not a new same-commit 100 kHz run. The same source-level refresh path
and size optimization were used, but build layout and run conditions
can differ. Full refresh improved by 372258 us (11.29%), panel scan
by 296011 us (12.51%) and uniform frames by 249848 us (16.69%).
Uniform rail check and vertical initialization saved 200623 and
49519 us respectively. The sender changed by only +262 us (0.023%).
Logic preparation, bias preparation and shutdown also benefited.
The 400 kHz native and inverse uniform totals differ by only 35 us.

Promote 400 kHz for the library-refresh firmware family, including
the optional profiling build. Remove the temporary Cargo feature,
ELF build command and redundant CI build. Unrelated diagnostic
firmware retains 100 kHz. The library still accepts caller-owned I2C;
there is no change to its API, generic architecture, timing guards,
DMA sender, rail checks, transaction timeout, deadlines or waveform.
Applications targeting this board may request 400 kHz explicitly
when all devices and board wiring permit it. The operator's results
support this board configuration, not electrical certification of
all units or external peripherals.

The promoted standard build at 181d5c3 passed all three CI workflows
and independent Codex review. Following the requested unprofiled
native/inverse regression, the operator reported "Works fine."
The final acceptance is qualitative: no additional timing, frame
counts, boot banner or shutdown log was supplied. The detailed
digital and timing evidence above remains from 618838b. No separate
temporary Fast-mode ELF is needed.

The remaining uniform scan cost at 400 kHz is 25.446 ms/frame,
or 23.740 ms/frame excluding live rail checks. The historical
guarded vendor control took about 19.925 ms/frame; the residual
rail-excluded difference is about 3.815 ms/frame (187 ms over
49 frames). This is an approximate comparison with different
instrumentation and frame/descriptor boundaries. The sender takes
22.992 ms/frame, about 31.93 us per row including one-time staging
and cleanup. Further I2C caching or paired reads now have much
smaller potential savings. Even eliminating the entire approximate
187 ms rail-excluded difference would save only 6.4% of the latest
full refresh; that difference is not a proven recoverable cost.

### Final performance conclusion

The operator agreed to end full-refresh optimization and prioritize
maintainability. The latest measured profiled refresh of 2923714 us
is about 40.2% shorter than the initial public driver measurement of
4892116 us. This is a historical development trend across different
builds, artwork and instrumentation, not a controlled benchmark.
The I2C optimization alone saved 11.29% against the earlier profiled
native control. The standard unprofiled build is qualitatively
validated, but its final duration has not been measured here.

Retain the generic EPDPi architecture, combined grayscale encoder,
standalone LUT packer, uncached row preparation, stock HAL, shared
scan and power path, optional profiling, CPU-only benchmark and
logic-only diagnostics. Retire the unused O2/O3 experiment commands;
their results and source remain available in history. Do not pursue
register caching, custom delay loops, alternate scanners, faster
panel clocks or shortened power sequencing merely to reduce this
remaining difference. Preserve the four vertical CKV low guards,
three row latch guards, 500 ms settling dwell, 50 ms post-sleep guard,
rail verification, bounded polling and fault-latched shutdown.

Further substantial gains would require reducing the work performed,
for example through partial refresh or alternative validated waveforms.
Those are separate future projects with independent optical, ghosting,
power and repeated-update validation. No such work is started here.
Full-refresh performance work is closed.

## Build and run

Before flashing, follow the [backup and ROM recovery procedure](../../docs/inkplate5v2-recovery.md).
Install the ESP Rust toolchain for classic ESP32 and espflash. From this
directory, run:

```sh
bash build-prepared-row-check.sh library-refresh
espflash flash --monitor target/inkplate5v2-library-christmas.elf
```

The previous `direct-library-refresh` build name is an alias with the
historical output filename. The standard build selects
`esp32,inkplate-full-refresh` in epdpi-esp and requests 400 kHz I2C.
The optional profiled build also requests 400 kHz. Use only a bus
whose attached devices and wiring support Fast-mode; the example
assumes the onboard devices without external Qwiic peripherals.

After the serial prompt, enter one of the following commands:

- `ARM DIRECT LIBRARY CHRISTMAS` renders the sample grayscale image.
- `ARM DIRECT LIBRARY NATIVE` renders an independent native-resolution
  test chart: eight gray bands, vertical/horizontal/checkerboard detail
  at 1, 2 and 4 pixels, and asymmetric registration marks.
- After the native chart completes with all 58 frames, a verified off
  state and matching framebuffer record, `ARM DIRECT NATIVE INVERT`
  is offered for one additional refresh on the same bus. Do not reboot
  before entering it. No third refresh runs.

The arming prompt times out after 60 seconds. A failed operation halts;
do not repeatedly arm a failing test. The default firmware without
features is read-only and does not construct the display output pins.

## Application integration

Use the development source of both crates with the pinned esp-hal
revision in Cargo.toml. The board example demonstrates exclusive GPIO
and I2S ownership, PSRAM allocation, I2C preflight and timeouts, an
explicit `with_full_refresh()` authorization, and a 10 s watchdog.
The bus enforces a 6 s scan deadline, verifies live rails for each frame,
and attempts fault-latched shutdown on errors. Reset or cancellation
can interrupt software cleanup; logic readbacks do not prove physical
rail voltages.

The public `EpdDisplay` API uses two 460,800-byte Gray4 framebuffers
and a 336-byte scanline. `Quality16` maps adjacent logical levels to
eight physical grays and uses 48 cleaning frames, nine drawing frames
and one final idle frame. `Clear` uses the cleaning and idle frames.
Other refresh modes are rejected for this panel. The four explicit
1 us CKV low guards at vertical start are required, not optional
performance tuning.

## Historical diagnostics

The original staged bring-up instructions, test commands, measurements
and investigation notes are retained in [BRINGUP-HISTORY.md](BRINGUP-HISTORY.md).
They describe experimental paths and superseded build instructions;
use the standard build above for normal applications. The patched HAL firmware modes have been retired. Their source and patch
can be recovered from commit bad97e3 if needed. The direct I2S row/repeated-frame probes and low-voltage diagnostics
remain available. Fixed-image experiments, including bitmap cleaning,
pacing and alternate pad drive, have also been retired; their sources
remain in commit 59d6403. The public framebuffer path replaces them.
Tests now exercise the public clear and drawing error paths.

See also the [board research](../../docs/inkplate5v2-research.md),
[waveform research](../../docs/inkplate5v2-waveform-research.md) and
[PMIC hardening notes](../../docs/inkplate5v2-pmic-hardening.md).

The normal library feature is now `inkplate-full-refresh`; the previous
`inkplate-direct-full-refresh` is a compatibility alias. The shared
`inkplate-scan` feature selects the validated direct I2S register profile
and automatic stop for the logic-only probe and full refresh. The
logic-only firmware build `clock-probe` (alias `direct-stop-probe`) offers
the existing ARM PROBE REFERENCE, ARM PROBE REPEAT and ARM PROBE FRAME
commands with bias locked. Retired clock/FIFO comparison variants are
in the Git history. Full refresh still requires explicit authorization.
