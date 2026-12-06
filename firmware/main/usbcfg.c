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
#include "linkusb.h"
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
    cJSON_AddBoolToObject(o, "via_pi", settings_flag("via_pi"));
    cJSON_AddStringToObject(o, "transport", lu_active() ? "usb" : "wlan");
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
    cJSON *vp = cJSON_GetObjectItem(m, "via_pi");
    bool via_pi = cJSON_IsBool(vp) ? cJSON_IsTrue(vp) : settings_flag("via_pi");
    // Ton über den Pi braucht kein WLAN und keinen Server auf dem Board (das macht der Pi)
    if (!via_pi && !settings_complete(&s)) {
        reply_simple("set", false, "WLAN und Server müssen ausgefüllt sein");
        return;
    }
    settings_t old;
    settings_load(&old);
    bool wifi_same = strcmp(old.ssid, s.ssid) == 0 && strcmp(old.password, s.password) == 0;
    bool wifi_ok = settings_flag("wifi_ok");
    if (!settings_save(&s)) {
        reply_simple("set", false, "Speichern fehlgeschlagen");
        return;
    }
    if (wifi_same && wifi_ok) {
        settings_set_flag("wifi_ok", true); // WLAN unverändert: es hat schon geklappt (sonst droht das Setup)
    }
    settings_set_flag("via_pi", via_pi);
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

// Empfang: Rahmen vom Pi (linkusb.h) und Textzeilen (Befehle) auf derselben Leitung. Erst nach Rahmen suchen,
// denn PCM enthält jedes Byte (auch Zeilenenden). Kaputter Rahmen: nur das erste Magic-Byte verwerfen, neu suchen.
static char s_line[LINE_MAX_LEN];
static size_t s_line_len;
static bool s_line_overflow;
static uint8_t s_frame[LU_MAX + 6];
static size_t s_frame_len; // gesammelte Bytes des laufenden Rahmens (ab Magic), 0 = keiner

static void text_byte(uint8_t b)
{
    char c = (char)b;
    if (c == '\n' || c == '\r') {
        if (s_line_len > 0 && !s_line_overflow) {
            s_line[s_line_len] = 0;
            handle_line(s_line);
        }
        s_line_len = 0;
        s_line_overflow = false;
    } else if (s_line_len < sizeof(s_line) - 1) {
        s_line[s_line_len++] = c;
    } else {
        s_line_overflow = true;
    }
}

// Prüft den gesammelten Anfang (beginnt mit Magic): 0 = es fehlen noch Bytes, >0 = Länge des fertigen Rahmens,
// -1 = kein gültiger Rahmen
static int frame_check(void)
{
    if (s_frame_len >= 2 && s_frame[1] != LU_MAGIC1) {
        return -1;
    }
    if (s_frame_len < 5) {
        return 0;
    }
    size_t len = s_frame[3] | (size_t)s_frame[4] << 8;
    if (len > LU_MAX) {
        return -1;
    }
    if (s_frame_len < len + 6) {
        return 0;
    }
    return lu_crc8(s_frame + 2, len + 3, 0) == s_frame[5 + len] ? (int)(len + 6) : -1;
}

// Alles vor dem nächsten Magic-Byte ist Text; den Rest nach vorn schieben
static void frame_drop(size_t n)
{
    size_t i = n;
    while (i < s_frame_len && s_frame[i] != LU_MAGIC0) {
        text_byte(s_frame[i++]);
    }
    memmove(s_frame, s_frame + i, s_frame_len - i);
    s_frame_len -= i;
}

static void rx_byte(uint8_t b)
{
    if (s_frame_len == 0 && b != LU_MAGIC0) {
        text_byte(b);
        return;
    }
    s_frame[s_frame_len++] = b;
    while (s_frame_len > 0) {
        int r = frame_check();
        if (r == 0) {
            return;
        }
        if (r > 0) {
            lu_on_frame(s_frame[2], s_frame + 5, (size_t)r - 6);
            frame_drop((size_t)r);
        } else {
            text_byte(s_frame[0]); // nur das erste Byte verwerfen (als Text), dahinter neu suchen
            frame_drop(1);
        }
    }
}

static void usbcfg_task(void *arg)
{
    reply_simple("ready", true, NULL);
    static uint8_t buf[512];
    for (;;) {
        int n = usb_serial_jtag_read_bytes(buf, sizeof(buf), portMAX_DELAY);
        for (int i = 0; i < n; i++) {
            rx_byte(buf[i]);
        }
    }
}

void usbcfg_start(void)
{
    lu_init();
    // Ton über den Pi: größere Puffer (Mikrofon und Wiedergabe je 32 KB/s), der Lese-Task vor dem Mikrofon
    bool pi = lu_active();
    usb_serial_jtag_driver_config_t cfg = {.rx_buffer_size = pi ? 8192 : 1024, .tx_buffer_size = pi ? 8192 : 2048};
    if (usb_serial_jtag_driver_install(&cfg) != ESP_OK) {
        ESP_LOGE(TAG, "USB-Treiber fehlt, Einstellungen nur über den Hotspot");
        return;
    }
    // Logs und Antworten laufen dann über den Treiber (gepuffert, blockiert nicht ohne Host)
    usb_serial_jtag_vfs_use_driver();
    s_ready = true;
    xTaskCreate(usbcfg_task, "usbcfg", 6144, NULL, pi ? 7 : 3, NULL);
}
