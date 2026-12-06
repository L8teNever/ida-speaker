#include "usbcfg.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "cJSON.h"
#include "driver/usb_serial_jtag.h"
#include "driver/usb_serial_jtag_vfs.h"
#include "esp_app_desc.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_netif.h"
#include "esp_system.h"
#include "esp_wifi.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "audio_in.h"
#include "link.h"
#include "net.h"
#include "settings.h"

static const char *TAG = "usbcfg";

#define LINE_MAX_LEN 600

// Eine Antwortzeile. printf ist pro Aufruf gesperrt, die Zeile mischt sich also nicht mit Logs.
static void reply(cJSON *o)
{
    char *txt = cJSON_PrintUnformatted(o);
    if (txt) {
        printf("\nIDA:%s\n", txt);
        fflush(stdout);
        cJSON_free(txt);
    }
}

static bool s_ready; // Treiber installiert

void usbcfg_event(const char *json)
{
    if (!s_ready || !json) {
        return;
    }
    char buf[400];
    int n = snprintf(buf, sizeof(buf), "\nIDA:%s\n", json);
    if (n > 0 && n < (int)sizeof(buf)) {
        usb_serial_jtag_write_bytes(buf, n, 0); // nicht warten: ohne Host läuft der Puffer voll
    }
}

static void reply_simple(const char *type, bool ok, const char *error)
{
    cJSON *o = cJSON_CreateObject();
    cJSON_AddStringToObject(o, "type", type);
    cJSON_AddBoolToObject(o, "ok", ok);
    if (error) {
        cJSON_AddStringToObject(o, "error", error);
    }
    reply(o);
    cJSON_Delete(o);
}

static void cmd_get(void)
{
    settings_t s;
    settings_load(&s);
    cJSON *o = cJSON_CreateObject();
    cJSON_AddStringToObject(o, "type", "info");
    cJSON_AddStringToObject(o, "id", settings_board_id());
    cJSON_AddStringToObject(o, "fw", esp_app_get_description()->version);
    cJSON_AddStringToObject(o, "ssid", s.ssid);
    cJSON_AddBoolToObject(o, "has_pass", s.password[0] != 0);
    cJSON_AddStringToObject(o, "server", s.server);
    cJSON_AddBoolToObject(o, "has_token", s.token[0] != 0);
    cJSON_AddStringToObject(o, "room", s.room);
    cJSON_AddBoolToObject(o, "complete", settings_complete(&s));
    bool wifi = net_connected();
    cJSON_AddBoolToObject(o, "wifi", wifi);
    if (wifi) {
        esp_netif_ip_info_t ip;
        esp_netif_t *n = esp_netif_get_handle_from_ifkey("WIFI_STA_DEF");
        if (n && esp_netif_get_ip_info(n, &ip) == ESP_OK) {
            char buf[16];
            snprintf(buf, sizeof(buf), IPSTR, IP2STR(&ip.ip));
            cJSON_AddStringToObject(o, "ip", buf);
        }
    }
    cJSON_AddBoolToObject(o, "server_ok", link_connected());
    cJSON_AddBoolToObject(o, "mic", audio_in_running());
    static const char *const NET[] = {"ok", "verbindet", "nicht gefunden", "Passwort falsch"};
    static const char *const LINK[] = {"ok", "verbindet", "nicht erreichbar", "lässt nicht rein", "Speicher voll"};
    cJSON_AddStringToObject(o, "wifi_state", NET[net_problem()]);
    cJSON_AddStringToObject(o, "server_state", LINK[link_problem()]);
    cJSON_AddStringToObject(o, "server_error", link_error());
    cJSON_AddNumberToObject(o, "ram", heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT));
    cJSON_AddNumberToObject(o, "ram_block", heap_caps_get_largest_free_block(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT));
    cJSON_AddNumberToObject(o, "ram_min", heap_caps_get_minimum_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT));
    reply(o);
    cJSON_Delete(o);
}

static void cmd_scan(void)
{
    wifi_mode_t mode;
    if (esp_wifi_get_mode(&mode) != ESP_OK || mode == WIFI_MODE_AP || mode == WIFI_MODE_NULL) {
        reply_simple("scan", false, "WLAN noch nicht bereit");
        return;
    }
    wifi_scan_config_t sc = {0};
    // Ohne WLAN versucht das Board ständig zu verbinden, dabei lehnt der Chip die Suche ab: kurz anhalten
    esp_err_t err = esp_wifi_scan_start(&sc, true);
    for (int i = 0; err == ESP_ERR_WIFI_STATE && i < 3; i++) {
        net_pause(true);
        vTaskDelay(pdMS_TO_TICKS(1500));
        err = esp_wifi_scan_start(&sc, true);
    }
    uint16_t n = 20;
    wifi_ap_record_t *recs = err == ESP_OK ? calloc(n, sizeof(wifi_ap_record_t)) : NULL;
    bool got = recs && esp_wifi_scan_get_ap_records(&n, recs) == ESP_OK;
    net_pause(false);
    if (!got) {
        free(recs);
        reply_simple("scan", false, err == ESP_OK ? "Suche fehlgeschlagen" : "Suche gerade nicht möglich");
        return;
    }
    cJSON *o = cJSON_CreateObject();
    cJSON_AddStringToObject(o, "type", "scan");
    cJSON_AddBoolToObject(o, "ok", true);
    cJSON *nets = cJSON_AddArrayToObject(o, "nets");
    for (int i = 0; i < n; i++) {
        if (!recs[i].ssid[0]) {
            continue;
        }
        cJSON *e = cJSON_CreateObject();
        cJSON_AddStringToObject(e, "ssid", (const char *)recs[i].ssid);
        cJSON_AddNumberToObject(e, "rssi", recs[i].rssi);
        cJSON_AddItemToArray(nets, e);
    }
    free(recs);
    reply(o);
    cJSON_Delete(o);
}

