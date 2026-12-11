//! Panel and bus traits.

/// Color capability of a panel.
///
/// More modes (1 and 2 bits per pixel are planned) can be added in a minor version, so a `match`
/// outside this crate needs a wildcard arm.
///
/// ```compile_fail,E0004
/// use epdpi::ColorMode;
///
/// fn bits(mode: ColorMode) -> u8 {
///     match mode {
///         ColorMode::BlackWhite => 1,
///         ColorMode::Grayscale16 => 4,
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[non_exhaustive]
pub enum ColorMode {
    /// Black and white only.
    BlackWhite,
    /// Eight gray levels. The framebuffer still stores 4 bits per pixel; the panel
    /// waveform maps pairs of adjacent levels to one physical gray level.
    Grayscale8,
    /// Sixteen gray levels, 4 bits per pixel in the framebuffer.
    #[default]
    Grayscale16,
}

/// Drive code sent to the source drivers for one pixel during one pass.
///
/// Two bits per pixel go over the bus, four pixels per byte, first pixel in bits 7:6.
///
/// The enum is `#[non_exhaustive]`: a `match` outside the crate needs a wildcard arm, so
/// future source-driver codes can be added without breaking callers:
///
/// ```
/// use epdpi::DriveCode;
///
/// fn label(code: DriveCode) -> &'static str {
///     match code {
///         DriveCode::Hold => "hold",
///         _ => "drive",
///     }
/// }
/// assert_eq!(label(DriveCode::Hold), "hold");
/// ```
///
/// Without the wildcard arm it does not compile:
///
/// ```compile_fail,E0004
/// use epdpi::DriveCode;
///
/// fn label(code: DriveCode) -> &'static str {
///     match code {
///         DriveCode::Hold | DriveCode::Darken | DriveCode::Lighten => "every code named",
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[repr(u8)]
#[non_exhaustive]
pub enum DriveCode {
    /// No voltage across the pixel, it keeps its current shade.
    Hold = 0,
    /// Push the pixel towards black.
    Darken = 1,
    /// Push the pixel towards white.
    Lighten = 2,
    /// The fourth source-driver code, used by some panels for a final idle pass.
    /// It is distinct from `Hold` on the wire; the physical effect is panel-specific.
    Skip = 3,
}

/// Static physical facts about one raw-parallel panel, held by a zero-sized type.
pub trait EpdPanel {
    /// Physical width of the panel in pixels. Must be a multiple of 4.
    const WIDTH: u32;

    /// Physical height of the panel in pixels.
    const HEIGHT: u32;

    /// Color capability of the panel.
    const COLOR_MODE: ColorMode = ColorMode::Grayscale16;

    /// Explicit opt-in for the generic four-pass FastMono waveform. This
    /// waveform is only validated for panels which enable it; a panel with
    /// a different vendor waveform must leave this false.
    const SUPPORTS_FAST_MONO: bool = false;

    /// Factory target VCOM in millivolts, for boards that program it through a PMIC.
    const VCOM_MV: Option<i16> = None;

    /// Dummy bytes clocked after each row's pixel data.
    const LINE_PADDING: usize = 0;

    /// Bytes per framebuffer row at 4 bits per pixel.
    const FB_STRIDE_BYTES: usize = Self::WIDTH as usize / 2;

    /// Bytes in one 4 bits per pixel framebuffer.
    const FB_BYTES: usize = Self::FB_STRIDE_BYTES * Self::HEIGHT as usize;

    /// Bytes of pixel data per bus scanline, at 2 bits per pixel.
    const SCANLINE_PIXEL_BYTES: usize = Self::WIDTH as usize / 4;

    /// Bytes per bus scanline including trailing dummy clocks.
    const SCANLINE_BYTES: usize = Self::SCANLINE_PIXEL_BYTES + Self::LINE_PADDING;

