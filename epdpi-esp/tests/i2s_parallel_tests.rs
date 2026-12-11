#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Pure host verification of the original ESP32 I2S1 byte order.

use epdpi_esp::i2s_parallel::{PackError, pack_i2s1_scanline};

#[test]
fn a_four_byte_dma_word_is_swizzled_into_esp32_order() {
    let mut output = [0u8; 4];
    assert_eq!(pack_i2s1_scanline(&[0x10, 0x21, 0x32, 0x43], &mut output), Ok(4));
    assert_eq!(output, [0x32, 0x43, 0x10, 0x21]);
}

#[test]
fn multiple_words_keep_the_requested_wire_order() {
    let input: Vec<u8> = (0..=255).collect();
    let mut packed = [0xEEu8; 260];
    assert_eq!(pack_i2s1_scanline(&input, &mut packed), Ok(256));
    assert_eq!(&packed[256..], &[0xEE; 4]);

    // I2S1 on the classic ESP32 reverses 16-bit halves of each DMA word.
    // Simulate the peripheral's on-wire ordering to ensure the bytes match.
    let mut on_wire = Vec::new();
    for dma_word in packed[..256].as_chunks::<4>().0 {
        on_wire.extend_from_slice(&dma_word[2..4]);
        on_wire.extend_from_slice(&dma_word[0..2]);
    }
    assert_eq!(on_wire, input);
}

#[test]
fn refuses_invalid_lengths_without_touching_the_buffer() {
    let mut data = [0x5Au8; 8];
    assert_eq!(pack_i2s1_scanline(&[], &mut data), Err(PackError::Empty));
    assert_eq!(
        pack_i2s1_scanline(&[0x11; 6], &mut data),
        Err(PackError::NotWordAligned)
    );
    assert_eq!(
        pack_i2s1_scanline(&[0x12; 12], &mut data),
        Err(PackError::TooLong)
    );
    assert!(data.iter().all(|&b| b == 0x5A));
}

#[test]
fn can_pack_a_336_byte_scanline_with_trailing_clocks() {
    // Soldered's Inkplate 5V2 uses 1280 / 4 = 320 pixel-drive bytes
    // followed by 16 dummy clock bytes.
    let mut line = [0xFFu8; 336];
    line[320..].fill(0);
    let mut dma = [0x77u8; 336];
    assert_eq!(pack_i2s1_scanline(&line, &mut dma), Ok(336));
    assert_eq!(&dma[320..], &[0; 16]);
    assert!(dma[..320].iter().all(|&b| b == 0xFF));
}

#[test]
fn fused_gray_encoder_matches_logical_encoder_and_vendor_packing() {
    use epdpi::{Ed052tc4 as P, EpdPanel, waveform::GrayPass};
    use epdpi_esp::i2s_parallel::{InkplateGrayDmaPass, pack_inkplate5v2_scanline};

    for pass in 0..P::PASSES {
        let gray = GrayPass::new(P::WAVEFORM_LUT, P::PASSES, pass);
        let fused = InkplateGrayDmaPass::new(pass);
        let mut row = [0; 640];
        let mut logical = [0; 336];
        let mut expected = [0; 336];
        let mut actual = [0; 336];
        // Enumerate all ordered Gray4 byte pairs across all output positions.
        // Neighboring pairs differ, exposing word/row reversal mistakes.
        for base in (0..65536usize).step_by(320) {
            for (i, pair) in row.chunks_exact_mut(2).enumerate() {
                pair.copy_from_slice(&((base + i) as u16).to_be_bytes());
            }
            logical.fill(0x5a);
            expected.fill(0xa5);
            actual.fill(0x77);
            gray.scanline::<P>(&row, &mut logical);
            assert_eq!(pack_inkplate5v2_scanline(&logical, &mut expected), Ok(336));
            fused.encode_row(&row, &mut actual);
            assert_eq!(actual, expected, "phase {pass}, pair base {base}");
            assert_eq!(&actual[320..], &[0; 16]);
        }
    }
}

#[test]
fn standalone_inkplate_packers_match_existing_layout_and_validation() {
    use epdpi_esp::i2s_parallel::{
        pack_inkplate5v2_bitwise, pack_inkplate5v2_lookup, pack_inkplate5v2_scanline,
    };

    let variants = [
        pack_inkplate5v2_lookup as fn(&[u8], &mut [u8]) -> Result<usize, PackError>,
        pack_inkplate5v2_bitwise,
    ];
    // Every byte value at every position, with distinct adjacent bytes and
    // nonzero padding. Also exercise an intentionally unaligned slice and
    // ensure bytes after the transfer length are not overwritten.
    let mut input = [0u8; 337];
    let logical = &mut input[1..];
    for seed in 0..=255usize {
        for (i, byte) in logical.iter_mut().enumerate() {
            *byte = (seed + i * 73) as u8;
        }
        let mut reference = [0x5a; 341];
        assert_eq!(pack_inkplate5v2_scanline(logical, &mut reference[1..]), Ok(336));
        for pack in variants {
            let mut actual = [0x5a; 341];
            assert_eq!(pack(logical, &mut actual[1..]), Ok(336));
            assert_eq!(actual, reference, "seed {seed}");
            assert_eq!(actual[0], 0x5a);
            assert_eq!(&actual[337..], &[0x5a; 4]);
        }
    }

    for pack in variants {
        for length in [0, 319, 320, 335, 337] {
            let mut output = [0xa5; 336];
            assert_eq!(
                pack(&[0; 337][..length], &mut output),
                Err(PackError::WrongInkplateScanlineLength),
            );
            assert_eq!(output, [0xa5; 336]);
        }
        let mut short = [0xa5; 335];
        assert_eq!(pack(&[0; 336], &mut short), Err(PackError::TooLong));
        assert_eq!(short, [0xa5; 335]);
    }
}
