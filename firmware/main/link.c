#include "link.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "cJSON.h"
#include "esp_app_desc.h"
#include "esp_crt_bundle.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_websocket_client.h"
#include "freertos/FreeRTOS.h"
#include "freertos/idf_additions.h"
#include "freertos/message_buffer.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "linkusb.h"

static const char *TAG = "link";

#define TEXT_MAX 1024
#define TX_MAX 1024            // größte Nachricht zum Server (1 Byte Art + Inhalt)
#define TX_BUFFER (64 * 1024)  // rund 2 s Mikrofon
#define TX_TIMEOUT_MS 8000

static esp_websocket_client_handle_t s_ws;
static link_text_cb_t s_on_text;
static link_pcm_cb_t s_on_pcm;
static link_state_cb_t s_on_state;
static volatile bool s_connected;
static char s_error[128];
static volatile link_problem_t s_problem = LINK_CONNECTING;
static char s_hello[384];
static char s_text[TEXT_MAX];
static size_t s_text_len;
static MessageBufferHandle_t s_tx;
static SemaphoreHandle_t s_tx_lock; // ein Message-Buffer verträgt nur einen Schreiber zur Zeit

static void on_event(void *arg, esp_event_base_t base, int32_t id, void *event_data)
{
    esp_websocket_event_data_t *ev = event_data;
    switch (id) {
    case WEBSOCKET_EVENT_CONNECTED:
        ESP_LOGI(TAG, "mit dem Server verbunden");
        // hello muss sofort kommen, sonst trennt der Server nach 5 s
        esp_websocket_client_send_text(s_ws, s_hello, strlen(s_hello), pdMS_TO_TICKS(1000));
        s_connected = true;
        s_error[0] = 0;
        s_problem = LINK_OK;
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
        if (id == WEBSOCKET_EVENT_ERROR && ev) {
            const esp_websocket_error_codes_t *e = &ev->error_handle;
            int http = e->esp_ws_handshake_status_code;
            s_problem = http >= 400 && http < 500 ? LINK_REJECTED : LINK_UNREACHABLE;
            snprintf(s_error, sizeof(s_error), "Typ %d, HTTP %d, TLS %s/-0x%x, Zertifikat 0x%x, errno %d", (int)e->error_type,
                     e->esp_ws_handshake_status_code, esp_err_to_name(e->esp_tls_last_esp_err),
                     (unsigned)abs(e->esp_tls_stack_err), (unsigned)e->esp_tls_cert_verify_flags,
                     e->esp_transport_sock_errno);
        }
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

// Nur dieser Task sendet. Der WebSocket-Client trennt die ganze Verbindung, wenn ein Senden in den Timeout läuft.
// Deshalb lang warten und so lange puffern, statt bei jedem WLAN-Hänger das Gespräch zu verlieren.
static void tx_task(void *arg)
{
    static char msg[TX_MAX];
    for (;;) {
        size_t n = xMessageBufferReceive(s_tx, msg, sizeof(msg), portMAX_DELAY);
        if (n < 2 || !link_connected()) {
            continue; // ohne Verbindung verwerfen
        }
        if (msg[0] == 't') {
            esp_websocket_client_send_text(s_ws, msg + 1, n - 1, pdMS_TO_TICKS(TX_TIMEOUT_MS));
        } else {
            esp_websocket_client_send_bin(s_ws, msg + 1, n - 1, pdMS_TO_TICKS(TX_TIMEOUT_MS));
        }
    }
}

// Wartet nie auf das Netz. Ist der Puffer voll, geht die Nachricht verloren.
static void tx_push(char kind, const void *data, size_t len)
{
    static char msg[TX_MAX];
    if (!link_connected() || len + 1 > sizeof(msg)) {
        return;
    }
    xSemaphoreTake(s_tx_lock, portMAX_DELAY);
    msg[0] = kind;
    memcpy(msg + 1, data, len);
    xMessageBufferSend(s_tx, msg, len + 1, 0);
    xSemaphoreGive(s_tx_lock);
}

static esp_websocket_client_config_t s_cfg;

// Client anlegen und starten. Fehlt internes RAM für seinen Task, wird er wieder abgebaut (sonst ginge kein zweiter Versuch).
static bool client_start(void)
{
    esp_websocket_client_handle_t ws = esp_websocket_client_init(&s_cfg);
    if (!ws) {
        snprintf(s_error, sizeof(s_error), "Verbindung lässt sich nicht anlegen (RAM %u/%u)",
                 (unsigned)heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT),
                 (unsigned)heap_caps_get_largest_free_block(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT));
        return false;
    }
    esp_websocket_register_events(ws, WEBSOCKET_EVENT_ANY, on_event, NULL);
    s_ws = ws;
    if (esp_websocket_client_start(ws) == ESP_OK) {
        return true;
    }
    s_problem = LINK_NO_MEMORY;
    snprintf(s_error, sizeof(s_error), "Verbindungs-Task startet nicht (internes RAM voll, %u/%u frei)",
             (unsigned)heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT),
             (unsigned)heap_caps_get_largest_free_block(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT));
    ESP_LOGE(TAG, "%s", s_error);
    s_ws = NULL;
    esp_websocket_client_destroy(ws);
    return false;
}

