#!/usr/bin/env python3
"""Build a separate timing/register trace and fixed clear-only comparison."""
import sys
from pathlib import Path

library, sketch = map(Path, sys.argv[1:])
driver = library / "src/boards/Inkplate5V2/Inkplate5V2Driver.cpp"
source = driver.read_text()

def once(text, old, new):
    if text.count(old) != 1:
        raise ValueError(f"expected exactly one vendor anchor: {old!r}")
    return text.replace(old, new, 1)

source = once(source, "SdFat sd;", r"""SdFat sd;

// Diagnostic-only; no waveform or power writes. Avoid serial output
// during the refresh. The instrumented binary is not the stock baseline.
namespace {
struct CleanFrameTrace {
    uint32_t begin, gate_end, end, gap;
    uint8_t code;
};
CleanFrameTrace clean_trace[49] = {};
unsigned clean_frames = 0;
uint32_t clean_rows[2][4][3] = {};
uint8_t live_regs[9] = {};
bool gap_mode = false;
bool clear_only = false;
bool guard_latch = false;
bool live_valid = false;
const uint8_t trace_regs[] = {1, 2, 3, 4, 9, 10, 11, 12, 15};
}
void inkplate_enable_clean_gap() { gap_mode = true; }
void inkplate_select_clear_only(bool guarded) {
    clear_only = true;
    guard_latch = guarded;
}
void inkplate_print_clean_trace()
{
    Serial.printf("TRACE clear_only=%u guarded_latch=%u added cleaning gap=%u us\n",
                  unsigned(clear_only), unsigned(guard_latch), gap_mode ? 6135U : 0U);
    Serial.printf("TRACE live PMIC captured=%u regs [01,02,03,04,09,0A,0B,0C,0F]:",
                  unsigned(live_valid));
    for (auto v : live_regs) Serial.printf(" %02X", unsigned(v));
    Serial.println();
    Serial.printf("TRACE clean frames=%u; fields code,gate_us,frame_us,gap_us\n", clean_frames);
    for (unsigned i = 0; i < clean_frames; ++i) {
        const auto &f = clean_trace[i];
        Serial.printf("TRACE frame %u: %02X %lu %lu %lu\n", i,
            unsigned(f.code), (unsigned long)(f.gate_end-f.begin),
            (unsigned long)(f.end-f.begin), (unsigned long)f.gap);
    }
    for (unsigned f = 0; f < 2 && f < clean_frames; ++f)
        for (unsigned r = 0; r < 4; ++r)
            Serial.printf("TRACE row %u/%u: start/send_return/latch_return us=%lu/%lu/%lu\n",
                f,r,(unsigned long)clean_rows[f][r][0],
                (unsigned long)clean_rows[f][r][1],(unsigned long)clean_rows[f][r][2]);
}
""")
source = once(source, "void EPDDriver::clean(uint8_t c, uint8_t rep)\n{\n    einkOn();",
    """void EPDDriver::clean(uint8_t c, uint8_t rep)
{
    const bool ready = einkOn();
    if (clean_frames == 0 && ready && !live_valid) {
        for (unsigned i = 0; i < sizeof(trace_regs); ++i)
            live_regs[i] = pmic.readReg(trace_regs[i]);
        live_valid = true;
    }""")
# In the explicitly selected clear-only mode, use the vendor's exact
# initial 48 cleaning frames and final skip, then its normal power-off.
# All regular vendor refresh commands retain the original drawing loop.
source = once(source, "    // Send everything to the display. There are 9 waveform phases to get the needed graycale.",
    """    if (clear_only)
    {
        clean(3, 1);
        einkOff();
        return;
    }

    // Send everything to the display. There are 9 waveform phases to get the needed graycale.""")
