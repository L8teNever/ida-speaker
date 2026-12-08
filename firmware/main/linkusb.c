#include "linkusb.h"
#include "board.h"

#include <stdio.h>
#include <string.h>
#include "cJSON.h"
#include "driver/usb_serial_jtag.h"
#include "esp_attr.h"
#include "esp_log.h"
#include "esp_system.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "settings.h"

static const char *TAG = "linkusb";

// Kommt der Pi nicht (abgesteckt, Station aus), startet das Board einmal im WLAN-Betrieb (Notbetrieb). Meldet sich der
// Pi dort, geht es zurück in den Pi-Betrieb. Der Merker steht im RTC-Speicher und übersteht nur Neustarts.
#define NO_PI_FALLBACK_MS 60000
#define HEARTBEAT_MS 6000 // Pi schickt jede Sekunde; Luft für kurze Hänger beim Senden zum Server
#define FALLBACK_MAGIC 0x1DA5F00Du
static RTC_NOINIT_ATTR uint32_t s_fallback;

static bool s_active;
static volatile int64_t s_last_pi;   // ms, letzter Rahmen vom Pi (0 = noch keiner)
static volatile bool s_up;           // Pi meldet: Verbindung zum Server steht
static volatile link_problem_t s_problem = LINK_CONNECTING;
static char s_error[128];
static char s_hello[384];
static link_text_cb_t s_on_text;
static link_pcm_cb_t s_on_pcm;
static link_state_cb_t s_on_state;
static bool s_started;
static SemaphoreHandle_t s_tx_lock;
static uint8_t s_tx_buf[LU_MAX + 6];

static int64_t now_ms(void)
{
    return esp_timer_get_time() / 1000;
}

uint8_t lu_crc8(const uint8_t *data, size_t len, uint8_t crc)
{
    for (size_t i = 0; i < len; i++) {
        crc ^= data[i];
        for (int b = 0; b < 8; b++) {
            crc = (crc & 0x80) ? (uint8_t)((crc << 1) ^ 0x07) : (uint8_t)(crc << 1);
        }
    }
    return crc;
}

bool lu_active(void)
{
    return s_active;
}

void lu_init(void)
{
    bool want = settings_flag("via_pi");
    bool fallback = s_fallback == FALLBACK_MAGIC;
    s_active = want && !fallback;
    if (want && fallback) {
        ESP_LOGW(TAG, "Pi war nicht da: Notbetrieb über WLAN, bis sich der Pi meldet");
    }
    if (!want) {
        s_fallback = 0;
    }
    s_tx_lock = xSemaphoreCreateMutex();
}

// Ein Rahmen in einem Stück (der Treiber nimmt ihn ganz oder gar nicht). wait = Ticks, die gewartet werden darf.
// Gemeinsamer Puffer statt Stack: gesendet wird auch aus dem Mikrofon-Task, dessen Stack knapp ist.
static bool send_frame(uint8_t type, const void *data, size_t len, TickType_t wait)
{
    if (len > LU_MAX || !s_tx_lock || xSemaphoreTake(s_tx_lock, wait) != pdTRUE) {
        return false;
    }
    uint8_t *buf = s_tx_buf;
    buf[0] = LU_MAGIC0;
    buf[1] = LU_MAGIC1;
    buf[2] = type;
    buf[3] = (uint8_t)(len & 0xff);
    buf[4] = (uint8_t)(len >> 8);
    memcpy(buf + 5, data, len);
    buf[5 + len] = lu_crc8(buf + 2, len + 3, 0);
    bool ok = usb_serial_jtag_write_bytes(buf, len + 6, wait) == (int)(len + 6);
    xSemaphoreGive(s_tx_lock);
    return ok;
}

static void set_up(bool up)
{
    if (up == s_up) {
        return;
    }
    s_up = up;
    if (up) {
        ESP_LOGI(TAG, "Pi: mit dem Server verbunden");
        s_error[0] = 0;
        s_problem = LINK_OK;
        send_frame(LU_JSON_UP, s_hello, strlen(s_hello), pdMS_TO_TICKS(200)); // hello zuerst (der Pi verwirft Doppelte)
    } else {
        ESP_LOGW(TAG, "Pi: Verbindung zum Server weg");
    }
    if (s_on_state) {
        s_on_state(up);
    }
}

