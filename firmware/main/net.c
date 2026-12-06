#include "net.h"

#include <ctype.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "esp_event.h"
#include "esp_http_server.h"
#include "esp_log.h"
#include "esp_mac.h"
#include "esp_netif.h"
#include "esp_system.h"
#include "esp_wifi.h"
#include "freertos/FreeRTOS.h"
#include "freertos/event_groups.h"
#include "freertos/task.h"
#include "lwip/sockets.h"

static const char *TAG = "net";

#define BIT_CONNECTED BIT0
#define SETUP_TIMEOUT_MS (10 * 60 * 1000)

static EventGroupHandle_t s_events;
static bool s_wifi_started;
static volatile uint8_t s_reason; // Grund der letzten WLAN-Trennung (0 = verbunden / noch keiner)
static volatile bool s_paused;    // WLAN-Suche läuft: nicht neu verbinden (sonst lehnt der Chip die Suche ab)

static void on_wifi(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    if (base == WIFI_EVENT && id == WIFI_EVENT_STA_START) {
        esp_wifi_connect();
    } else if (base == WIFI_EVENT && id == WIFI_EVENT_STA_DISCONNECTED) {
        xEventGroupClearBits(s_events, BIT_CONNECTED);
        const wifi_event_sta_disconnected_t *d = data;
        s_reason = d ? d->reason : 0;
        ESP_LOGW(TAG, "WLAN getrennt, Grund %d", s_reason);
        // Immer weiter versuchen: Router-Neustart o. Ä. soll das Board nicht ins Setup werfen
        vTaskDelay(pdMS_TO_TICKS(1000));
        if (!s_paused) {
            esp_wifi_connect();
        }
    } else if (base == IP_EVENT && id == IP_EVENT_STA_GOT_IP) {
        ip_event_got_ip_t *ev = data;
        ESP_LOGI(TAG, "WLAN verbunden, IP " IPSTR, IP2STR(&ev->ip_info.ip));
        s_reason = 0;
        xEventGroupSetBits(s_events, BIT_CONNECTED);
    }
}

net_problem_t net_problem(void)
{
    if (net_connected()) {
        return NET_OK;
    }
    switch (s_reason) {
    case WIFI_REASON_NO_AP_FOUND:
    case WIFI_REASON_NO_AP_FOUND_W_COMPATIBLE_SECURITY:
    case WIFI_REASON_NO_AP_FOUND_IN_AUTHMODE_THRESHOLD:
    case WIFI_REASON_NO_AP_FOUND_IN_RSSI_THRESHOLD:
        return NET_NO_AP;
    case WIFI_REASON_AUTH_FAIL:
    case WIFI_REASON_4WAY_HANDSHAKE_TIMEOUT:
    case WIFI_REASON_HANDSHAKE_TIMEOUT:
    case WIFI_REASON_MIC_FAILURE:
        return NET_AUTH;
    default:
        return NET_CONNECTING;
    }
}

static void wifi_base_init(void)
{
    if (s_wifi_started) {
        return;
    }
    s_events = xEventGroupCreate();
    ESP_ERROR_CHECK(esp_netif_init());
    ESP_ERROR_CHECK(esp_event_loop_create_default());
    wifi_init_config_t cfg = WIFI_INIT_CONFIG_DEFAULT();
    ESP_ERROR_CHECK(esp_wifi_init(&cfg));
    s_wifi_started = true;
}