static void copy_field(cJSON *m, const char *key, char *out, size_t len)
{
    const char *v = cJSON_GetStringValue(cJSON_GetObjectItem(m, key));
    if (v) {
        snprintf(out, len, "%s", v);
    }
}

static void cmd_set(cJSON *m)
{
    settings_t s;
    settings_load(&s);
    char pass[sizeof(s.password)] = "";
    char token[sizeof(s.token)] = "";
    copy_field(m, "ssid", s.ssid, sizeof(s.ssid));
    copy_field(m, "pass", pass, sizeof(pass));
    copy_field(m, "server", s.server, sizeof(s.server));
    copy_field(m, "room", s.room, sizeof(s.room));
    copy_field(m, "token", token, sizeof(token));
    if (pass[0]) {
        snprintf(s.password, sizeof(s.password), "%s", pass);
    }
    if (cJSON_IsTrue(cJSON_GetObjectItem(m, "open"))) {
        s.password[0] = 0; // offenes WLAN ohne Passwort
    }
    if (token[0]) {
        snprintf(s.token, sizeof(s.token), "%s", token);
    }
    if (!settings_complete(&s)) {
        reply_simple("set", false, "WLAN und Server müssen ausgefüllt sein");
        return;
    }
    if (!settings_save(&s)) {
        reply_simple("set", false, "Speichern fehlgeschlagen");
        return;
    }
    settings_set_flag("setup", false);
    reply_simple("set", true, NULL);
    ESP_LOGW(TAG, "Neue Einstellungen per USB, starte neu");
    vTaskDelay(pdMS_TO_TICKS(800));
    esp_restart();
}

static void handle_line(char *line)
{
    char *start = strchr(line, '{');
    if (!start) {
        return;
    }
    cJSON *m = cJSON_Parse(start);
    if (!m) {
        reply_simple("error", false, "kein gültiges JSON");
        return;
    }
    const char *cmd = cJSON_GetStringValue(cJSON_GetObjectItem(m, "cmd"));
    if (!cmd) {
        reply_simple("error", false, "cmd fehlt");
    } else if (strcmp(cmd, "get") == 0) {
        cmd_get();
    } else if (strcmp(cmd, "scan") == 0) {
        cmd_scan();
    } else if (strcmp(cmd, "set") == 0) {
        cmd_set(m);
    } else if (strcmp(cmd, "reboot") == 0) {
        reply_simple("reboot", true, NULL);
        vTaskDelay(pdMS_TO_TICKS(300));
        esp_restart();
    } else {
        reply_simple("error", false, "unbekannter Befehl");
    }
    cJSON_Delete(m);
}

static void usbcfg_task(void *arg)
{
    static char line[LINE_MAX_LEN];
    size_t len = 0;
    bool overflow = false;
    reply_simple("ready", true, NULL);
    for (;;) {
        uint8_t buf[64];
        int n = usb_serial_jtag_read_bytes(buf, sizeof(buf), portMAX_DELAY);
        for (int i = 0; i < n; i++) {
            char c = (char)buf[i];
            if (c == '\n' || c == '\r') {
                if (len > 0 && !overflow) {
                    line[len] = 0;
                    handle_line(line);
                }
                len = 0;
                overflow = false;
            } else if (len < sizeof(line) - 1) {
                line[len++] = c;
            } else {
                overflow = true;
            }
        }
    }
}

void usbcfg_start(void)
{
    usb_serial_jtag_driver_config_t cfg = {.rx_buffer_size = 1024, .tx_buffer_size = 2048};
    if (usb_serial_jtag_driver_install(&cfg) != ESP_OK) {
        ESP_LOGE(TAG, "USB-Treiber fehlt, Einstellungen nur über den Hotspot");
        return;
    }
    // Logs und Antworten laufen dann über den Treiber (gepuffert, blockiert nicht ohne Host)
    usb_serial_jtag_vfs_use_driver();
    s_ready = true;
    xTaskCreate(usbcfg_task, "usbcfg", 6144, NULL, 3, NULL);
}
