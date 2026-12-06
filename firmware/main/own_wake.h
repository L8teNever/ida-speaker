// Eigenes, selbst trainiertes Wake-Word (microWakeWord, siehe ../../tools/wakeword).
//
// Läuft zusätzlich zur Erkennung aus wake.h auf dem echo-gefilterten Mikrofon. Das Modell liegt als
// models/stella.tflite neben main/. Fehlt es beim Bauen, tun diese Funktionen nichts.
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Modelle laden (Weckwort models/stella.tflite, Stopp-Wort models/stella-stop.tflite). false = keins eingebaut oder passt.
bool own_wake_init(void);

#define OWN_HIT_WAKE 1
#define OWN_HIT_STOP 2

// Beide Modelle mit denselben Merkmalen füttern (16 kHz mono). Ergebnis: OWN_HIT_WAKE | OWN_HIT_STOP. Nur aus einem Task.
int own_wake_feed(const int16_t *pcm, size_t samples);

// 16 kHz mono, beliebig lange Stücke. true = Wort erkannt. Nur aus einem Task aufrufen.
bool own_wake_detect(const int16_t *pcm, size_t samples);

// Nach einer Pause (Gespräch, stumm): alte Werte vergessen
void own_wake_reset(void);

// Empfindlichkeit wie wake_set_level: 0 = Standard, 1–10 = immer empfindlicher (Schwelle 0,95 … 0,50)
void own_wake_set_level(int level);

// Höchster Wert in % (über das Fenster gemittelt) seit dem letzten Aufruf, -1 = kein Modell
int own_wake_peak(void);

// Rechenzeit pro Durchlauf in µs (alle 30 ms einer, beide Modelle zusammen), Höchstwert seit dem letzten Aufruf
int own_wake_max_us(void);

// Stopp-Wort „Stella stopp / Stopp Stella / Stella aus“: eingebaut und geladen?
bool stop_word_available(void);
void stop_word_reset(void);
// Höchster Wert in % seit dem letzten Aufruf, -1 = kein Modell
int stop_word_peak(void);

#ifdef __cplusplus
}
#endif