bool net_connect(const settings_t *s, int timeout_ms)
{
    wifi_base_init();
    esp_netif_create_default_wifi_sta();
    ESP_ERROR_CHECK(esp_event_handler_register(WIFI_EVENT, ESP_EVENT_ANY_ID, on_wifi, NULL));
    ESP_ERROR_CHECK(esp_event_handler_register(IP_EVENT, IP_EVENT_STA_GOT_IP, on_wifi, NULL));

    wifi_config_t wc = {0};
    // SSID (32) und Passwort (64) dürfen das Feld ganz füllen, ohne Null-Byte
    memcpy(wc.sta.ssid, s->ssid, strnlen(s->ssid, sizeof(wc.sta.ssid)));
    memcpy(wc.sta.password, s->password, strnlen(s->password, sizeof(wc.sta.password)));
    wc.sta.threshold.authmode = s->password[0] ? WIFI_AUTH_WPA_PSK : WIFI_AUTH_OPEN;
    wc.sta.pmf_cfg.capable = true;
    // Alle Kanäle absuchen und den stärksten Zugangspunkt nehmen (Repeater/Mesh), nicht den ersten gefundenen
    wc.sta.scan_method = WIFI_ALL_CHANNEL_SCAN;
    wc.sta.sort_method = WIFI_CONNECT_AP_BY_SIGNAL;
    ESP_ERROR_CHECK(esp_wifi_set_mode(WIFI_MODE_STA));
    ESP_ERROR_CHECK(esp_wifi_set_config(WIFI_IF_STA, &wc));
    ESP_ERROR_CHECK(esp_wifi_start());
    // Kein Stromsparen: sonst kommen Audio-Pakete in Schüben und der Puffer läuft leer
    esp_wifi_set_ps(WIFI_PS_NONE);

    EventBits_t bits = xEventGroupWaitBits(s_events, BIT_CONNECTED, pdFALSE, pdTRUE, pdMS_TO_TICKS(timeout_ms));
    return bits & BIT_CONNECTED;
}

bool net_connected(void)
{
    return s_events && (xEventGroupGetBits(s_events) & BIT_CONNECTED);
}

void net_pause(bool on)
{
    s_paused = on;
    if (on) {
        if (!net_connected()) {
            esp_wifi_disconnect(); // laufenden Verbindungsversuch abbrechen
        }
    } else if (!net_connected()) {
        esp_wifi_connect();
    }
}

void net_kick(void)
{
    if (s_paused || !s_wifi_started) {
        return;
    }
    ESP_LOGW(TAG, "WLAN hängt, neu anstoßen");
    esp_wifi_disconnect(); // löst DISCONNECTED aus, der Handler verbindet wieder
    esp_wifi_connect();
}

int net_rssi(void)
{
    // Im Pi-Betrieb ist das WLAN nie gestartet: esp_wifi_sta_get_rssi greift dann auf einen Null-Zeiger zu (Absturz)
    if (!s_wifi_started) {
        return 0;
    }
    int rssi = 0;
    return esp_wifi_sta_get_rssi(&rssi) == ESP_OK ? rssi : 0;
}

// ---------------------------------------------------------------------------------------------
// Setup-Hotspot

static settings_t s_form;
static char s_scan_options[1536];

static void html_escape(const char *in, char *out, size_t len)
{
    size_t o = 0;
    for (; *in && o + 7 < len; in++) {
        const char *rep = NULL;
        switch (*in) {
        case '&': rep = "&amp;"; break;
        case '<': rep = "&lt;"; break;
        case '>': rep = "&gt;"; break;
        case '"': rep = "&quot;"; break;
        default: break;
        }
        if (rep) {
            o += snprintf(out + o, len - o, "%s", rep);
        } else {
            out[o++] = *in;
        }
    }
    out[o] = 0;
}

static void scan_networks(void)
{
    wifi_scan_config_t sc = {0};
    s_scan_options[0] = 0;
    if (esp_wifi_scan_start(&sc, true) != ESP_OK) {
        return;
    }
    uint16_t n = 20;
    wifi_ap_record_t recs[20];
    if (esp_wifi_scan_get_ap_records(&n, recs) != ESP_OK) {
        return;
    }
    size_t o = 0;
    for (int i = 0; i < n; i++) {
        char esc[100];
        html_escape((const char *)recs[i].ssid, esc, sizeof(esc));
        if (!esc[0]) {
            continue;
        }
        int w = snprintf(s_scan_options + o, sizeof(s_scan_options) - o, "<option value=\"%s\">", esc);
        if (w < 0 || o + w >= sizeof(s_scan_options)) {
            break;
        }
        o += w;
    }
}

