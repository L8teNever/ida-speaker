// Austauschbare Wake-Word-Erkennung.
//
// Die Mikrofon-Kette (audio_in.c) ruft nur diese Funktionen auf. Ein neues Verfahren (z. B. ein eigenes,
// selbst trainiertes Wort mit microWakeWord) bekommt eine eigene Datei wake_<name>.c, die genau diese
// Funktionen umsetzt, und eine Auswahl in Kconfig.projbuild (IDA_WAKE_ENGINE). Sonst ändert sich nichts.
#pragma once

#include <stdbool.h>
#include "esp_afe_sr_iface.h"
#include "model_path.h"

// Name des Worts/Verfahrens für Log und Server ("jarvis", "none", ...)
const char *wake_name(void);

// Vor dem Anlegen der Echo-Filterung: Engine darf die AFE-Konfiguration anpassen
// (WakeNet läuft z. B. direkt in der AFE mit).
void wake_configure(afe_config_t *cfg, srmodel_list_t *models);

// Nach dem Anlegen der AFE einmal aufgerufen
void wake_attach(const esp_afe_sr_iface_t *afe, esp_afe_sr_data_t *data);

// Für jeden AFE-Block (echo-gefiltert, 16 kHz mono in res->data). true = Wort erkannt.
bool wake_detect(const afe_fetch_result_t *res);

// Erkennung pausieren (während das Board streamt) und wieder einschalten
// Empfindlichkeit: 0 = Standard des Modells, 1–10 = immer empfindlicher (Schwelle 0,81 … 0,45)
void wake_set_level(int level);
// Musik läuft: Empfindlichkeit vorübergehend um ein paar Stufen erhöhen
void wake_set_music(bool on);

void wake_pause(void);
void wake_resume(void);
