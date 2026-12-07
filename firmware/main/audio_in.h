// Mikrofon-Kette: ES7210 → Echo-Filter (esp-sr AFE, Referenz = was der Lautsprecher wirklich spielt)
// → Wake-Word (wake.h) oder Stream zum Server.
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef void (*audio_wake_cb_t)(void);
typedef void (*audio_pcm_cb_t)(const int16_t *pcm, size_t samples); // gefiltert, 16 kHz mono

typedef void (*audio_stop_cb_t)(void);
typedef void (*audio_heard_cb_t)(int ago_ms);

bool audio_in_start(audio_wake_cb_t on_wake, audio_pcm_cb_t on_pcm);

// „Stella stopp“ erkannt, während etwas lief (Gespräch, Antwort, Musik, Wecker). Läuft im Mikrofon-Task.
void audio_in_set_stop_cb(audio_stop_cb_t on_stop);

// Songtext-Abgleich: `ms` lang auf den Messton (2000 Hz) am rohen Mikrofon warten; on_heard bekommt, vor wie vielen
// Millisekunden er anfing. Läuft im Mikrofon-Task.
void audio_in_listen(int ms);
void audio_in_set_heard_cb(audio_heard_cb_t on_heard);

// true: gefiltertes Mikrofon an on_pcm geben (Wake-Word pausiert), false: auf das Wake-Word hören
void audio_in_set_streaming(bool on);

// Wake-Word-Erkennung ganz aus (stumm)
void audio_in_set_wake_enabled(bool on);

const char *audio_in_wake_name(void);

// true, wenn die Mikrofon-Kette läuft (false: Start fehlgeschlagen oder übersprungen, nur Tasten)
bool audio_in_running(void);

// Pegel zur Fehlersuche als JSON ({"type":"stats",...}): RMS jedes Roh-Kanals und des gefilterten Signals
// seit dem letzten Aufruf, dazu Kanal-Format und Zahl der erkannten Wake-Words. Setzt die Messung zurück.
void audio_in_stats_json(char *out, size_t len);
