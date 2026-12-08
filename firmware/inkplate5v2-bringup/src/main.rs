//! Minimal classic-ESP32 Inkplate 5 Gen 2 board bring-up firmware.
//!
//! The default image reads PCAL6416A registers. The opt-in low-voltage
//! modes exercise preparation and shutdown with panel bias off.
//! The separate bias mode requires a fresh serial command and never scans.
//! Do not flash ANY experimental firmware until the board's full-flash
//! backup and ROM recovery procedure have been independently verified.

#![no_std]
#![no_main]

#[cfg(any(feature = "clock-probe", all(feature = "direct-clear-dry", not(feature = "direct-clear-powered"))))]
mod clock_probe;
#[cfg(any(feature = "library-refresh", feature = "comparison-refresh"))]
mod epdpi_example;

#[cfg(feature = "comparison-refresh")]
use epdpi_esp::inkplate5v2_bus::MonoPattern;
#[cfg(feature = "comparison-refresh")]
use epdpi_example::ExampleImage;

use esp_backtrace as _;
use epdpi_esp::inkplate5v2_power::{ExpanderSnapshot, Inkplate5v2Power};
use esp_hal::{
    delay::Delay,
    i2c::master::{Config as I2cConfig, I2c, SoftwareTimeout},
    main,
    time::{Duration, Instant},
};

#[cfg(any(feature = "low-voltage-prep", feature = "pmic-bias-check", feature = "board-row-check"))]
use epdpi_esp::inkplate5v2_bus::{Inkplate5v2Bus, Inkplate5v2DirectPins, Inkplate5v2Tx};
#[cfg(any(feature = "low-voltage-prep", feature = "pmic-standby-check", feature = "pmic-logic-check", feature = "pmic-bias-check"))]
use epdpi_esp::inkplate5v2_power::PmicSnapshot;

#[cfg(any(
    all(feature = "library-refresh", feature = "mono-dry-check"),
    all(feature = "direct-clear-dry", any(feature = "mono-first-refresh", feature = "comparison-refresh", feature = "clock-probe")),
    all(feature = "clock-probe", any(
        feature = "mono-dry-check", feature = "comparison-refresh", feature = "library-refresh",
    )),
    all(feature = "low-voltage-prep", feature = "pmic-standby-check"),
    all(feature = "low-voltage-prep", feature = "pmic-logic-check"),
    all(feature = "pmic-standby-check", feature = "pmic-logic-check"),
    all(feature = "board-row-check", any(
        feature = "low-voltage-prep", feature = "pmic-standby-check", feature = "pmic-logic-check",
        feature = "pmic-bias-check",
    )),
    all(feature = "pmic-bias-check", any(
        feature = "low-voltage-prep", feature = "pmic-standby-check", feature = "pmic-logic-check",
    )),
))]
compile_error!("Select exactly one bring-up mode.");

#[cfg(any(feature = "low-voltage-prep", feature = "pmic-bias-check", feature = "board-row-check"))]
use esp_hal::{
    dma_tx_buffer,
    gpio::{Flex, Pin},
};

esp_bootloader_esp_idf::esp_app_desc!();

#[cfg(feature = "comparison-refresh")]
#[derive(Clone, Copy)]
enum ComparisonChoice {
    Direct(MonoPattern),
    HalBands { grayscale: bool, eof: bool },
    Library(LibraryUpdate),
}

#[cfg(feature = "comparison-refresh")]
#[derive(Clone, Copy)]
enum LibraryUpdate {
    Image(ExampleImage),
    Clear,
    BckClear,
    EofClear,
    RecoveryClear,
}

#[cfg(feature = "comparison-refresh")]
impl LibraryUpdate {
    fn label(self) -> &'static str {
        match self {
            Self::Image(ExampleImage::Christmas) => "Christmas refresh",
            Self::Image(ExampleImage::GrayscaleTest) => "GrayscaleTest refresh",
            Self::Image(ExampleImage::LightShades) => "light-shade test refresh",
            Self::Clear => "white clear",
            Self::BckClear => "white clear (I2S1 BCK)",
            Self::EofClear => "white clear (I2S1 BCK, SPH released at DMA EOF)",
            Self::RecoveryClear => "recovery clear",
        }
    }
}

fn log_snapshot(snapshot: ExpanderSnapshot) {
    esp_println::println!(
        "PCAL INPUT0=0x{:02X} OUTPUT0=0x{:02X} DIR0=0x{:02X}",
        snapshot.input_port0,
        snapshot.output_port0,
        snapshot.direction_port0
    );
    esp_println::println!(
        "PCAL OUTPUT1=0x{:02X} DIR1=0x{:02X}; PWR_GOOD={} CLOCK_GATE={}",
        snapshot.output_port1,
        snapshot.direction_port1,
        if snapshot.pgood_pin_high() { "HIGH" } else { "LOW" },
        if snapshot.clock_enabled() { "ON" } else { "OFF" }
    );
    esp_println::println!("PGOOD is a logic reading, NOT a physical rail-voltage measurement.");
}

#[cfg(any(feature = "low-voltage-prep", feature = "pmic-standby-check", feature = "pmic-logic-check", feature = "pmic-bias-check", feature = "board-row-check"))]
fn halt() -> ! {
    loop { core::hint::spin_loop(); }
}

#[cfg(feature = "low-voltage-prep")]
fn check_transition(initial: ExpanderSnapshot, actual: ExpanderSnapshot, released: bool) -> bool {
    // Preserve unrelated output latches and directions; ignore unrelated
    // input levels and the floating OE/GMOD/SPV levels after release.
    let input_mask = if released { 0xb8 } else { 0xbf };
    actual.input_port0 & input_mask == 0
        && actual.output_port0 == initial.output_port0 & !0x3f
        && actual.direction_port0 == (initial.direction_port0 & !0x3f) | if released { 7 } else { 0 }
        && actual.direction_port0 & 0x80 != 0
        && actual.output_port1 == (initial.output_port1 & !1) | u8::from(!released)
        && actual.direction_port1 == initial.direction_port1 & !1
        && actual.input_port1 & 1 == u8::from(!released)
}

#[cfg(any(feature = "low-voltage-prep", feature = "pmic-standby-check", feature = "pmic-logic-check", feature = "pmic-bias-check"))]
fn log_pmic(snapshot: PmicSnapshot) {
    esp_println::println!(
        "TPS65186 standby: REVID=0x{:02X} ENABLE=0x{:02X} PG=0x{:02X} VADJ=0x{:02X}",
        snapshot.revision, snapshot.enable, snapshot.power_good, snapshot.vadj
    );
    esp_println::println!(
        "Factory VCOM={} mV (configured, not measured); VCOM1=0x{:02X} VCOM2=0x{:02X}",
        snapshot.configured_vcom_mv(), snapshot.vcom1, snapshot.vcom2
    );
    esp_println::println!(
        "Factory sequencer UP={:02X}/{:02X} DOWN={:02X}/{:02X}",
        snapshot.upseq0, snapshot.upseq1, snapshot.dwnseq0, snapshot.dwnseq1
    );
}

#[cfg(not(feature = "board-row-check"))]
fn wait_for_next_snapshot() {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        core::hint::spin_loop();
    }
}

#[cfg(any(feature = "pmic-bias-check", feature = "board-row-check"))]
fn wait_for_arm<T: Copy>(
    rx: &mut esp_hal::uart::UartRx<'_, esp_hal::Blocking>,
    commands: &[(&str, T)],
) -> Option<T> {
    // A buffered command from before the prompt must never arm the test.
    let mut byte = [0];
    for _ in 0..128 {
        if !rx.read_ready() {
            break;
        }
        rx.read(&mut byte).ok()?;
    }
    if rx.read_ready() {
        return None;
    }
    esp_println::println!("Send one of these commands followed by Enter within 60 seconds:");
    for &(command, _) in commands {
        esp_println::println!("  {command}");
    }

    let started = Instant::now();
    let mut input = [0; 32];
    let mut count = 0;
    while started.elapsed() < Duration::from_secs(60) {
        if !rx.read_ready() {
            core::hint::spin_loop();
            continue;
        }
        rx.read(&mut byte).ok()?;
        if matches!(byte[0], b'\r' | b'\n') {
            return commands.iter().find_map(|&(command, value)| {
                (command.as_bytes() == &input[..count]).then_some(value)
            });
        }
        *input.get_mut(count)? = byte[0];
        count += 1;
        if !commands.iter().any(|&(command, _)| command.as_bytes().starts_with(&input[..count])) {
            return None;
        }
    }
    None
}

