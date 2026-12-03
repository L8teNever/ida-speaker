// Einstellungen im NVS: WLAN, Server, Raumname. Standardwerte kommen aus menuconfig (Kconfig).
#pragma once

#include <stdbool.h>

typedef struct {
    char ssid[33];
    char password[65];
    char server[96]; // Host, Host:Port (Port Standard 8080) oder ganze Adresse ws://… / wss://…
    char token[65];  // Schlüssel, falls der Server einen verlangt (Betrieb übers Internet)
    char room[32];   // Name für neue Räume (der Server merkt sich den Raum über die MAC)
} settings_t;

void settings_load(settings_t *s);
bool settings_save(const settings_t *s);
bool settings_complete(const settings_t *s);

// Merker im NVS: "WLAN hat mit diesen Einstellungen schon einmal geklappt" und "beim Start ins Setup"
bool settings_flag(const char *key);
void settings_set_flag(const char *key, bool on);

// Kennung des Boards (WLAN-MAC, "aa:bb:cc:dd:ee:ff")
const char *settings_board_id(void);
