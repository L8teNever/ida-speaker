#include "settings.h"

#include <stdio.h>
#include <string.h>
#include "esp_mac.h"
#include "nvs.h"
#include "sdkconfig.h"

#define NS "ida"

static void get_str(nvs_handle_t h, const char *key, char *out, size_t len, const char *fallback)
{
    size_t n = len;
    if (h == 0 || nvs_get_str(h, key, out, &n) != ESP_OK) {
        snprintf(out, len, "%s", fallback);
    }
}

void settings_load(settings_t *s)
{
    memset(s, 0, sizeof(*s));
    nvs_handle_t h = 0;
    if (nvs_open(NS, NVS_READONLY, &h) != ESP_OK) {
        h = 0;
    }
    get_str(h, "ssid", s->ssid, sizeof(s->ssid), CONFIG_IDA_WIFI_SSID);
    get_str(h, "pass", s->password, sizeof(s->password), CONFIG_IDA_WIFI_PASSWORD);
    get_str(h, "server", s->server, sizeof(s->server), CONFIG_IDA_SERVER);
    get_str(h, "room", s->room, sizeof(s->room), CONFIG_IDA_ROOM);
    get_str(h, "token", s->token, sizeof(s->token), "");
    if (h) {
        nvs_close(h);
    }
    // Alte Adresse (bis 0.3.6): die Boards laufen jetzt über IDA
    if (strcmp(s->server, "wss://speaker.kulbarts.com/board") == 0) {
        snprintf(s->server, sizeof(s->server), "wss://ida.kulbarts.com/api/v1/speaker/board");
    }
}

bool settings_save(const settings_t *s)
{
    nvs_handle_t h;
    if (nvs_open(NS, NVS_READWRITE, &h) != ESP_OK) {
        return false;
    }
    bool ok = nvs_set_str(h, "ssid", s->ssid) == ESP_OK && nvs_set_str(h, "pass", s->password) == ESP_OK &&
              nvs_set_str(h, "server", s->server) == ESP_OK && nvs_set_str(h, "room", s->room) == ESP_OK &&
              nvs_set_str(h, "token", s->token) == ESP_OK &&
              nvs_set_u8(h, "wifi_ok", 0) == ESP_OK && nvs_commit(h) == ESP_OK;
    nvs_close(h);
    return ok;
}

bool settings_complete(const settings_t *s)
{
    return s->ssid[0] && s->server[0];
}

const char *settings_board_id(void)
{
    static char id[18];
    if (!id[0]) {
        uint8_t mac[6] = {0};
        esp_read_mac(mac, ESP_MAC_WIFI_STA);
        snprintf(id, sizeof(id), "%02x:%02x:%02x:%02x:%02x:%02x", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
    }
    return id;
}

bool settings_flag(const char *key)
{
    nvs_handle_t h;
    uint8_t v = 0;
    if (nvs_open(NS, NVS_READONLY, &h) == ESP_OK) {
        nvs_get_u8(h, key, &v);
        nvs_close(h);
    }
    return v != 0;
}

void settings_set_flag(const char *key, bool on)
{
    nvs_handle_t h;
    if (nvs_open(NS, NVS_READWRITE, &h) == ESP_OK) {
        nvs_set_u8(h, key, on ? 1 : 0);
        nvs_commit(h);
        nvs_close(h);
    }
}
