#include "player.h"

#include <string.h>
#include "board.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/idf_additions.h"
#include "freertos/semphr.h"
#include "freertos/task.h"

static const char *TAG = "player";

#define RING_BYTES (BOARD_RATE * 2 * 2)         // 2 s
#define PREBUFFER_BYTES (BOARD_RATE * 2 * 150 / 1000) // 150 ms
#define FRAME_SAMPLES (BOARD_RATE * 20 / 1000)  // 20 ms

static uint8_t *s_ring;
static size_t s_head, s_fill; // Leseposition und Füllstand
static SemaphoreHandle_t s_lock;
static volatile bool s_playing;

void player_push(const uint8_t *pcm, size_t bytes)
{
    if (!s_lock || bytes == 0) {
        return;
    }
    if (bytes > RING_BYTES) {
        pcm += bytes - RING_BYTES;
        bytes = RING_BYTES;
    }
    xSemaphoreTake(s_lock, portMAX_DELAY);
    if (s_fill + bytes > RING_BYTES) {
        // Voll: Ältestes verwerfen (sollte bei Echtzeit-Takt vom Server nicht passieren)
        size_t drop = s_fill + bytes - RING_BYTES;
        s_head = (s_head + drop) % RING_BYTES;
        s_fill -= drop;
    }
    size_t tail = (s_head + s_fill) % RING_BYTES;
    size_t first = RING_BYTES - tail < bytes ? RING_BYTES - tail : bytes;
    memcpy(s_ring + tail, pcm, first);
    memcpy(s_ring, pcm + first, bytes - first);
    s_fill += bytes;
    xSemaphoreGive(s_lock);
}

static size_t pop(uint8_t *out, size_t bytes)
{
    xSemaphoreTake(s_lock, portMAX_DELAY);
    if (bytes > s_fill) {
        bytes = s_fill;
    }
    size_t first = RING_BYTES - s_head < bytes ? RING_BYTES - s_head : bytes;
    memcpy(out, s_ring + s_head, first);
    memcpy(out + first, s_ring, bytes - first);
    s_head = (s_head + bytes) % RING_BYTES;
    s_fill -= bytes;
    xSemaphoreGive(s_lock);
    return bytes;
}

static size_t fill(void)
{
    xSemaphoreTake(s_lock, portMAX_DELAY);
    size_t f = s_fill;
    xSemaphoreGive(s_lock);
    return f;
}

void player_flush(void)
{
    if (!s_lock) {
        return;
    }
    xSemaphoreTake(s_lock, portMAX_DELAY);
    s_head = 0;
    s_fill = 0;
    s_playing = false;
    xSemaphoreGive(s_lock);
}

bool player_active(void)
{
    return s_playing;
}

static void player_task(void *arg)
{
    static int16_t frame[FRAME_SAMPLES];
    const size_t frame_bytes = sizeof(frame);
    for (;;) {
        size_t f = fill();
        if (!s_playing && f >= PREBUFFER_BYTES) {
            s_playing = true;
        }
        if (s_playing) {
            size_t got = pop((uint8_t *)frame, frame_bytes);
            if (got < frame_bytes) {
                // Puffer leer: Rest mit Stille auffüllen und wieder vorpuffern
                memset((uint8_t *)frame + got, 0, frame_bytes - got);
                s_playing = false;
            }
        } else {
            memset(frame, 0, frame_bytes);
        }
        // Blockiert im Takt des Lautsprechers. Immer schreiben, auch Stille: so bleibt die Echo-Referenz gleichmäßig.
        if (board_play(frame, FRAME_SAMPLES) != ESP_OK) {
            vTaskDelay(pdMS_TO_TICKS(20));
        }
    }
}

void player_start(void)
{
    s_ring = heap_caps_malloc(RING_BYTES, MALLOC_CAP_SPIRAM);
    s_lock = xSemaphoreCreateMutex();
    if (!s_ring || !s_lock) {
        s_lock = NULL;
        ESP_LOGE(TAG, "kein Speicher für den Wiedergabepuffer");
        return;
    }
    // Stack im PSRAM: internes RAM braucht der Verbindungs-Task (TLS). Der Task schreibt nie in den Flash.
    if (xTaskCreatePinnedToCoreWithCaps(player_task, "player", 4096, NULL, 7, NULL, 0, MALLOC_CAP_SPIRAM) != pdPASS) {
        ESP_LOGE(TAG, "Wiedergabe-Task startet nicht");
    }
}
