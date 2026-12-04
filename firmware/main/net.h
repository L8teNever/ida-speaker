// WLAN: normal als Client, beim ersten Start (oder auf Wunsch) als Setup-Hotspot mit Einstellungsseite.
#pragma once

#include <stdbool.h>
#include "settings.h"

// Verbindet mit dem WLAN und wartet höchstens timeout_ms. Danach verbindet es im Hintergrund weiter.
bool net_connect(const settings_t *s, int timeout_ms);
bool net_connected(void);

typedef enum {
    NET_OK,
    NET_CONNECTING, // verbindet gerade oder Verbindung verloren
    NET_NO_AP,      // WLAN nicht gefunden (Name falsch, zu weit weg, Router aus)
    NET_AUTH,       // WLAN-Passwort falsch
} net_problem_t;
net_problem_t net_problem(void);
// Empfangsstärke in dBm (0 = nicht verbunden)
int net_rssi(void);
// WLAN-Verbindung neu anstoßen (Wächter in main.c, wenn sie lange hängt)
void net_kick(void);
// Für die WLAN-Suche: ohne Verbindung den Dauer-Verbindungsversuch anhalten (true) und danach wieder aufnehmen (false)
void net_pause(bool on);

// Startet den Hotspot "IDA-Board-XXXX" mit Einstellungsseite (http://192.168.4.1).
// Kehrt nicht zurück: nach dem Speichern oder nach 10 Minuten startet das Board neu.
void net_setup_portal(const settings_t *current);
