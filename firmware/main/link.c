#include "link.h"

#include <stdio.h>
#include <string.h>
#include "cJSON.h"
#include "esp_app_desc.h"
#include "esp_crt_bundle.h"
#include "esp_log.h"
#include "esp_websocket_client.h"
#include "freertos/FreeRTOS.h"

static const char *TAG = "link";

#define TEXT_MAX 1024

static esp_websocket_client_handle_t s_ws;
static link_text_cb_t s_on_text;
static link_pcm_cb_t s_on_pcm;
static link_state_cb_t s_on_state;
static volatile bool s_connected;
static char s_hello[384];
static char s_text[TEXT_MAX];
static size_t s_text_len;

static void on_event(void *arg, esp_event_base_t base, int32_t id, void *event_data)
{
    esp_websocket_event_data_t *ev = event_data;
    switch (id) {
    case WEBSOCKET_EVENT_CONNECTED:
        ESP_LOGI(TAG, "mit dem Server verbunden");
        // hello muss sofort kommen, sonst trennt der Server nach 5 s
        esp_websocket_client_send_text(s_ws, s_hello, strlen(s_hello), pdMS_TO_TICKS(1000));
        s_connected = true;
        if (s_on_state) {
            s_on_state(true);
        }
        break;
    case WEBSOCKET_EVENT_DISCONNECTED:
    case WEBSOCKET_EVENT_CLOSED:
    case WEBSOCKET_EVENT_ERROR:
        if (s_connected) {
            ESP_LOGW(TAG, "Verbindung zum Server weg");
        }
        s_connected = false;
        s_text_len = 0;
        if (s_on_state) {
            s_on_state(false);
        }
        break;
    case WEBSOCKET_EVENT_DATA:
        if (ev->op_code == 0x2 || (ev->op_code == 0x0 && s_text_len == 0)) {
            // Binär (auch Fortsetzungsstücke): direkt in den Wiedergabepuffer
            if (s_on_pcm && ev->data_len > 0) {
                s_on_pcm((const uint8_t *)ev->data_ptr, ev->data_len);
            }
        } else if (ev->op_code == 0x1 || ev->op_code == 0x0) {
            // Text, evtl. in Stücken: sammeln, bis die Nachricht komplett ist
            if (ev->payload_offset == 0) {
                s_text_len = 0;
            }
            if (s_text_len + ev->data_len < TEXT_MAX) {
                memcpy(s_text + s_text_len, ev->data_ptr, ev->data_len);
                s_text_len += ev->data_len;
            }
            if (ev->payload_offset + ev->data_len >= ev->payload_len) {
                s_text[s_text_len] = 0;
                if (s_on_text) {
                    s_on_text(s_text, s_text_len);
                }
                s_text_len = 0;
            }
        }
        break;
    default:
        break;
    }
}

void link_start(const settings_t *s, const char *wake_name, link_text_cb_t on_text, link_pcm_cb_t on_pcm,
                link_state_cb_t on_state)
{
    s_on_text = on_text;
    s_on_pcm = on_pcm;
    s_on_state = on_state;

    cJSON *h = cJSON_CreateObject();
    cJSON_AddStringToObject(h, "type", "hello");
    cJSON_AddStringToObject(h, "id", settings_board_id());
    if (s->room[0]) {
        cJSON_AddStringToObject(h, "name", s->room);
    }
    cJSON_AddStringToObject(h, "version", esp_app_get_description()->version);
    cJSON_AddStringToObject(h, "wake", wake_name);
    if (s->token[0]) {
        cJSON_AddStringToObject(h, "token", s->token);
    }
    cJSON_PrintPreallocated(h, s_hello, sizeof(s_hello), false);
    cJSON_Delete(h);

    // "192.168.178.10" → ws://192.168.178.10:8080/board, "host:1234" → ws://host:1234/board,
    // "wss://speaker.example.com/board" bleibt so, "https://speaker.example.com" → wss://speaker.example.com/board
    static char uri[160];
    const char *srv = s->server;
    if (strncmp(srv, "ws://", 5) == 0 || strncmp(srv, "wss://", 6) == 0) {
        snprintf(uri, sizeof(uri), "%s", srv);
    } else if (strncmp(srv, "https://", 8) == 0 || strncmp(srv, "http://", 7) == 0) {
        bool tls = srv[4] == 's';
        const char *host = srv + (tls ? 8 : 7);
        size_t n = strlen(host);
        while (n > 0 && host[n - 1] == '/') {
            n--;
        }
        bool has_path = memchr(host, '/', n) != NULL;
        snprintf(uri, sizeof(uri), "%s://%.*s%s", tls ? "wss" : "ws", (int)n, host, has_path ? "" : "/board");
    } else if (strchr(srv, ':')) {
        snprintf(uri, sizeof(uri), "ws://%s/board", srv);
    } else {
        snprintf(uri, sizeof(uri), "ws://%s:8080/board", srv);
    }
    ESP_LOGI(TAG, "Server: %s", uri);

    esp_websocket_client_config_t cfg = {
        .uri = uri,
        .buffer_size = 2048,
        .task_stack = 6144,
        .task_prio = 8,
        .reconnect_timeout_ms = 2000,
        .network_timeout_ms = 5000,
        .ping_interval_sec = 10,
        .pingpong_timeout_sec = 25,
        .crt_bundle_attach = esp_crt_bundle_attach, // für wss:// (z. B. über Cloudflare)
    };
    s_ws = esp_websocket_client_init(&cfg);
    esp_websocket_register_events(s_ws, WEBSOCKET_EVENT_ANY, on_event, NULL);
    esp_websocket_client_start(s_ws);
}

bool link_connected(void)
{
    return s_connected && esp_websocket_client_is_connected(s_ws);
}

void link_send_json(const char *json)
{
    if (link_connected()) {
        esp_websocket_client_send_text(s_ws, json, strlen(json), pdMS_TO_TICKS(500));
    }
}

void link_send_pcm(const int16_t *pcm, size_t samples)
{
    if (link_connected()) {
        // kurzer Timeout: lieber einen Block verlieren als die Mikrofon-Kette aufhalten
        esp_websocket_client_send_bin(s_ws, (const char *)pcm, samples * sizeof(int16_t), pdMS_TO_TICKS(50));
    }
}
