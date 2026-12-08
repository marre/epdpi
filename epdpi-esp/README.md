# epdpi-esp

ESP32 buses for [`epdpi`](../epdpi), the `no_std` driver for raw-parallel e-paper displays.
They exist because the 16-gray waveforms are built for M5GFX's row data phase of 15.5 us
(computed: 248 bytes at 16 MHz), which GPIO bit-banging (about 250 us a row) cannot reach.

| Bus | Row data phase | Needs |
| :--- | :--- | :--- |
| `fast_bus::Esp32s3Bus` | about 62 us | no feature, writes the S3 GPIO registers |
| `lcd_bus::LcdBus` | about 22 us measured | `esp32s3` feature |
| `shift_reg_bus::ShiftRegBus` | set by the row time, 22 us by default | `esp32s3` feature |
| `i2s_parallel::Esp32I2sTx` | depends on configured I2S1 clock; unmeasured | `esp32` feature |

The 6.5 us that `LcdBus` takes over the computed 15.5 us is the `send()` setup, which was not
isolated. A whole `LcdBus` row takes about 117 us (computed, not measured here), against about
91 us for M5GFX.

## Wiring

| Wiring of the control lines | Bus |
| :--- | :--- |
| CKV, LE, SPV, OE and PWR on plain GPIO (M5Stack PaperDIY) | `lcd_bus::LcdBus` |
| STV, latch, OE, mode and the panel rails behind a 74HC595 style shift register (LilyGo T5 4.7 S3 V2.4) | `shift_reg_bus::ShiftRegBus` |
| Inkplate 5 Gen 2, ED052TC4 with PCAL6416A and TPS65186 | `inkplate5v2_bus::Inkplate5v2Bus` |
| Anything else | your own `EpdParallelBus` |

A bus fits one wiring: the edge sequence, the order of the panel rails and the row timing
differ between boards. `ShiftRegBus` uses `shift_reg::ShiftReg`, which also runs on the host.

## Chips

The ESP32-S3 LCD_CAM buses are tested on the PaperDIY and LilyGo boards.
Classic ESP32 I2S1 parallel DMA is available behind the `esp32` feature.
The board-specific Inkplate 5 Gen 2 direct I2S path is hardware-tested in blocking
mode. The chip is a Cargo feature, as in `esp-hal`.

```toml
epdpi = "0.3"
epdpi-esp = { version = "0.3", features = ["esp32s3"] }
```

For classic ESP32 I2S1:

```toml
epdpi-esp = { version = "0.3", features = ["esp32"] }
```

The `i2s_parallel` module documents the generic HAL pin setup and scanline byte ordering.

## Inkplate 5 Gen 2

For the ED052TC4 board use the development source of both crates and enable
`esp32,inkplate-direct-full-refresh` on `epdpi-esp` (blocking). The board-specific
`Inkplate5v2Tx`, `Inkplate5v2Power` and `Inkplate5v2Bus` own the panel signals,
PCAL6416A, TPS65186 and I2S1. Construction alone cannot enable panel bias.
The caller must explicitly call `with_full_refresh()`, provide exclusive board
peripheral ownership, perform boot preflight and supervise updates with a watchdog.
The tested example uses a 20 ms I2C software timeout and a 10 s watchdog;
the bus retains a 6 s scan deadline, per-frame power checks and fault-latched shutdown.

Use the [board firmware](../firmware/inkplate5v2-bringup) for the concrete pin,
DMA, PSRAM and power setup. Its `library-refresh` build uses the validated direct
sender with the stock pinned esp-hal. No custom HAL patch is needed. The former
`direct-library-refresh` spelling is an alias. Historical patched-HAL firmware experiments have been retired; their
host regression tests and recorded results remain available.

The two Gray4 framebuffers each require 460,800 bytes (PSRAM in the example);
the scanline/DMA buffer holds 336 bytes. The panel supports eight physical
grays via `Quality16` and the full `Clear` waveform; unsupported refresh
modes are rejected before power-on. Native-resolution and two consecutive
public full refreshes on the same bus have passed, about 3.42 s each including
ramp and shutdown. The board-specific powered path is blocking only.
This is development-branch support, not a claim about the published 0.3 crate.

The ESP transports use the `unstable` APIs from esp-hal commit
`7d89defe15b838fd0171f168c84c5d684748b65a`, which fixes classic ESP32 I2S TX startup.
Applications using these transports must use the same Git source and revision because
HAL types appear in the public API. See the bring-up firmware manifest for an example.

## Async

The LCD buses work in blocking and in async mode. For the async API turn off default features on
both crates. In async mode `LcdBus` and `ShiftRegBus` await the DMA transfer of each row and takes a `DelayNs` for
its short waits, so the CPU is free between rows. On a PaperDIY an async refresh took about 5 to
40 percent longer than a blocking one, depending on the mode: the per-row await is a bigger share
when rows are cheap to build.

## Status

The classic ESP32 direct Inkplate path has host regression tests, Xtensa builds
and successful optical tests. PMIC register and logic readbacks confirm software
shutdown checks; physical rail voltages and pulse widths remain unmeasured.
Hardware validation is limited to the tested full-refresh modes.

`LcdBus` and `fast_bus` are tested on an M5Stack PaperDIY, in both modes. `ShiftRegBus` runs on a LilyGo T5 4.7 S3 V2.4, in both modes, with the examples of [`rust-lilygot5-47-s3-examples`](https://github.com/melastmohican/rust-lilygot5-47-s3-examples). See the `rust-m5paperdiy-examples` repository (`blocking/` and `async/`, the bus diagnostics are on its
`bringup` branch) for tests of both buses.