static esp_err_t page_get(httpd_req_t *req)
{
    char ssid[100], server[200], room[70];
    html_escape(s_form.ssid, ssid, sizeof(ssid));
    html_escape(s_form.server, server, sizeof(server));
    html_escape(s_form.room, room, sizeof(room));
    httpd_resp_set_type(req, "text/html; charset=utf-8");
    httpd_resp_sendstr_chunk(req,
        "<!doctype html><html lang=de><meta name=viewport content='width=device-width,initial-scale=1'>"
        "<title>IDA Board</title><style>body{font-family:sans-serif;max-width:420px;margin:24px auto;padding:0 16px;"
        "background:#111;color:#eee}input,button{width:100%;padding:10px;margin:4px 0 14px;box-sizing:border-box;"
        "border-radius:8px;border:1px solid #444;background:#222;color:#eee;font-size:16px}button{background:#4a7;"
        "border:0;font-weight:bold}small{color:#999}</style><h2>IDA Board einrichten</h2><form method=post action=/save>");
    char buf[900];
    snprintf(buf, sizeof(buf),
             "<label>WLAN</label><input name=ssid list=nets value=\"%s\" required><datalist id=nets>", ssid);
    httpd_resp_sendstr_chunk(req, buf);
    httpd_resp_sendstr_chunk(req, s_scan_options);
    snprintf(buf, sizeof(buf),
             "</datalist><label>WLAN-Passwort</label><input name=pass type=password placeholder='leer lassen = unverändert'>"
             "<label>Server</label><input name=server value=\"%s\" placeholder='192.168.178.10 oder wss://…' required>"
             "<label>Raum</label><input name=room value=\"%s\" placeholder='Küche'>"
             "<label>Schlüssel</label><input name=token type=password placeholder='nur nötig übers Internet; leer = unverändert'>"
             "<small>Der Raumname gilt nur für ein neues Board. Später änderst du ihn auf der Server-Website.</small>",
             server, room);
    httpd_resp_sendstr_chunk(req, buf);
    snprintf(buf, sizeof(buf), "<p><small>Board-Kennung: %s</small></p><button>Speichern und neu starten</button></form>",
             settings_board_id());
    httpd_resp_sendstr_chunk(req, buf);
    return httpd_resp_sendstr_chunk(req, NULL);
}

static void url_decode(char *s)
{
    char *o = s;
    for (; *s; s++) {
        if (*s == '+') {
            *o++ = ' ';
        } else if (*s == '%' && isxdigit((unsigned char)s[1]) && isxdigit((unsigned char)s[2])) {
            char hex[3] = {s[1], s[2], 0};
            *o++ = (char)strtol(hex, NULL, 16);
            s += 2;
        } else {
            *o++ = *s;
        }
    }
    *o = 0;
}

static void form_field(const char *body, const char *key, char *out, size_t len)
{
    char tmp[200];
    if (httpd_query_key_value(body, key, tmp, sizeof(tmp)) == ESP_OK) {
        url_decode(tmp);
        snprintf(out, len, "%s", tmp);
    }
}

static void restart_later(void *arg)
{
    vTaskDelay(pdMS_TO_TICKS(1500));
    esp_restart();
}

static esp_err_t page_save(httpd_req_t *req)
{
    char body[1200];
    int len = req->content_len < (int)sizeof(body) - 1 ? req->content_len : (int)sizeof(body) - 1;
    int got = 0;
    while (got < len) {
        int r = httpd_req_recv(req, body + got, len - got);
        if (r <= 0) {
            return ESP_FAIL;
        }
        got += r;
    }
    body[got] = 0;

    settings_t s = s_form;
    char pass[65] = "";
    char token[65] = "";
    form_field(body, "ssid", s.ssid, sizeof(s.ssid));
    form_field(body, "pass", pass, sizeof(pass));
    form_field(body, "server", s.server, sizeof(s.server));
    form_field(body, "room", s.room, sizeof(s.room));
    form_field(body, "token", token, sizeof(token));
    if (token[0]) {
        snprintf(s.token, sizeof(s.token), "%s", token);
    }
    if (pass[0]) {
        snprintf(s.password, sizeof(s.password), "%s", pass);
    }
    bool ok = settings_complete(&s) && settings_save(&s);
    httpd_resp_set_type(req, "text/html; charset=utf-8");
    httpd_resp_sendstr(req, ok ? "<meta name=viewport content='width=device-width'><body style='font-family:sans-serif'>"
                                 "<h2>Gespeichert.</h2>Das Board startet neu und verbindet sich mit deinem WLAN."
                               : "<h2>Fehler</h2>WLAN und Server müssen ausgefüllt sein. <a href=/>Zurück</a>");
    if (ok) {
        xTaskCreate(restart_later, "restart", 2048, NULL, 5, NULL);
    }
    return ESP_OK;
}

