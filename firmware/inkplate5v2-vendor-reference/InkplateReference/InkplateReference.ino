// SPDX-License-Identifier: GPL-3.0-only
// Optical control for Inkplate 5 Gen 2. All panel driving is performed
// by the unmodified Soldered InkplateLibrary, not the Rust driver.
#ifndef ARDUINO_INKPLATE5V2
#error "Select Soldered Inkplate 5V2"
#endif
#include <Inkplate.h>

Inkplate display(INKPLATE_3BIT);

void setup()
{
    Serial.begin(115200);
    delay(500);
    while (Serial.available()) Serial.read();
    Serial.println("Inkplate 5V2 / Soldered 11.2.2 optical reference");
    Serial.println("ARM VENDOR MONO or ARM VENDOR GRAY (one operation per boot, 60 s)");
    char command[32] = {};
    size_t length = 0;
    bool overflow = false;
    bool armed = false;
    bool gray = false;
    const unsigned long start = millis();
    while (millis() - start < 60000UL && !armed)
    {
        if (!Serial.available()) {
            delay(10);
            continue;
        }
        const int c = Serial.read();
        if (c == '\r' || c == '\n') {
            if (!overflow && strcmp(command, "ARM VENDOR MONO") == 0) {
                armed = true;
            } else if (!overflow && strcmp(command, "ARM VENDOR GRAY") == 0) {
                armed = true;
                gray = true;
            }
            length = 0;
            command[0] = 0;
            overflow = false;
        } else if (length + 1 < sizeof(command)) {
            command[length++] = static_cast<char>(c);
            command[length] = 0;
        } else {
            overflow = true;
        }
    }
    if (!armed) {
        Serial.println("Not armed; no display initialization or refresh.");
        return;
    }
    if (!psramFound() || ESP.getFreePsram() < 1024UL * 1024UL) {
        Serial.println("FAIL: insufficient PSRAM; no display initialization.");
        return;
    }
    display.begin();
    display.selectDisplayMode(gray ? INKPLATE_3BIT : INKPLATE_1BIT);
    display.clearDisplay();
    const int width = display.width();
    const int height = display.height();
    if (width != 1280 || height != 720) {
        Serial.println("FAIL: unexpected panel dimensions; no refresh.");
        return;
    }
    for (int band = 0; band < 8; ++band) {
        const int left = band * width / 8;
        const int right = (band + 1) * width / 8;
        const uint16_t color = gray ? band : (band % 2 == 0 ? BLACK : WHITE);
        display.fillRect(left, 0, right - left, height, color);
    }
    Serial.printf("Starting Soldered %s bands.\n", gray ? "grayscale" : "monochrome");
    const unsigned long before = millis();
    display.display(false);
    Serial.printf("Vendor display() returned after %lu ms. Inspect the panel.\n", millis() - before);
    Serial.println("No more refreshes this boot. Vendor API does not expose a verified shutdown result.");
}

void loop()
{
    delay(1000);
}