#[main]
fn main() -> ! {
    let config = esp_hal::Config::default();
    // Keep both comparison paths at the CPU speed used by the standalone refreshes.
    #[cfg(any(
        feature = "mono-dry-240",
        feature = "library-refresh",
        feature = "comparison-refresh",
        feature = "clock-probe",
    ))]
    let config = config.with_cpu_clock(esp_hal::clock::CpuClock::_240MHz);
    let peripherals = esp_hal::init(config);

    // Configure UART0 before logging so it cannot reset a pending snapshot.
    #[cfg(any(feature = "pmic-bias-check", feature = "board-row-check"))]
    let mut arming_uart = {
        use esp_hal::uart::{Config, UartRx};
        match UartRx::new(peripherals.UART0, Config::default()) {
            Ok(rx) => rx.with_rx(peripherals.GPIO3),
            Err(error) => {
                esp_println::println!("Arming UART failed: {error:?}. Halted.");
                halt();
            }
        }
    };

    esp_println::println!("Inkplate 5 Gen 2 / epdpi board bring-up v0.1.0");
    esp_println::println!("Target: classic ESP32 WROVER-E, ED052TC4");
    #[cfg(not(any(feature = "pmic-bias-check", feature = "board-row-check")))]
    esp_println::println!("High-voltage and display scanning are DISABLED.");
    #[cfg(feature = "pmic-bias-check")]
    esp_println::println!("Display scanning DISABLED; experimental panel bias diagnostic.");
    #[cfg(feature = "board-row-check")]
    {
        let mode = if cfg!(feature = "clock-probe") {
            "ONE-ROW GPIO PULSE PROBE; LOGIC SUPPLY ONLY; OE OFF"
        } else if cfg!(feature = "comparison-refresh") {
            "FOUR-WAY IMAGE COMPARISON: DIRECT AND EPDPI"
        } else if cfg!(feature = "direct-library-refresh") {
            "EPDPI FRAMEBUFFER CHRISTMAS EXAMPLE / DIRECT I2S"
        } else if cfg!(feature = "library-refresh") {
            "EPDPI FRAMEBUFFER CHRISTMAS EXAMPLE"
        } else if cfg!(feature = "mono-first-refresh") {
            "EXPERIMENTAL ONE-SHOT PANEL REFRESH"
        } else if cfg!(feature = "direct-image-powered") {
            "EXPERIMENTAL ONE-SHOT DIRECT I2S EIGHT-SHADE IMAGE OR CLEAR"
        } else if cfg!(feature = "direct-clear-powered") {
            "EXPERIMENTAL ONE-SHOT DIRECT I2S POWERED CLEAR; 49 PASSES"
        } else if cfg!(feature = "direct-clear-dry") {
            "DIRECT I2S CLEAR DRY RUN, 49 PASSES; LOGIC SUPPLY ONLY; OE OFF"
        } else if cfg!(feature = "mono-dry-check") {
            "MONOCHROME DRY RUN, 53 PASSES; LOGIC SUPPLY ONLY; OE OFF"
        } else {
            "ONE-SHOT BOARD ROW CHECK; LOGIC SUPPLY ONLY; OE OFF"
        };
        esp_println::println!(
            "Mode: {mode}. Reset: {:?}",
            esp_hal::system::reset_reason(),
        );
    }
    #[cfg(any(feature = "mono-dry-check", feature = "library-refresh", feature = "comparison-refresh"))]
    esp_println::println!(
        "CPU clock: {} MHz; requested I2S sample clock: 16 MHz.",
        esp_hal::clock::cpu_clock().as_mhz(),
    );
    #[cfg(all(feature = "prepared-row-check", not(feature = "direct-clock-probe")))]
    esp_println::println!("Prepared I2S start: DMA and FIFO before SPH/CKV; 1 ms priming deadline.");
    #[cfg(feature = "direct-clock-probe")]
    esp_println::println!("Direct I2S: vendor configuration and DMA EOF, unpatched HAL; logic only.");
    #[cfg(feature = "direct-fast-probe")]
    esp_println::println!("Fast I2S probe: IRAM sender, no mid-row PCNT reads.");
    #[cfg(feature = "direct-stop-probe")]
    esp_println::println!("Stop comparison: TX_STOP_EN set; all other fast-probe settings retained.");
    esp_println::println!("Before flashing, verify the original full-flash backup and ROM recovery.");

    let i2c = match I2c::new(peripherals.I2C0, I2cConfig::default()
        .with_software_timeout(SoftwareTimeout::Transaction(Duration::from_millis(20)))) {
        Ok(i2c) => i2c
            .with_sda(peripherals.GPIO21)
            .with_scl(peripherals.GPIO22),
        Err(error) => {
            esp_println::println!("I2C initialization failed: {error:?}. Halted.");
            loop { core::hint::spin_loop(); }
        }
    };
    let power = Inkplate5v2Power::new(i2c, Delay::new());

    // Default build: create NO display output pins, I2S, or PMIC writes.
    // The read-only first-stage diagnostic remains independently buildable.
    #[cfg(not(any(feature = "low-voltage-prep", feature = "pmic-standby-check", feature = "pmic-logic-check", feature = "pmic-bias-check", feature = "board-row-check")))]
    {
        esp_println::println!("Mode: READ ONLY (no PCAL output/configuration register writes)");
        let mut power = power;
        loop {
            match power.inspect_expander() {
                Ok(snapshot) => log_snapshot(snapshot),
                Err(error) => esp_println::println!("Read-only inspection failed: {error:?}"),
            }
            wait_for_next_snapshot();
        }
    }

    // This mode never constructs any display GPIO or I2S resource.
    #[cfg(feature = "pmic-standby-check")]
    {
        let mut power = power;
        esp_println::println!("Mode: PMIC STANDBY SEQUENCER CHECK; HV LOCKED");
        match power.check_standby_sequencer() {
            Ok([up, up_delay, down, down_delay]) => {
                esp_println::println!("Volatile sequencer verified: UP={up:02X}/{up_delay:02X} DOWN={down:02X}/{down_delay:02X}");
                if let Some(snapshot) = power.idle_pmic_snapshot() { log_pmic(snapshot); }
                esp_println::println!("PASS: factory standby configuration restored; no HV, VCOM or OE request.");
            }
            Err(error) => {
                esp_println::println!("PMIC standby check failed: {error:?}. Halted; no automatic retry.");
                halt();
            }
        }
        loop {
            match power.inspect_expander() {
                Ok(snapshot) => log_snapshot(snapshot),
                Err(error) => {
                    esp_println::println!("Post-check inspection failed: {error:?}. Halted.");
                    halt();
                }
            }
            wait_for_next_snapshot();
        }
    }

    // Logic only: no direct GPIO, clock gate or I2S setup.
    #[cfg(feature = "pmic-logic-check")]
    {
        let mut power = power;
        esp_println::println!("Mode: PMIC LOGIC SUPPLY CHECK; HV LOCKED");
        let started = Instant::now();
        match power.check_logic_supply() {
            Ok(ready) => {
                esp_println::println!("Logic-ready verified: ENABLE=0x20 PG=0x00; captured before shutdown");
                log_snapshot(ready);
                if let Some(snapshot) = power.idle_pmic_snapshot() { log_pmic(snapshot); }
                esp_println::println!("PASS: logic-only cycle and factory reload; HV never requested; elapsed={} us", started.elapsed().as_micros());
            }
            Err(error) => {
                esp_println::println!("Logic-only check failed: {error:?}; fault evidence: {:?}. Halted; no retry.", power.pmic_fault_snapshot());
                halt();
            }
        }
        loop {
            match power.inspect_expander() {
                Ok(snapshot) => log_snapshot(snapshot),
                Err(error) => {
                    esp_println::println!("Post-check inspection failed: {error:?}. Halted.");
                    halt();
                }
            }
            wait_for_next_snapshot();
        }
    }

    #[cfg(any(feature = "low-voltage-prep", feature = "pmic-bias-check", feature = "board-row-check"))]
    {
        #[cfg(feature = "low-voltage-prep")]
        {
            esp_println::println!("Mode: EXPLICIT LOW-VOLTAGE PREPARATION");
            esp_println::println!("No DMA transfers, waveform scans, or high-voltage requests.");
        }
        #[cfg(feature = "pmic-bias-check")]
        {
            esp_println::println!("Mode: ONE-SHOT PANEL BIAS CHECK; OE OFF; NO SCANNING");
            esp_println::println!("PWR_GOOD pull-up check enabled for the armed run.");
            esp_println::println!("PWR_GOOD pull restored after verified awake shutdown.");
        }

        // First record the state as found. The power controller will refuse
        // to initialize if the existing OE/PWRUP/VCOM pins are actively HIGH.
        let mut power = power;
        let initial = match power.boot_preflight() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                esp_println::println!("Boot containment/preflight stopped: {error:?}. No display GPIO or I2S configured. Halted.");
                loop { core::hint::spin_loop(); }
            }
        };
        log_snapshot(initial);
        // A diagnostic readout alone is not permission to drive GPIO0, CKV,
        // SPH or LE. Abort before even constructing the I2S pin matrix if
        // the panel may be on, the physical PGOOD input is misconfigured,
        // or any power control output is asserted.
        if let Err(error) = power.preflight_low_voltage() {
            esp_println::println!(
                "Unsafe low-voltage entry: {error:?}. No display GPIO or I2S configured."
            );
            loop { core::hint::spin_loop(); }
        }
        esp_println::println!("Read-only power-entry preflight passed.");

        #[cfg(feature = "pmic-bias-check")]
        if wait_for_arm(&mut arming_uart, &[("ARM PANEL BIAS", ())]).is_none() {
            esp_println::println!("Arming cancelled. No bias request. Halted.");
            halt();
        }

        #[cfg(feature = "mono-first-refresh")]
        let pattern = {
            use epdpi_esp::inkplate5v2_bus::MonoPattern;
            let commands = [
                ("ARM FIRST REFRESH", MonoPattern::Checkerboard),
                ("ARM INVERT", MonoPattern::InvertedCheckerboard),
                ("ARM DISPLAY DEMO", MonoPattern::Departures),
                ("ARM GRAYSCALE", MonoPattern::Grayscale),
                ("ARM CHRISTMAS", MonoPattern::Christmas),
            ];
            let Some(pattern) = wait_for_arm(&mut arming_uart, &commands) else {
                esp_println::println!("Arming cancelled. Halted.");
                halt();
            };
            esp_println::println!("Starting armed refresh: {pattern:?}.");
            pattern
        };

        #[cfg(feature = "comparison-refresh")]
        let choice = {
            let commands = [
                (
                    "ARM DIRECT CHRISTMAS",
                    ComparisonChoice::Direct(MonoPattern::Christmas),
                ),
                (
                    "ARM DIRECT GRAYSCALE",
                    ComparisonChoice::Direct(MonoPattern::Grayscale),
                ),
                (
                    "ARM LIBRARY CHRISTMAS",
                    ComparisonChoice::Library(LibraryUpdate::Image(ExampleImage::Christmas)),
                ),
                (
                    "ARM LIBRARY GRAYSCALE",
                    ComparisonChoice::Library(LibraryUpdate::Image(ExampleImage::GrayscaleTest)),
                ),
                (
                    "ARM LIGHT SHADES",
                    ComparisonChoice::Library(LibraryUpdate::Image(ExampleImage::LightShades)),
                ),
                ("ARM HAL MONO BANDS", ComparisonChoice::HalBands { grayscale: false, eof: false }),
                ("ARM HAL GRAY BANDS", ComparisonChoice::HalBands { grayscale: true, eof: false }),
                ("ARM HAL EOF MONO BANDS", ComparisonChoice::HalBands { grayscale: false, eof: true }),
                ("ARM HAL EOF GRAY BANDS", ComparisonChoice::HalBands { grayscale: true, eof: true }),
                ("ARM LIBRARY CLEAR", ComparisonChoice::Library(LibraryUpdate::Clear)),
                ("ARM BCK CLEAR", ComparisonChoice::Library(LibraryUpdate::BckClear)),
                ("ARM EOF CLEAR", ComparisonChoice::Library(LibraryUpdate::EofClear)),
                (
                    "ARM RECOVERY CLEAR",
                    ComparisonChoice::Library(LibraryUpdate::RecoveryClear),
                ),
            ];
            let Some(choice) = wait_for_arm(&mut arming_uart, &commands) else {
                esp_println::println!("Arming cancelled. Halted.");
                halt();
            };
            choice
        };

        #[cfg(all(feature = "direct-clear-dry", not(feature = "direct-clear-powered")))]
        let profile_direct = {
            let commands = [
                ("ARM DIRECT CLEAR DRY", 0u8),
                ("ARM DIRECT PROFILE DRY", 1u8),
                ("ARM VENDOR CLEAR DRY", 2u8),
                ("ARM VENDOR GUARDED DRY", 3u8),
                ("ARM VENDOR REGISTER DRY", 4u8),
            ];
            let Some(profile) = wait_for_arm(&mut arming_uart, &commands) else {
                esp_println::println!("Arming cancelled. No bias request. Halted.");
                halt();
            };
            esp_println::println!("Starting logic-only direct clear; mode={profile} (0=baseline, 1=profile, 2=vendor scanner, 3=guarded vendor scanner, 4=register snapshot).");
            profile
        };

        #[cfg(feature = "direct-image-powered")]
        #[derive(Clone, Copy, Debug)]
        enum DirectImage { Clear, Grayscale, Christmas, Bands, BandsPaced, MonoBands, MonoDrive, BandsBitmap, BandsBitmapClean, VendorClear, VendorTrace, VendorCachedSpv, VendorGateGuard }
        #[cfg(feature = "direct-image-powered")]
        let direct_image = {
            let commands = [
                ("ARM DIRECT CLEAR POWERED", DirectImage::Clear),
                ("ARM VENDOR CLEAR POWERED", DirectImage::VendorClear),
                ("ARM VENDOR TRACE POWERED", DirectImage::VendorTrace),
                ("ARM VENDOR CACHED SPV", DirectImage::VendorCachedSpv),
                ("ARM VENDOR GATE GUARD", DirectImage::VendorGateGuard),
                ("ARM DIRECT GRAYSCALE", DirectImage::Grayscale),
                ("ARM DIRECT CHRISTMAS", DirectImage::Christmas),
                ("ARM DIRECT BANDS", DirectImage::Bands),
                ("ARM DIRECT BANDS PACED", DirectImage::BandsPaced),
                ("ARM DIRECT BANDS BITMAP", DirectImage::BandsBitmap),
                ("ARM DIRECT BANDS CLEAN BITMAP", DirectImage::BandsBitmapClean),
                ("ARM DIRECT MONO BANDS", DirectImage::MonoBands),
                ("ARM DIRECT MONO DRIVE", DirectImage::MonoDrive),
            ];
            let Some(image) = wait_for_arm(&mut arming_uart, &commands) else {
                esp_println::println!("Arming cancelled. No bias request. Halted.");
                halt();
            };
            esp_println::println!("Starting explicitly armed one-shot direct operation: {image:?}.");
            image
        };

        #[cfg(feature = "comparison-refresh")]
        let mut comparison_psram = esp_hal::psram::Psram::new(peripherals.PSRAM, Default::default());

        #[cfg(feature = "clock-probe")]
        let probe_mode = {
            use clock_probe::ProbeMode;
            #[cfg(all(feature = "direct-clock-probe", not(feature = "direct-stop-probe")))]
            let commands = [("ARM PROBE REFERENCE", ProbeMode::Reference)];
            #[cfg(feature = "direct-stop-probe")]
            let commands = [
                ("ARM PROBE REFERENCE", ProbeMode::Reference),
                ("ARM PROBE REPEAT", ProbeMode::Repeat),
                ("ARM PROBE FRAME", ProbeMode::Frame),
            ];
            #[cfg(not(feature = "direct-clock-probe"))]
            let commands = [
                ("ARM PROBE WS", ProbeMode::Ws),
                ("ARM PROBE BCK", ProbeMode::Bck),
                ("ARM PROBE EOF", ProbeMode::BckEof),
                ("ARM PROBE REFERENCE", ProbeMode::Reference),
            ];
            let Some(mode) = wait_for_arm(&mut arming_uart, &commands) else {
                esp_println::println!("Arming cancelled. Halted.");
                halt();
            };
            mode
        };

        #[cfg(feature = "direct-library-refresh")]
        let native_chart = {
            let Some(native) = wait_for_arm(&mut arming_uart, &[
                ("ARM DIRECT LIBRARY CHRISTMAS", false),
                ("ARM DIRECT LIBRARY NATIVE", true),
            ]) else {
                esp_println::println!("Arming cancelled. Halted.");
                halt();
            };
            native
        };

        #[cfg(feature = "direct-library-refresh")]
        let library_image = if native_chart {
            epdpi_example::ExampleImage::Native
        } else {
            epdpi_example::ExampleImage::Christmas
        };
        #[cfg(all(feature = "library-refresh", not(feature = "direct-library-refresh")))]
        let library_image = epdpi_example::ExampleImage::Christmas;

        #[cfg(feature = "library-refresh")]
        let mut psram = esp_hal::psram::Psram::new(peripherals.PSRAM, Default::default());
        #[cfg(feature = "library-refresh")]
        let Some((frame, previous)) = epdpi_example::image_buffers(
            &mut psram,
            library_image,
        ) else {
            esp_println::println!("PSRAM unavailable or too small for both framebuffers. Halted.");
            halt();
        };

        #[cfg(feature = "board-row-check")]
        let mut watchdog = {
            use esp_hal::timer::timg::{MwdtStage, TimerGroup};
            #[cfg(feature = "clock-probe")]
            let timeout = Duration::from_secs(2);
            #[cfg(feature = "comparison-refresh")]
            let timeout = if matches!(choice, ComparisonChoice::Library(_)) {
                Duration::from_secs(10)
            } else {
                Duration::from_secs(8)
            };
            #[cfg(all(not(feature = "comparison-refresh"), feature = "mono-first-refresh"))]
            let timeout = Duration::from_secs(8);
            #[cfg(all(feature = "direct-clear-dry", not(feature = "direct-clear-powered")))]
            let timeout = Duration::from_secs(10);
            #[cfg(feature = "direct-image-powered")]
            let timeout = Duration::from_secs(8);
            #[cfg(feature = "direct-library-refresh")]
            let timeout = {
                esp_println::println!("Starting armed EpdDisplay refresh.");
                Duration::from_secs(10)
            };
            #[cfg(not(any(feature = "direct-library-refresh", feature = "comparison-refresh", feature = "mono-first-refresh", feature = "clock-probe", feature = "direct-image-powered", all(feature = "direct-clear-dry", not(feature = "direct-clear-powered")))))]
            let timeout = {
                let (command, timeout) = if cfg!(feature = "library-refresh") {
                    ("ARM LIBRARY CHRISTMAS", Duration::from_secs(10))
                } else if cfg!(feature = "direct-clear-powered") {
                    ("ARM DIRECT CLEAR POWERED", Duration::from_secs(8))
                } else if cfg!(feature = "mono-dry-check") {
                    ("ARM MONO DRY RUN", Duration::from_secs(30))
                } else {
                    ("ARM BOARD ROW", Duration::from_secs(2))
                };
                if wait_for_arm(&mut arming_uart, &[(command, ())]).is_none() {
                    esp_println::println!("Arming cancelled. Halted.");
                    halt();
                }
                if cfg!(feature = "library-refresh") {
                    esp_println::println!("Starting armed EpdDisplay refresh.");
                } else if cfg!(feature = "direct-clear-powered") {
                    esp_println::println!("Starting explicitly armed one-shot powered direct clear.");
                } else {
                    esp_println::println!("Starting logic-only scan diagnostic.");
                }
                timeout
            };
            let mut watchdog = TimerGroup::new(peripherals.TIMG0).wdt;
            watchdog.set_timeout(MwdtStage::Stage0, timeout);
            watchdog.enable();
            watchdog.feed();
            watchdog
        };

        // Keep the direct control pins flexible and initially non-driving.
        // The bus arms the pins only after its own off-state checks.
        let pins = Inkplate5v2DirectPins {
            le: Flex::new(peripherals.GPIO2),
            ckv: Flex::new(peripherals.GPIO32),
            sph: Flex::new(peripherals.GPIO33),
        };
        #[cfg(any(feature = "clock-probe", all(feature = "direct-clear-dry", not(feature = "direct-clear-powered"))))]
        let mut pins = pins;
        #[cfg(all(feature = "direct-clear-dry", not(feature = "direct-clear-powered")))]
        let vendor_capture = if profile_direct == 3 {
            use esp_hal::pcnt::Unit;
            Some(clock_probe::Capture::new(
                [
                    Unit::new(peripherals.PCNT0_UNIT0),
                    Unit::new(peripherals.PCNT0_UNIT1),
                    Unit::new(peripherals.PCNT0_UNIT2),
                    Unit::new(peripherals.PCNT0_UNIT3),
                    Unit::new(peripherals.PCNT0_UNIT4),
                ],
                &mut pins.sph,
                &mut pins.le,
            ))
        } else {
            None
        };
        #[cfg(feature = "clock-probe")]
        let capture = {
            use esp_hal::pcnt::Unit;
            clock_probe::Capture::new(
                [
                    Unit::new(peripherals.PCNT0_UNIT0),
                    Unit::new(peripherals.PCNT0_UNIT1),
                    Unit::new(peripherals.PCNT0_UNIT2),
                    Unit::new(peripherals.PCNT0_UNIT3),
                    Unit::new(peripherals.PCNT0_UNIT4),
                ],
                &mut pins.sph,
                &mut pins.le,
            )
        };

        // Keep exclusive GPIO ownership in the board transport; the HAL
        // I2S peripheral itself is configured with NoPin placeholders.
        let pixel_pins = [
            peripherals.GPIO4.degrade(), peripherals.GPIO5.degrade(),
            peripherals.GPIO18.degrade(), peripherals.GPIO19.degrade(),
            peripherals.GPIO23.degrade(), peripherals.GPIO25.degrade(),
            peripherals.GPIO26.degrade(), peripherals.GPIO27.degrade(),
            peripherals.GPIO0.degrade(),
        ];
        let tx_buffer = match dma_tx_buffer!(336) {
            Ok(buffer) => buffer,
            Err(error) => {
                esp_println::println!("I2S DMA buffer creation failed: {error:?}. Halted.");
                loop { core::hint::spin_loop(); }
            }
        };
        let tx = Inkplate5v2Tx::new(peripherals.I2S1, peripherals.DMA_I2S1, tx_buffer, pixel_pins);
        #[cfg(feature = "direct-clear-dry")]
        let tx = tx.with_reference_row();
        #[cfg(all(feature = "direct-clear-dry", not(feature = "direct-clear-powered")))]
        let tx = if profile_direct == 3 { tx.with_clock_probe_inputs() } else { tx };
        #[cfg(feature = "direct-image-powered")]
        let tx = if matches!(direct_image, DirectImage::MonoDrive) {
            esp_println::println!("I2S pad drive: vendor FUN_DRV=3 (CL and D0..D7).");
            tx.with_vendor_pad_drive()
        } else {
            tx
        };
        #[cfg(feature = "clock-probe")]
        let tx = match probe_mode {
            clock_probe::ProbeMode::Ws => tx.with_clock_probe_inputs(),
            clock_probe::ProbeMode::Reference => tx.with_clock_probe_inputs().with_reference_row(),
            #[cfg(feature = "direct-stop-probe")]
            clock_probe::ProbeMode::Repeat | clock_probe::ProbeMode::Frame =>
                tx.with_clock_probe_inputs().with_reference_row(),
            _ => tx.with_clock_probe_inputs().with_vendor_bck(),
        };
        #[cfg(feature = "comparison-refresh")]
        let tx = if matches!(choice, ComparisonChoice::Library(LibraryUpdate::BckClear | LibraryUpdate::EofClear) | ComparisonChoice::HalBands { eof: true, .. }) {
            tx.with_vendor_bck()
        } else {
            tx
        };
        let bus = Inkplate5v2Bus::new(tx, power, pins);
        #[cfg(feature = "clock-probe")]
        let release_on_eof = matches!(probe_mode, clock_probe::ProbeMode::BckEof | clock_probe::ProbeMode::Reference);
        #[cfg(feature = "direct-stop-probe")]
        let release_on_eof = release_on_eof || matches!(probe_mode, clock_probe::ProbeMode::Repeat | clock_probe::ProbeMode::Frame);
        #[cfg(feature = "clock-probe")]
        let bus = if release_on_eof {
            bus.with_eof_source_start()
        } else {
            bus
        };
        #[cfg(feature = "comparison-refresh")]
        let bus = if matches!(choice, ComparisonChoice::Library(LibraryUpdate::EofClear) | ComparisonChoice::HalBands { eof: true, .. }) {
            bus.with_eof_source_start()
        } else {
            bus
        };
        #[cfg(not(feature = "library-refresh"))]
        let mut bus = bus;

        #[cfg(feature = "comparison-refresh")]
        match choice {
            ComparisonChoice::Library(update) => {
                let buffers = match update {
                    LibraryUpdate::Image(image) => {
                        epdpi_example::image_buffers(&mut comparison_psram, image)
                            .map(|(frame, previous)| (Some(frame), previous))
                    }
                    LibraryUpdate::Clear | LibraryUpdate::BckClear
                    | LibraryUpdate::EofClear | LibraryUpdate::RecoveryClear => {
                        epdpi_example::clear_buffer(&mut comparison_psram)
                            .map(|previous| (None, previous))
                    }
                };
                let Some((frame, previous)) = buffers else {
                    watchdog.disable();
                    esp_println::println!("PSRAM unavailable or too small for the display buffers. Halted.");
                    halt();
                };
                let label = update.label();
                esp_println::println!("Starting armed EpdDisplay {label}.");
                let bus = bus.with_full_refresh();
                let result = match update {
                    LibraryUpdate::RecoveryClear => {
                        epdpi_example::update_panel::<epdpi_example::RecoveryClear, _>(
                            bus, None, previous,
                        )
                    }
                    _ => epdpi_example::update_panel(bus, frame.as_ref(), previous),
                };
                let Some((mut bus, passed)) = result else {
                    watchdog.disable();
                    halt();
                };
                let final_snapshot = bus.inspect();
                watchdog.disable();
                epdpi_example::log_scan_timing(bus.full_refresh_timing());
                match final_snapshot {
                    Ok(snapshot) => {
                        log_snapshot(snapshot);
                        if passed && !snapshot.pgood_pin_high() && !snapshot.clock_enabled()
                            && bus.power().pmic_fault_snapshot().awake_off_verified
                        {
                            esp_println::println!("PASS: EpdDisplay {label}; shutdown verified.");
                        } else {
                            esp_println::println!("FAIL: EpdDisplay refresh or shutdown verification.");
                        }
                    }
                    Err(error) => esp_println::println!("FAIL: final shutdown readback: {error:?}"),
                }
                if !passed {
                    esp_println::println!("PMIC fault evidence: {:?}", bus.power().pmic_fault_snapshot());
                }
                halt();
            }
            ComparisonChoice::Direct(_) | ComparisonChoice::HalBands { .. } => {
                let (check, expected_passes) = match choice {
                    ComparisonChoice::Direct(pattern) => {
                        esp_println::println!("Starting armed patched-HAL diagnostic: {pattern:?}.");
                        (bus.check_mono_pattern(pattern), if pattern.is_grayscale() { 58 } else { 53 })
                    }
                    ComparisonChoice::HalBands { grayscale, eof } => {
                        esp_println::println!("Starting armed patched-HAL bands: grayscale={grayscale}; BCK/EOF={eof}.");
                        (bus.check_hal_bands(grayscale), if grayscale { 58 } else { 53 })
                    }
                    ComparisonChoice::Library(_) => {
                        watchdog.disable();
                        halt();
                    }
                };
                let final_snapshot = bus.inspect();
                watchdog.disable();
                match final_snapshot.as_ref() {
                    Ok(snapshot) => log_snapshot(*snapshot),
                    Err(error) => esp_println::println!("Final PCAL readback failed: {error:?}"),
                }
                if let Err(error) = check.shutdown {
                    esp_println::println!("FAIL: shutdown unverified: {error:?}");
                    if let Err(scan_error) = check.scan {
                        esp_println::println!("Scan error: {scan_error:?}");
                    }
                    esp_println::println!("PMIC fault evidence: {:?}", bus.power().pmic_fault_snapshot());
                    halt();
                }
                match (check.scan, final_snapshot) {
                    (Ok(timing), Ok(snapshot)) if !snapshot.pgood_pin_high() && !snapshot.clock_enabled()
                        && bus.power().pmic_fault_snapshot().awake_off_verified && timing.passes == expected_passes => {
                        if timing.gray_phase_us.iter().any(|&us| us != 0) {
                            esp_println::println!("Grayscale phase durations (us): {:?}", timing.gray_phase_us);
                        }
                        esp_println::println!(
                            "PASS: {} patched-HAL passes; min/max={} / {} us; scan={} us; row timing samples={}; awake PMIC off and shutdown verified.",
                            timing.passes, timing.min_pass_us, timing.max_pass_us, timing.scan_us, timing.row_timing.rows,
                        );
                    }
                    (Err(error), _) => {
                        esp_println::println!("FAIL: direct scan: {error:?}");
                        esp_println::println!("PMIC fault evidence: {:?}", bus.power().pmic_fault_snapshot());
                    }
                    _ => esp_println::println!("FAIL: final shutdown readback."),
                }
                halt();
            }
        }

        #[cfg(feature = "library-refresh")]
        {
            #[cfg(feature = "direct-library-refresh")]
            let mut frame = frame;
            let Some((mut bus, passed)) = epdpi_example::update_panel(
                bus.with_full_refresh(),
                Some(&frame),
                &mut *previous,
            ) else {
                watchdog.disable();
                halt();
            };
            let final_snapshot = bus.inspect();
            watchdog.disable();
            epdpi_example::log_scan_timing(bus.full_refresh_timing());
            match &final_snapshot {
                Ok(snapshot) => {
                    log_snapshot(*snapshot);
                    if passed && !snapshot.pgood_pin_high() && !snapshot.clock_enabled()
                        && bus.power().pmic_fault_snapshot().awake_off_verified
                    {
                        #[cfg(feature = "direct-library-refresh")]
                        if native_chart {
                            esp_println::println!("PASS: direct I2S EpdDisplay native chart; shutdown verified.");
                        } else {
                            esp_println::println!("PASS: direct I2S EpdDisplay Christmas refresh; shutdown verified.");
                        }
                        #[cfg(not(feature = "direct-library-refresh"))]
                        esp_println::println!("PASS: EpdDisplay Christmas refresh; shutdown verified.");
                    } else {
                        esp_println::println!("FAIL: EpdDisplay refresh or shutdown verification.");
                    }
                }
                Err(error) => esp_println::println!("FAIL: final shutdown readback: {error:?}"),
            }
            if !passed {
                esp_println::println!("PMIC fault evidence: {:?}", bus.power().pmic_fault_snapshot());
            }
            #[cfg(feature = "direct-library-refresh")]
            if native_chart && passed && bus.full_refresh_timing().frames == 58
                && bus.power().pmic_fault_snapshot().awake_off_verified
                && matches!(final_snapshot, Ok(snapshot) if !snapshot.pgood_pin_high() && !snapshot.clock_enabled())
                && previous == frame.as_bytes()
            {
                // Leave the first chart visible for inspection. No second
                // ramp until explicitly armed, with all off checks passed.
                if wait_for_arm(&mut arming_uart, &[("ARM DIRECT NATIVE INVERT", ())]).is_none() {
                    esp_println::println!("Second refresh not armed. Halted with panel off.");
                    halt();
                }
                for byte in frame.as_bytes_mut() {
                    *byte = !*byte;
                }
                watchdog.enable();
                watchdog.feed();
                esp_println::println!("Starting second armed refresh on the same bus.");
                let Some((mut bus, passed)) = epdpi_example::update_panel(
                    bus, Some(&frame), &mut *previous,
                ) else {
                    watchdog.disable();
                    halt();
                };
                let final_snapshot = bus.inspect();
                watchdog.disable();
                epdpi_example::log_scan_timing(bus.full_refresh_timing());
                match final_snapshot {
                    Ok(snapshot) => {
                        log_snapshot(snapshot);
                        if passed && !snapshot.pgood_pin_high() && !snapshot.clock_enabled()
                            && bus.power().pmic_fault_snapshot().awake_off_verified
                            && bus.full_refresh_timing().frames == 58
                            && previous == frame.as_bytes()
                        {
                            esp_println::println!("PASS: second native refresh on same bus; shutdown and framebuffer record verified.");
                        } else {
                            esp_println::println!("FAIL: second native refresh or shutdown/record verification.");
                        }
                    }
                    Err(error) => esp_println::println!("FAIL: second shutdown readback: {error:?}"),
                }
            }
            halt();
        }

        #[cfg(feature = "mono-dry-check")]
        {
            #[cfg(feature = "mono-first-refresh")]
            let (result, shutdown) = {
                let check = bus.check_mono_pattern(pattern);
                (check.scan, check.shutdown)
            };
            #[cfg(all(feature = "direct-clear-powered", not(feature = "direct-image-powered")))]
            let (result, shutdown) = {
                let check = bus.check_direct_clear_powered();
                (check.scan, check.shutdown)
            };
            #[cfg(feature = "direct-image-powered")]
            let (result, shutdown) = {
                let check = match direct_image {
                    DirectImage::Grayscale => bus.check_direct_grayscale_powered(false),
                    DirectImage::Christmas => bus.check_direct_grayscale_powered(true),
                    DirectImage::Bands => bus.check_direct_bands_powered(),
                    DirectImage::BandsPaced => bus.check_direct_bands_paced(),
                    DirectImage::BandsBitmap => bus.check_direct_bands_bitmap(),
                    DirectImage::BandsBitmapClean => bus.check_direct_bands_bitmap_clean(),
                    DirectImage::MonoBands | DirectImage::MonoDrive => bus.check_direct_mono_bands(),
                    DirectImage::Clear => bus.check_direct_clear_powered(),
                    DirectImage::VendorClear => bus.check_vendor_clear_powered(),
                    DirectImage::VendorTrace => bus.check_vendor_clear_trace(),
                    DirectImage::VendorCachedSpv => bus.check_vendor_clear_cached_spv(),
                    DirectImage::VendorGateGuard => bus.check_vendor_clear_gate_guard(),
                };
                (check.scan, check.shutdown)
            };
            #[cfg(all(feature = "direct-clear-dry", not(feature = "direct-clear-powered")))]
            let result = match profile_direct {
                1 => bus.check_direct_clear_profile(),
                2 => bus.check_vendor_clear_dry(),
                4 => bus.check_vendor_register_dry(),
                3 => {
                    let Some(capture) = vendor_capture.as_ref() else {
                        esp_println::println!("FAIL: missing pad capture.");
                        halt();
                    };
                    let mut samples = [[0i16; 5]; 4];
                    let mut sampled = 0;
                    let result = bus.check_vendor_clear_guarded_dry(
                        || capture.restart(),
                        || {
                            if let Some(slot) = samples.get_mut(sampled) {
                                *slot = capture.sample();
                                sampled += 1;
                                if sampled < samples.len() { capture.restart(); }
                            }
                        },
                    );
                    capture.stop();
                    for (row, &[cl, sph, d0, d1, le]) in samples[..sampled].iter().enumerate() {
                        esp_println::println!("Guarded row {row}, first lightening frame (AA): CL={cl}; SPH-low={sph}; D0={d0}; D1={d1}; LE={le}");
                    }
                    esp_println::println!("Guarded pad samples: {sampled}/4; counts at MCU pads, not pulse width or panel-side measurements.");
                    result
                }
                _ => bus.check_direct_clear_dry(),
            };
            #[cfg(not(any(feature = "mono-first-refresh", feature = "direct-clear-dry")))]
            let result = bus.check_mono_dry();
            let final_snapshot = bus.inspect();
            watchdog.disable();
            match final_snapshot.as_ref() {
                Ok(snapshot) => log_snapshot(*snapshot),
                Err(error) => esp_println::println!("Final PCAL readback failed: {error:?}"),
            }
            #[cfg(any(feature = "mono-first-refresh", feature = "direct-clear-powered"))]
            if let Err(error) = shutdown {
                esp_println::println!("FAIL: shutdown unverified: {error:?}");
                if let Err(scan_error) = result {
                    esp_println::println!("Scan error: {scan_error:?}");
                }
                esp_println::println!("PMIC fault evidence: {:?}", bus.power().pmic_fault_snapshot());
                halt();
            }
            let awake_off_verified = !cfg!(feature = "direct-clear-powered")
                || bus.power().pmic_fault_snapshot().awake_off_verified;
            #[cfg(feature = "direct-image-powered")]
            let expected_passes = match direct_image {
                DirectImage::Clear | DirectImage::VendorClear | DirectImage::VendorTrace | DirectImage::VendorCachedSpv | DirectImage::VendorGateGuard => 49,
                DirectImage::MonoBands | DirectImage::MonoDrive => 53,
                _ => 58,
            };
            #[cfg(not(feature = "direct-image-powered"))]
            let expected_passes = 49;
            match (result, final_snapshot) {
                (Ok(timing), Ok(snapshot)) if !snapshot.pgood_pin_high() && !snapshot.clock_enabled()
                    && awake_off_verified && (!cfg!(feature = "direct-clear-dry") || timing.passes == expected_passes) => {
                    let row = &timing.row_timing;
                    if let Some(words) = &timing.vendor_registers {
                        esp_println::println!("TRACE I2S CONF CONF2 SAMPLE_RATE CLKM FIFO CONF1 CHAN TIMING: {:08X?}", &words[..8]);
                        esp_println::println!("TRACE GPIO MATRIX pins [0,4,5,18,19,23,25,26,27,2,32,33]: {:08X?}", &words[8..20]);
                        esp_println::println!("TRACE DMA control, first word, last pixel word, last padding word: {:08X?}", &words[20..]);
                    }
                    if let Some(trace) = &timing.vendor_trace {
                        esp_println::println!("TRACE live PMIC regs [01,02,03,04,09,0A,0B,0C,0F]: {:02X?}", trace.pmic);
                        esp_println::println!("TRACE frames (gate_us, frame_us, gap_us):");
                        for (i, frame) in trace.frames.iter().enumerate() {
                            esp_println::println!("TRACE frame {i}: {frame:?}");
                        }
                        for (f, rows) in trace.rows.iter().enumerate() {
                            for (r, row) in rows.iter().enumerate() {
                                esp_println::println!("TRACE row {f}/{r}: start_callback/EOF_callback/latch_complete us={row:?}");
                            }
                        }
                    }
                    if timing.gray_phase_us.iter().any(|&us| us != 0) {
                        esp_println::println!("Grayscale phase durations (us): {:?}", timing.gray_phase_us);
                    }
                    if timing.bitmap_clean_frames != 0 {
                        esp_println::println!("Bitmap cleaning: {} frames; min/max={} / {} us.",
                            timing.bitmap_clean_frames, timing.bitmap_clean_min_us, timing.bitmap_clean_max_us);
                    }
                    if row.rows == 0 {
                        esp_println::println!("Row timing: {} samples (instrumentation disabled).", row.rows);
                    } else {
                        esp_println::println!("Row timing: {} samples; total/max in us", row.rows);
                        for (label, phase) in [
                            ("stage", &row.stage), ("prime", &row.prime), ("TX", &row.tx),
                            ("reclaim", &row.reclaim), ("latch", &row.latch),
                        ] {
                            esp_println::println!("  {label}: {} / {}", phase.total_us, phase.max_us);
                        }
                        esp_println::println!(
                            "Outside measured row phases: {} us",
                            timing.scan_us.saturating_sub(row.total_us()),
                        );
                    }
                    #[cfg(feature = "mono-first-refresh")]
                    let (kind, status) = {
                        let kind = if pattern.is_grayscale() {
                            "grayscale powered"
                        } else {
                            "monochrome powered"
                        };
                        (kind, "shutdown verified")
                    };
                    #[cfg(all(feature = "direct-clear-powered", not(feature = "direct-image-powered")))]
                    let (kind, status) = ("direct clear powered", "awake PMIC off and shutdown verified");
                    #[cfg(feature = "direct-image-powered")]
                    let (kind, status) = (
                        match direct_image {
                            DirectImage::Clear => "direct clear powered",
                            DirectImage::VendorClear | DirectImage::VendorTrace | DirectImage::VendorCachedSpv | DirectImage::VendorGateGuard => "guarded vendor clear powered",
                            DirectImage::MonoBands | DirectImage::MonoDrive => "direct monochrome bands powered",
                            _ => "direct grayscale powered",
                        },
                        "awake PMIC off and shutdown verified",
                    );
                    #[cfg(not(any(feature = "mono-first-refresh", feature = "direct-clear-powered")))]
                    let (kind, status) = (if cfg!(feature = "direct-clear-dry") { "direct clear dry" } else { "monochrome dry" }, "bias never requested; shutdown verified");
                    esp_println::println!(
                        "PASS: {} {kind} passes; min/max={} / {} us; scan={} us; {status}.",
                        timing.passes, timing.min_pass_us, timing.max_pass_us, timing.scan_us,
                    );
                }
                (Err(error), _) => {
                    esp_println::println!("FAIL: scan: {error:?}");
                    esp_println::println!("PMIC fault evidence: {:?}", bus.power().pmic_fault_snapshot());
                }
                _ => esp_println::println!("FAIL: final shutdown readback."),
            }
            halt();
        }

        #[cfg(all(
            feature = "board-row-check",
            not(any(
                feature = "mono-dry-check",
                feature = "library-refresh",
                feature = "comparison-refresh",
            ))
        ))]
        {
            use epdpi_esp::inkplate5v2_bus::INKPLATE5V2_ROW_BYTES;
            #[cfg(feature = "direct-stop-probe")]
            if matches!(probe_mode, clock_probe::ProbeMode::Repeat | clock_probe::ProbeMode::Frame) {
                use epdpi_esp::inkplate5v2_bus::INKPLATE5V2_ROWS;
                let full_frame = matches!(probe_mode, clock_probe::ProbeMode::Frame);
                let expected_rows = if full_frame { INKPLATE5V2_ROWS } else { 32 };
                let patterns = [0xaa, 0x55, 0x00, 0xff];
                let rows = patterns.map(|pattern| {
                    let mut row = [0; INKPLATE5V2_ROW_BYTES];
                    row[..INKPLATE5V2_ROW_BYTES - 16].fill(pattern);
                    row
                });
                // Keep bounded summary storage rather than allocating 720 samples.
                let mut first = [[0i16; 5]; 4];
                let mut first_mismatch = None;
                let mut captured = 0;
                let mut mismatches = 0;
                let mut min_sph = i16::MAX;
                let mut max_sph = i16::MIN;
                capture.start();
                let mut observe = |index: usize| {
                    let counts = capture.sample();
                    if index + 1 < expected_rows {
                        capture.restart();
                    }
                    if index < first.len() { first[index] = counts; }
                    captured += 1;
                    let [cl, sph, d0, d1, le] = counts;
                    let pattern = patterns[index % patterns.len()];
                    let expected_d0 = if pattern & 1 != 0 { 320 } else { 0 };
                    let expected_d1 = if pattern & 2 != 0 { 320 } else { 0 };
                    if cl != 336 || sph != 320 || d0 != expected_d0 || d1 != expected_d1 || le != 1 {
                        mismatches += 1;
                        if first_mismatch.is_none() {
                            first_mismatch = Some((index, counts));
                        }
                    }
                    min_sph = min_sph.min(sph);
                    max_sph = max_sph.max(sph);
                };
                let result = if full_frame {
                    bus.check_board_frame_captured(&rows, &mut observe).map(Some)
                } else {
                    bus.check_board_rows_captured(&rows, &mut observe).map(|()| None)
                };
                capture.stop();
                let final_snapshot = bus.inspect();
                watchdog.disable();
                for (index, &[cl, sph, d0, d1, le]) in first[..captured.min(4)].iter().enumerate() {
                    let pattern = patterns[index % patterns.len()];
                    esp_println::println!(
                        "Row {index}, pattern={pattern:02X}: CL={cl}; SPH-low={sph}; D0={d0}; D1={d1}; LE={le}"
                    );
                }
                if let Some((index, counts)) = first_mismatch {
                    esp_println::println!("First mismatch at row {index}: {counts:?}");
                }
                esp_println::println!("Rows: {captured}/{expected_rows}; count mismatches={mismatches}; SPH-low min/max={min_sph}/{max_sph}");
                if let Ok(Some(elapsed)) = result.as_ref() {
                    esp_println::println!("Frame with PCNT sampling and settle: {elapsed} us");
                }
                if let Ok(snapshot) = &final_snapshot { log_snapshot(*snapshot); }
                match (result, final_snapshot) {
                    (Ok(_), Ok(snapshot)) if captured == expected_rows && mismatches == 0
                        && !snapshot.pgood_pin_high() && !snapshot.clock_enabled() => {
                        esp_println::println!("PASS: logic-only DMA scan; bias never requested; shutdown verified.");
                    }
                    (Err(error), _) => {
                        esp_println::println!("FAIL: logic-only DMA scan: {error:?}");
                        esp_println::println!("PMIC fault evidence: {:?}", bus.power().pmic_fault_snapshot());
                    }
                    _ => esp_println::println!("FAIL: row count or shutdown verification."),
                }
                halt();
            }
            let mut row = [0; INKPLATE5V2_ROW_BYTES];
            #[cfg(feature = "clock-probe")]
            {
                row[..INKPLATE5V2_ROW_BYTES - 16].fill(0xaa);
                capture.start();
            }
            #[cfg(not(feature = "clock-probe"))]
            row[..INKPLATE5V2_ROW_BYTES - 16].fill(0x5a);
            #[cfg(feature = "clock-probe")]
            let (result, register_snapshot) = {
                let mut registers = None;
                let result = bus.check_board_row_captured(&row, || {
                    capture.stop();
                    let regs = esp_hal::peripherals::I2S1::regs();
                    registers = Some([
                        regs.conf().read().bits(), regs.conf2().read().bits(),
                        regs.sample_rate_conf().read().bits(), regs.clkm_conf().read().bits(),
                        regs.fifo_conf().read().bits(), regs.conf1().read().bits(),
                        regs.conf_chan().read().bits(), regs.timing().read().bits(),
                        regs.lc_conf().read().bits(), regs.out_link().read().bits(),
                    ]);
                });
                (result, registers)
            };
            #[cfg(not(feature = "clock-probe"))]
            let result = bus.check_board_row(&row);
            let final_snapshot = bus.inspect();
            watchdog.disable();
            #[cfg(feature = "clock-probe")]
            {
                capture.report(probe_mode);
                #[cfg(all(feature = "direct-clock-probe", not(feature = "direct-fast-probe")))]
                if result.is_ok() {
                    for (label, (cl, sph_low)) in [
                        "before DMA", "before TX", "EOF observed", "after SPH high", "after DMA stop",
                    ].into_iter().zip(epdpi_esp::i2s_parallel::direct_probe_counts()) {
                        esp_println::println!("I2S stage {label}: CL={cl}; SPH-low={sph_low}");
                    }
                }
                if let Some(registers) = register_snapshot {
                    for (name, value) in [
                        "CONF", "CONF2", "SAMPLE_RATE_CONF", "CLKM_CONF", "FIFO_CONF",
                        "CONF1", "CONF_CHAN", "TIMING", "LC_CONF", "OUT_LINK",
                    ].into_iter().zip(registers) {
                        esp_println::println!("I2S1 {name}=0x{value:08X}");
                    }
                }
            }
            match &final_snapshot {
                Ok(snapshot) => log_snapshot(*snapshot),
                Err(error) => esp_println::println!("Final PCAL readback failed: {error:?}"),
            }
            match (result, final_snapshot) {
                (Ok(()), Ok(snapshot)) if !snapshot.pgood_pin_high() && !snapshot.clock_enabled() => {
                    esp_println::println!("PASS: one board DMA row; bias never requested; shutdown verified.");
                }
                (Err(error), _) => {
                    esp_println::println!("FAIL: board row check: {error:?}");
                    esp_println::println!("PMIC fault evidence: {:?}", bus.power().pmic_fault_snapshot());
                }
                _ => esp_println::println!("FAIL: final shutdown readback."),
            }
            halt();
        }

        #[cfg(feature = "pmic-bias-check")]
        {
            let check = bus.check_panel_bias();
            // Report only after the ramp and shutdown attempt have returned.
            if let Some(baseline) = bus.power().idle_pmic_snapshot() {
                esp_println::println!("Factory snapshot captured before ramp:");
                log_pmic(baseline);
            }
            match &check.ramp {
                Ok(ready) => {
                    esp_println::println!(
                        "Bias-ready readbacks: ENABLE=0x{:02X} PG=0x{:02X}; captured before shutdown.",
                        ready.enable, ready.power_good,
                    );
                    log_snapshot(ready.expander);
                }
                Err(error) => esp_println::println!("Bias check failed: {error:?}"),
            }
            if let Err(error) = check.shutdown {
                esp_println::println!("Shutdown verification failed: {error:?}. Treat rail state as unknown.");
                match bus.inspect() {
                    Ok(snapshot) => esp_println::println!("Final PCAL readback: {snapshot:?}"),
                    Err(error) => esp_println::println!("Final PCAL readback unavailable: {error:?}"),
                }
            } else {
                match bus.inspect() {
                    Ok(snapshot) => {
                        log_snapshot(snapshot);
                        if check.ramp.is_ok() {
                            esp_println::println!("PASS: one panel bias cycle; shutdown readbacks verified.");
                        } else {
                            esp_println::println!("Shutdown readbacks verified after failed ramp.");
                        }
                    }
                    Err(error) => esp_println::println!("Final inspection failed: {error:?}"),
                }
            }
            esp_println::println!("PMIC fault evidence: {:?}", bus.power().pmic_fault_snapshot());
            esp_println::println!("Halted; no automatic retry.");
            halt();
        }

        #[cfg(feature = "low-voltage-prep")]
        {
            let cycles = if cfg!(feature = "low-voltage-cycles") { 100 } else { 1 };
            let mut baseline: Option<PmicSnapshot> = None;
            let mut prep_min = u64::MAX;
            let mut prep_max = 0u64;
            let mut off_min = u64::MAX;
            let mut off_max = 0u64;
            esp_println::println!("Low-voltage cycle test: {cycles} cycle(s); HV locked.");
            for cycle in 1..=cycles {
                let started = Instant::now();
                if let Err(error) = bus.prepare_low_voltage() {
                    esp_println::println!("Cycle {cycle}/{cycles} preparation failed: {error:?}. Halted.");
                    halt();
                }
                let prep_us = started.elapsed().as_micros();
                // Do not return early on a diagnostic mismatch before attempting
                // shutdown. The PMIC is asleep and HV has never been requested.
                let prepared = bus.inspect();
                let pmic = bus.power().idle_pmic_snapshot();
                let prepared_ok = match prepared {
                    Ok(snapshot) => {
                        if cycle == 1 { log_snapshot(snapshot); }
                        let ok = check_transition(initial, snapshot, false);
                        if !ok {
                            esp_println::println!("Cycle {cycle}/{cycles} unexpected prepared registers:");
                            log_snapshot(snapshot);
                        }
                        ok
                    }
                    Err(error) => {
                        esp_println::println!("Cycle {cycle}/{cycles} prepared inspection failed: {error:?}");
                        false
                    }
                };
                let pmic_ok = match pmic {
                    Some(snapshot) => {
                        if let Some(reference) = baseline {
                            if snapshot != reference {
                                esp_println::println!("Cycle {cycle}/{cycles} PMIC standby configuration changed:");
                                log_pmic(snapshot);
                                false
                            } else {
                                true
                            }
                        } else {
                            baseline = Some(snapshot);
                            log_pmic(snapshot);
                            snapshot.enable == 0 && snapshot.power_good == 0
                        }
                    }
                    None => {
                        esp_println::println!("Cycle {cycle}/{cycles} missing fresh PMIC snapshot");
                        false
                    }
                };
                let started = Instant::now();
                if let Err(error) = bus.shutdown_panel() {
                    esp_println::println!("Cycle {cycle}/{cycles} shutdown failed: {error:?}. Halted.");
                    halt();
                }
                let off_us = started.elapsed().as_micros();
                let released_ok = match bus.inspect() {
                    Ok(snapshot) => {
                        if cycle == 1 || cycle == cycles { log_snapshot(snapshot); }
                        let ok = check_transition(initial, snapshot, true);
                        if !ok {
                            esp_println::println!("Cycle {cycle}/{cycles} unexpected released registers:");
                            log_snapshot(snapshot);
                        }
                        ok
                    }
                    Err(error) => {
                        esp_println::println!("Cycle {cycle}/{cycles} released inspection failed: {error:?}");
                        false
                    }
                };
                if !prepared_ok || !pmic_ok || !released_ok {
                    esp_println::println!("FAIL: cycle {cycle}/{cycles}; no further cycles. Halted.");
                    halt();
                }
                prep_min = prep_min.min(prep_us);
                prep_max = prep_max.max(prep_us);
                off_min = off_min.min(off_us);
                off_max = off_max.max(off_us);
                esp_println::println!("PASS cycle {cycle}/{cycles}: prep={prep_us} us shutdown={off_us} us");
                // Let the PMIC settle in sleep between cycles. This is a
                // low-voltage diagnostic interval, not an HV discharge proof.
                if cycle < cycles { Delay::new().delay_millis(100); }
            }
            esp_println::println!("PASS: {cycles}/{cycles} low-voltage cycles; PMIC configuration unchanged; HV never enabled.");
            esp_println::println!("Preparation min/max: {prep_min}/{prep_max} us; shutdown min/max: {off_min}/{off_max} us");
            esp_println::println!("Panel GPIO shutdown complete; no further cycles.");
            loop {
                match bus.inspect() {
                    Ok(snapshot) => log_snapshot(snapshot),
                    Err(error) => {
                        esp_println::println!("Post-prepare inspection failed: {error:?}. Halted.");
                        loop { core::hint::spin_loop(); }
                    }
                }
                wait_for_next_snapshot();
            }
        }
    }
}