void lu_on_frame(uint8_t type, const uint8_t *data, size_t len)
{
    s_last_pi = now_ms();
    if (!s_active) {
        // Notbetrieb über WLAN, aber der Pi ist (wieder) da: zurück in den Pi-Betrieb
        if (type == LU_STATE && settings_flag("via_pi")) {
            ESP_LOGW(TAG, "Pi meldet sich, zurück in den Pi-Betrieb");
            s_fallback = 0;
            vTaskDelay(pdMS_TO_TICKS(200));
            esp_restart();
        }
        return;
    }
    switch (type) {
    case LU_STATE: {
        cJSON *m = cJSON_ParseWithLength((const char *)data, len);
        if (!m) {
            return;
        }
        bool up = cJSON_IsTrue(cJSON_GetObjectItem(m, "up"));
        if (!up) {
            cJSON *p = cJSON_GetObjectItem(m, "problem");
            s_problem = cJSON_IsNumber(p) && p->valueint >= 0 && p->valueint <= LINK_NO_MEMORY ? (link_problem_t)p->valueint
                                                                                              : LINK_CONNECTING;
            const char *e = cJSON_GetStringValue(cJSON_GetObjectItem(m, "error"));
            snprintf(s_error, sizeof(s_error), "%s", e ? e : "");
        }
        cJSON_Delete(m);
        if (s_started) {
            set_up(up);
        }
        break;
    }
    case LU_JSON_DOWN:
        if (s_on_text && lu_connected()) {
            char text[LU_MAX + 1];
            memcpy(text, data, len);
            text[len] = 0;
            s_on_text(text, len);
        }
        break;
    case LU_PCM_DOWN:
        if (s_on_pcm && lu_connected() && len > 0) {
            s_on_pcm(data, len);
        }
        break;
    default:
        break;
    }
}

// Herzschlag-Wächter: Pi still → Verbindung als weg werten; nie ein Pi da → Notbetrieb über WLAN
static void watch_task(void *arg)
{
    int64_t start = now_ms();
    int64_t last_hello = 0;
    for (;;) {
        vTaskDelay(pdMS_TO_TICKS(500));
        int64_t t = now_ms();
        int64_t last = s_last_pi;
        if (s_up && (last == 0 || t - last > HEARTBEAT_MS)) {
            snprintf(s_error, sizeof(s_error), "Pi antwortet nicht (USB)");
            s_problem = LINK_UNREACHABLE;
            board_led_off(false); // ohne Pi kein Display-Rand: der Ring zeigt wieder alles
            set_up(false);
        }
        // Der Pi verbindet erst, wenn er das hello kennt: solange getrennt, alle 3 s schicken
        if (!s_up && t - last_hello > 3000) {
            last_hello = t;
            send_frame(LU_JSON_UP, s_hello, strlen(s_hello), 0);
        }
        bool silent = last == 0 ? t - start > NO_PI_FALLBACK_MS : t - last > 2 * NO_PI_FALLBACK_MS;
        if (silent) {
            settings_t s;
            settings_load(&s);
            if (s.ssid[0]) {
                ESP_LOGW(TAG, "kein Pi am USB, Neustart im WLAN-Notbetrieb");
                s_fallback = FALLBACK_MAGIC;
                vTaskDelay(pdMS_TO_TICKS(200));
                esp_restart();
            }
            start = t; // ohne WLAN-Daten bleibt nur Warten
            s_last_pi = 0;
        }
    }
}

void lu_link_start(const char *hello, link_text_cb_t on_text, link_pcm_cb_t on_pcm, link_state_cb_t on_state)
{
    snprintf(s_hello, sizeof(s_hello), "%s", hello);
    s_on_text = on_text;
    s_on_pcm = on_pcm;
    s_on_state = on_state;
    s_started = true;
    ESP_LOGI(TAG, "Ton über den Pi (USB)");
    xTaskCreate(watch_task, "lu_watch", 3072, NULL, 4, NULL);
}

bool lu_connected(void)
{
    return s_up;
}

link_problem_t lu_problem(void)
{
    return s_up ? LINK_OK : s_problem;
}

const char *lu_error(void)
{
    return s_error;
}

void lu_send_json(const char *json)
{
    if (s_up) {
        send_frame(LU_JSON_UP, json, strlen(json), pdMS_TO_TICKS(50));
    }
}

void lu_send_pcm(const int16_t *pcm, size_t samples)
{
    if (s_up) {
        send_frame(LU_PCM_UP, pcm, samples * sizeof(int16_t), 0); // voll: verwerfen, nie warten
    }
}