static void retry_task(void *arg)
{
    do {
        vTaskDelay(pdMS_TO_TICKS(3000));
    } while (!client_start());
    for (;;) { // Stack liegt im PSRAM und bleibt einfach liegen (Selbst-Löschen geht dort nicht überall)
        vTaskDelay(portMAX_DELAY);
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

    if (lu_active()) { // Ton über den Pi: kein WebSocket, der Pi verbindet
        lu_link_start(s_hello, on_text, on_pcm, on_state);
        return;
    }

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
        .network_timeout_ms = 10000, // TLS-Aufbau bei schwachem WLAN braucht oft länger als 5 s
        .ping_interval_sec = 10,
        .pingpong_timeout_sec = 25,
        .crt_bundle_attach = esp_crt_bundle_attach, // für wss:// (z. B. über Cloudflare)
    };
    s_tx_lock = xSemaphoreCreateMutex();
    s_tx = xMessageBufferCreateWithCaps(TX_BUFFER, MALLOC_CAP_SPIRAM);
    assert(s_tx_lock && s_tx);
    s_cfg = cfg;
    // Erst der Client: sein Stack und der TLS-Aufbau brauchen internes RAM, das neben Wake-Word und WLAN knapp ist.
    // Der Sende-Task kommt deshalb komplett ins PSRAM. Klappt der Start nicht, versucht es ein Task alle 3 s wieder.
    if (!client_start() &&
        xTaskCreatePinnedToCoreWithCaps(retry_task, "link_retry", 3072, NULL, 3, NULL, 1, MALLOC_CAP_SPIRAM) != pdPASS) {
        ESP_LOGE(TAG, "Wiederholungs-Task startet nicht");
    }
    if (xTaskCreatePinnedToCoreWithCaps(tx_task, "link_tx", 8192, NULL, 7, NULL, 0, MALLOC_CAP_SPIRAM) != pdPASS) {
        ESP_LOGE(TAG, "Sende-Task startet nicht");
    }
}

bool link_connected(void)
{
    if (lu_active()) {
        return lu_connected();
    }
    return s_ws && s_connected && esp_websocket_client_is_connected(s_ws);
}

link_problem_t link_problem(void)
{
    if (lu_active()) {
        return lu_problem();
    }
    return link_connected() ? LINK_OK : s_problem;
}

const char *link_error(void)
{
    if (lu_active()) {
        return lu_error();
    }
    return s_error;
}

void link_send_json(const char *json)
{
    if (lu_active()) {
        lu_send_json(json);
        return;
    }
    tx_push('t', json, strlen(json));
}

void link_send_pcm(const int16_t *pcm, size_t samples)
{
    if (lu_active()) {
        lu_send_pcm(pcm, samples);
        return;
    }
    tx_push('b', pcm, samples * sizeof(int16_t));
}
