# epdpi

Drivers for raw-parallel e-paper displays, where the MCU drives the panel's gate and source
drivers over an 8-bit bus and runs the waveform itself. `no_std`, `embedded-hal` 1.0, blocking
or async.

| Crate | What |
| :--- | :--- |
| [`epdpi`](epdpi) | The driver: panels, waveforms, frame buffer, portable GPIO bus. No vendor HAL. |
| [`epdpi-esp`](epdpi-esp) | Faster buses for ESP32-S3 (LCD_CAM DMA, GPIO) and classic ESP32 (I2S1 DMA, Inkplate 5 Gen 2). |

```toml
epdpi = "0.3"
epdpi-esp = { version = "0.3", features = ["esp32s3"] }   # ESP32-S3 only
```

Tested on an M5Stack PaperDIY and a LilyGo T5 4.7 S3 V2.4, both with the ED047TC1 panel.
The Inkplate 5 Gen 2 (ED052TC4, 1280 x 720, eight physical gray levels) now also
has hardware-tested blocking full refreshes using the stock pinned esp-hal and direct I2S1.
See the [Inkplate board example](firmware/inkplate5v2-bringup) and [ESP crate README](epdpi-esp).
The Inkplate support described here is in the development branch, not a claim about a
published crates.io version.
Examples for the LilyGo live in [`rust-lilygot5-47-s3-examples`](https://github.com/melastmohican/rust-lilygot5-47-s3-examples). Ports of
the Arduino sketches live in [`rust-m5paperdiy-examples`](https://github.com/melastmohican/rust-m5paperdiy-examples),
the blocking ones in its `blocking/` folder and the async twins in `async/` (the bring-up diagnostics are on its `bringup` branch).

Licensed under the GNU General Public License v3.0 only (see [`LICENSE`](LICENSE)).