    /// Full-screen cleaning pattern. Every `(code, passes)` pair sends the uniform drive
    /// code over the whole panel for that many frames, in the given order.
    /// The default preserves the ED047TC1 cleaning behavior. A different panel can
    /// override this without changing the generic refresh engine.
    const CLEAR_SEQUENCE: &'static [(DriveCode, usize)] = &[
        (DriveCode::Darken, crate::waveform::CLEAR_PASSES),
        (DriveCode::Lighten, crate::waveform::CLEAR_PASSES),
    ];

    /// Drive code for the final idle frame after refresh or clear.
    const POST_REFRESH_CODE: DriveCode = DriveCode::Hold;

    /// Waveform matrix, `16 * PASSES` bytes. Row `g` (gray level `g`, 0 black to 15 white)
    /// holds one [`DriveCode`] per pass.
    const WAVEFORM_LUT: &'static [u8];

    /// Number of passes in [`WAVEFORM_LUT`](Self::WAVEFORM_LUT).
    const PASSES: usize = Self::WAVEFORM_LUT.len() / 16;

    /// Erase passes of the M5GFX style update, `16 * ERASER_PASSES` bytes. Row `g` is indexed
    /// by the gray level a pixel holds now, so any old picture is first moved towards mid
    /// gray. Empty when the panel has no such table.
    const ERASER_LUT: &'static [u8] = &[];

    /// Number of passes in [`ERASER_LUT`](Self::ERASER_LUT).
    const ERASER_PASSES: usize = Self::ERASER_LUT.len() / 16;

    /// Drawing passes of the M5GFX style update, `16 * QUALITY_PASSES` bytes. Row `g` is
    /// indexed by the target gray level. Empty when the panel has no such table.
    const QUALITY_LUT: &'static [u8] = &[];

    /// Number of passes in [`QUALITY_LUT`](Self::QUALITY_LUT).
    const QUALITY_PASSES: usize = Self::QUALITY_LUT.len() / 16;

    /// Drawing passes of the M5GFX text update, `16 * TEXT_PASSES` bytes, indexed by target
    /// gray. Run after the erase passes. Empty when the panel has no such table.
    const TEXT_LUT: &'static [u8] = &[];

    /// Number of passes in [`TEXT_LUT`](Self::TEXT_LUT).
    const TEXT_PASSES: usize = Self::TEXT_LUT.len() / 16;

    /// Passes of the M5GFX fast update, `16 * FAST_PASSES` bytes, indexed by black or white
    /// target. No erase. Empty when the panel has no such table.
    const FAST_LUT: &'static [u8] = &[];

    /// Number of passes in [`FAST_LUT`](Self::FAST_LUT).
    const FAST_PASSES: usize = Self::FAST_LUT.len() / 16;

    /// Passes of the M5GFX fastest update, `16 * FASTEST_PASSES` bytes. No erase. Empty when
    /// the panel has no such table.
    const FASTEST_LUT: &'static [u8] = &[];

    /// Number of passes in [`FASTEST_LUT`](Self::FASTEST_LUT).
    const FASTEST_PASSES: usize = Self::FASTEST_LUT.len() / 16;
}

/// Hardware transport for a raw-parallel panel: an 8-bit data bus plus the gate and source
/// control lines.
///
/// A frame pass is `start_frame`, then for every row `write_scanline` followed by `next_row`,
/// then `end_frame`.
///
/// Semver rule for this trait: a method added in a later version has a default body, so a bus
/// written outside this workspace keeps compiling. The five methods below are the whole required
/// set.
#[allow(async_fn_in_trait)]
#[maybe_async_cfg::maybe(
    sync(feature = "blocking", keep_self),
    async(not(feature = "blocking"), keep_self)
)]
pub trait EpdParallelBus {
    /// Error emitted by the underlying pins or DMA peripheral.
    type Error;

    /// Switches the panel bias rails on or off, with the settle delays the panel needs.
    async fn set_power(&mut self, on: bool) -> Result<(), Self::Error>;

    /// Pulses SPV and CKV to start a vertical scan at the first row.
    async fn start_frame(&mut self) -> Result<(), Self::Error>;

    /// Streams one scanline of 2 bits per pixel drive codes, padding included, into the
    /// source drivers.
    async fn write_scanline(&mut self, data: &[u8]) -> Result<(), Self::Error>;

    /// Latches the scanline just written and clocks the gate drivers to the next row.
    async fn next_row(&mut self) -> Result<(), Self::Error>;

    /// Ends the vertical scan and lets the panel drivers settle.
    async fn end_frame(&mut self) -> Result<(), Self::Error>;

    /// Write one complete frame with the same scanline on every row.
    ///
    /// The default preserves the regular frame/row protocol. A transport
    /// may override this to reuse immutable DMA data and descriptors, but
    /// must keep the same gate/latch sequence, row count, settle and error
    /// handling as its ordinary frame implementation.
    async fn write_repeated_frame(&mut self, data: &[u8], rows: usize) -> Result<(), Self::Error> {
        self.start_frame().await?;
        for _ in 0..rows {
            self.write_scanline(data).await?;
            self.next_row().await?;
        }
        self.end_frame().await
    }
}
