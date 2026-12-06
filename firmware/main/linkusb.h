// Ton und Steuerung über das USB-Kabel zum Pi (IDA Station) statt über WLAN. Gleiche Nachrichten wie über den
// WebSocket (link.h), der Pi reicht sie an den Server weiter. Rahmen (binär, mitten zwischen Log- und Textzeilen):
//
//   0xA5 0x5A | Typ (1 B) | Länge (2 B, little endian) | Nutzdaten | CRC-8 (Polynom 0x07, über Typ, Länge und Nutzdaten)
//
//   0x01 Board → Pi  JSON-Text an den Server (hello, wake, button, stats)
//   0x02 Pi → Board  JSON-Text vom Server (welcome, state, led, timer, speech, stop, volume, wake)
//   0x03 Board → Pi  Mikrofon-PCM (16 kHz, mono, 16 Bit), 640 B = 20 ms
//   0x04 Pi → Board  Wiedergabe-PCM (wie oben), höchstens 1024 B je Rahmen
//   0x05 Pi → Board  Zustand und Herzschlag, jede Sekunde: {"up":true|false,"problem":0..4,"error":"…"}
//
// Einstellungen (get/set/scan/reboot) bleiben Textzeilen wie bisher (usbcfg.h), ebenso die Ring-Meldungen.
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "link.h"

#define LU_MAGIC0 0xA5
#define LU_MAGIC1 0x5A
#define LU_MAX 1100 // größte Nutzlast eines Rahmens
#define LU_JSON_UP 0x01
#define LU_JSON_DOWN 0x02
#define LU_PCM_UP 0x03
#define LU_PCM_DOWN 0x04
#define LU_STATE 0x05

uint8_t lu_crc8(const uint8_t *data, size_t len, uint8_t crc);

// Ton über den Pi für diesen Start? (Einstellung "via_pi" und kein WLAN-Notbetrieb). Fest ab usbcfg_start().
bool lu_active(void);
// Vom Treiber-Start in usbcfg.c: Modus festlegen
void lu_init(void);

// Rahmen vom Pi (aus dem USB-Lese-Task in usbcfg.c)
void lu_on_frame(uint8_t type, const uint8_t *data, size_t len);

// link.h über USB
void lu_link_start(const char *hello, link_text_cb_t on_text, link_pcm_cb_t on_pcm, link_state_cb_t on_state);
bool lu_connected(void);
link_problem_t lu_problem(void);
const char *lu_error(void);
void lu_send_json(const char *json);
void lu_send_pcm(const int16_t *pcm, size_t samples);
