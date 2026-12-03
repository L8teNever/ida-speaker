// WebSocket zum ida-server (ws://<server>/board). Verbindet sich bei Abbruch selbst neu.
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "settings.h"

typedef void (*link_text_cb_t)(const char *json, size_t len);
typedef void (*link_pcm_cb_t)(const uint8_t *pcm, size_t len);
typedef void (*link_state_cb_t)(bool connected);

void link_start(const settings_t *s, const char *wake_name, link_text_cb_t on_text, link_pcm_cb_t on_pcm,
                link_state_cb_t on_state);
bool link_connected(void);
const char *link_error(void); // warum die letzte Verbindung nicht klappte (leer = kein Fehler)
void link_send_json(const char *json);
void link_send_pcm(const int16_t *pcm, size_t samples);
