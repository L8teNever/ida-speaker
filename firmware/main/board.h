// Hardware des Waveshare ESP32-S3-AUDIO-Boards: Codecs (ES7210 Mikrofone, ES8311 Lautsprecher),
// IO-Expander (Verstärker, Tasten) und LED-Ring. Pins aus den Waveshare-Beispielen übernommen.
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "esp_err.h"

#define BOARD_RATE 16000     // Mikrofon und Lautsprecher laufen auf demselben 16-kHz-Takt
#define BOARD_MIC_CHANNELS 4 // ES7210 liefert 4 Kanäle: Referenz, Mikro 1, frei, Mikro 2
#define BOARD_MIC_FORMAT "RMNM"
#define BOARD_LED_COUNT 7

// Tasten am IO-Expander (TCA9555, EXIO 9/10/11) und BOOT (GPIO 0). Bitmaske für board_buttons().
// RESET ist fest verdrahtet (startet den Chip neu) und lässt sich nicht abfragen.
#define BOARD_BTN_UP (1u << 0)   // EXIO 9: lauter
#define BOARD_BTN_MAIN (1u << 1) // EXIO 10: Mitte (Sprechen/Stopp, lang = stumm)
#define BOARD_BTN_DOWN (1u << 2) // EXIO 11: leiser
#define BOARD_BTN_BOOT (1u << 3) // GPIO 0: BOOT-Taste, nach dem Start frei nutzbar

esp_err_t board_init(void);

// Liest rohe Mikrofon-Daten (BOARD_MIC_CHANNELS verschachtelt, 16 Bit). Blockiert im Takt.
esp_err_t board_mic_read(int16_t *buf, size_t bytes);

// Spielt Mono-PCM (16 Bit, 16 kHz). Blockiert im Takt des Lautsprechers.
esp_err_t board_play(const int16_t *mono, size_t samples);

// Lautstärke 0–100 am Codec
void board_set_volume(int volume);

// Gedrückte Tasten als Bitmaske (BOARD_BTN_*)
uint32_t board_buttons(void);

// LED-Ring: alle LEDs auf eine Farbe, oder einzelne LED (dann board_led_show()).
void board_led_fill(uint8_t r, uint8_t g, uint8_t b);
void board_led_set(int index, uint8_t r, uint8_t g, uint8_t b);
void board_led_show(void);
// Helligkeit aller LEDs in Prozent (1–100), gilt ab dem nächsten board_led_set/fill; nachts vom Server gesetzt.
void board_led_dim(int percent);
int board_led_level(void); // aktuelle Helligkeit in Prozent (für das Display am Pi)
// Ring ganz aus (Einstellung an der Station; das Display zeigt den Zustand). Gilt ab dem nächsten Zeichnen, die
// gemeldete Helligkeit bleibt. Geht der Pi verloren, schaltet linkusb.c den Ring wieder an.
void board_led_off(bool off);