// Jede andere Adresse auf die Einstellungsseite umleiten (Handys öffnen sie dann von selbst)
static esp_err_t page_redirect(httpd_req_t *req, httpd_err_code_t err)
{
    httpd_resp_set_status(req, "302 Found");
    httpd_resp_set_hdr(req, "Location", "http://192.168.4.1/");
    return httpd_resp_send(req, NULL, 0);
}

// Mini-DNS: beantwortet jede Anfrage mit 192.168.4.1 (Captive Portal)
static void dns_task(void *arg)
{
    int sock = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_port = htons(53), .sin_addr.s_addr = htonl(INADDR_ANY)};
    if (sock < 0 || bind(sock, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
        vTaskDelete(NULL);
        return;
    }
    uint8_t buf[512];
    for (;;) {
        struct sockaddr_in from;
        socklen_t fl = sizeof(from);
        int n = recvfrom(sock, buf, sizeof(buf) - 16, 0, (struct sockaddr *)&from, &fl);
        if (n < 12) {
            continue;
        }
        buf[2] = 0x81; // Antwort, rekursiv gewünscht
        buf[3] = 0x80;
        buf[6] = 0;    // eine Antwort
        buf[7] = 1;
        buf[8] = buf[9] = buf[10] = buf[11] = 0;
        // Frage überspringen
        int p = 12;
        while (p < n && buf[p]) {
            p += buf[p] + 1;
        }
        p += 5; // Null-Byte + Typ + Klasse
        if (p > n) {
            continue;
        }
        const uint8_t answer[] = {0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 168, 4, 1};
        memcpy(buf + p, answer, sizeof(answer));
        sendto(sock, buf, p + sizeof(answer), 0, (struct sockaddr *)&from, fl);
    }
}

void net_setup_portal(const settings_t *current)
{
    s_form = *current;
    wifi_base_init();
    esp_netif_create_default_wifi_ap();
    esp_netif_create_default_wifi_sta(); // für die WLAN-Suche
    uint8_t mac[6];
    esp_read_mac(mac, ESP_MAC_WIFI_STA);
    wifi_config_t ap = {0};
    int n = snprintf((char *)ap.ap.ssid, sizeof(ap.ap.ssid), "IDA-Board-%02X%02X", mac[4], mac[5]);
    ap.ap.ssid_len = n;
    ap.ap.channel = 1;
    ap.ap.max_connection = 4;
    ap.ap.authmode = WIFI_AUTH_OPEN;
    ESP_ERROR_CHECK(esp_wifi_set_mode(WIFI_MODE_APSTA));
    ESP_ERROR_CHECK(esp_wifi_set_config(WIFI_IF_AP, &ap));
    ESP_ERROR_CHECK(esp_wifi_start());
    ESP_LOGW(TAG, "Setup: verbinde dich mit dem WLAN \"%s\" und öffne http://192.168.4.1", ap.ap.ssid);
    scan_networks();

    httpd_handle_t srv = NULL;
    httpd_config_t cfg = HTTPD_DEFAULT_CONFIG();
    cfg.stack_size = 6144;
    if (httpd_start(&srv, &cfg) == ESP_OK) {
        httpd_uri_t get = {.uri = "/", .method = HTTP_GET, .handler = page_get};
        httpd_uri_t save = {.uri = "/save", .method = HTTP_POST, .handler = page_save};
        httpd_register_uri_handler(srv, &get);
        httpd_register_uri_handler(srv, &save);
        httpd_register_err_handler(srv, HTTPD_404_NOT_FOUND, page_redirect);
    }
    xTaskCreate(dns_task, "dns", 3072, NULL, 4, NULL);

    // Nach 10 Minuten neu starten: war nur der Router kurz weg, verbindet sich das Board dann wieder normal
    vTaskDelay(pdMS_TO_TICKS(SETUP_TIMEOUT_MS));
    esp_restart();
}