# Only alter row latch timing within clean(), and only in the guarded
# clear-only mode. Leave all nine grayscale drawing phases untouched.
start = source.index("void EPDDriver::clean(uint8_t c, uint8_t rep)")
end = source.index("void EPDDriver::hscan_start", start)
clean = source[start:end]
clean = once(clean, """        vscan_start();
        for (int i = 0; i < E_INK_HEIGHT; ++i)
        {
            // Send the data using I2S DMA driver.
            sendDataI2S(myI2S, _dmaI2SDesc);
            vscan_end();
        }
        delayMicroseconds(230);""", """        const unsigned f = clean_frames;
        const bool capture = f < 49;
        // A separate explicitly armed A/B experiment: add the observed
        // Rust inter-frame gap to the first 48 clean frames only.
        // Leave the grayscale drawing loop and final skip unchanged.
        if (gap_mode && f > 0 && f < 48) delayMicroseconds(6135);
        if (capture) {
            clean_trace[f].code = data;
            clean_trace[f].begin = micros();
            clean_trace[f].gap = f ? clean_trace[f].begin-clean_trace[f-1].end : 0;
        }
        vscan_start();
        if (capture) clean_trace[f].gate_end = micros();
        for (int i = 0; i < E_INK_HEIGHT; ++i)
        {
            const bool sample = f < 2 && i < 4;
            if (sample) clean_rows[f][i][0] = micros()-clean_trace[f].begin;
            sendDataI2S(myI2S, _dmaI2SDesc);
            if (sample) clean_rows[f][i][1] = micros()-clean_trace[f].begin;
            if (guard_latch) {
                CKV_CLEAR;
                delayMicroseconds(1);
                LE_SET;
                delayMicroseconds(1);
                LE_CLEAR;
                delayMicroseconds(1);
            } else {
                vscan_end();
            }
            if (sample) clean_rows[f][i][2] = micros()-clean_trace[f].begin;
        }
        delayMicroseconds(230);
        if (capture) {
            clean_trace[f].end = micros();
            ++clean_frames;
        }""")
source = source[:start] + clean + source[end:]
driver.write_text(source)
# Use the same one-shot sketch and only append the post-refresh report.
s = sketch.read_text()
s = once(s, "Inkplate display(INKPLATE_3BIT);",
    "Inkplate display(INKPLATE_3BIT);\nvoid inkplate_print_clean_trace();\nvoid inkplate_enable_clean_gap();\nvoid inkplate_select_clear_only(bool guarded);")
s = once(s, 'ARM VENDOR MONO or ARM VENDOR GRAY (one operation per boot, 60 s)',
    'ARM VENDOR MONO, ARM VENDOR GRAY, ARM VENDOR GAP GRAY, ARM VENDOR CLEAR or ARM VENDOR GUARDED CLEAR (one operation per boot, 60 s)')
s = once(s, '    bool gray = false;', '    bool gray = false;\n    bool gap = false;\n    bool clear = false;\n    bool guarded = false;')
s = once(s, '                gray = true;\n            }',
    '                gray = true;\n            } else if (!overflow && strcmp(command, "ARM VENDOR GAP GRAY") == 0) {\n                armed = true;\n                gray = true;\n                gap = true;\n            } else if (!overflow && strcmp(command, "ARM VENDOR CLEAR") == 0) {\n                armed = true;\n                gray = true;\n                clear = true;\n            } else if (!overflow && strcmp(command, "ARM VENDOR GUARDED CLEAR") == 0) {\n                armed = true;\n                gray = true;\n                clear = true;\n                guarded = true;\n            }')
s = once(s, "    display.display(false);",
    "    if (gap) inkplate_enable_clean_gap();\n    if (clear) inkplate_select_clear_only(guarded);\n    display.display(false);\n    inkplate_print_clean_trace();")
s = once(s, '    Serial.printf("Starting Soldered %s bands.\\n", gray ? "grayscale" : "monochrome");',
    '    if (clear) Serial.printf("Starting Soldered clear only; guarded=%u.\\n", unsigned(guarded));\n    else Serial.printf("Starting Soldered %s bands.\\n", gray ? "grayscale" : "monochrome");')
s = once(s, "Soldered 11.2.2 optical reference", "Soldered 11.2.2 INSTRUMENTED reference")
sketch.write_text(s)
