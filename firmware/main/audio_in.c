#include "audio_in.h"

#include "board.h"
#include "esp_afe_config.h"
#include "esp_afe_sr_models.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "model_path.h"
#include "wake.h"

static const char *TAG = "audio_in";

static const esp_afe_sr_iface_t *s_afe;
static esp_afe_sr_data_t *s_data;
static audio_wake_cb_t s_on_wake;
static audio_pcm_cb_t s_on_pcm;
static volatile bool s_streaming;
static volatile bool s_wake_enabled = true;

static void feed_task(void *arg)
{
    int chunk = s_afe->get_feed_chunksize(s_data);
    int nch = s_afe->get_feed_channel_num(s_data);
    size_t bytes = chunk * nch * sizeof(int16_t);
    int16_t *buf = heap_caps_malloc(bytes, MALLOC_CAP_SPIRAM);
    assert(buf);
    for (;;) {
        if (board_mic_read(buf, bytes) == ESP_OK) {
            s_afe->feed(s_data, buf);
        } else {
            vTaskDelay(pdMS_TO_TICKS(10));
        }
    }
}

static void fetch_task(void *arg)
{
    bool paused = false;
    for (;;) {
        afe_fetch_result_t *res = s_afe->fetch(s_data);
        if (!res || res->ret_value == ESP_FAIL) {
            continue;
        }
        // Pausieren/Fortsetzen nur hier, im selben Task wie fetch()
        bool want_pause = s_streaming || !s_wake_enabled;
        if (want_pause != paused) {
            if (want_pause) {
                wake_pause();
            } else {
                wake_resume();
            }
            paused = want_pause;
        }
        if (s_streaming) {
            if (s_on_pcm) {
                s_on_pcm(res->data, res->data_size / sizeof(int16_t));
            }
        } else if (!paused && wake_detect(res)) {
            ESP_LOGI(TAG, "Wake-Word erkannt (%s)", wake_name());
            if (s_on_wake) {
                s_on_wake();
            }
        }
    }
}

bool audio_in_start(audio_wake_cb_t on_wake, audio_pcm_cb_t on_pcm)
{
    s_on_wake = on_wake;
    s_on_pcm = on_pcm;
    srmodel_list_t *models = esp_srmodel_init("model");
    afe_config_t *cfg = afe_config_init(BOARD_MIC_FORMAT, models, AFE_TYPE_SR, AFE_MODE_HIGH_PERF);
    if (!cfg) {
        ESP_LOGE(TAG, "AFE-Konfiguration fehlgeschlagen");
        return false;
    }
    cfg->aec_init = true;  // Echo-Filter: Referenzkanal "R" ist der Lautsprecher-Ausgang
    cfg->se_init = true;   // zwei Mikrofone bündeln
    cfg->ns_init = true;   // Rauschen dämpfen (hilft auch dem Server)
    cfg->vad_init = false; // Sprachende erkennt der Server
    cfg->memory_alloc_mode = AFE_MEMORY_ALLOC_MORE_PSRAM;
    wake_configure(cfg, models);
    s_afe = esp_afe_handle_from_config(cfg);
    s_data = s_afe->create_from_config(cfg);
    afe_config_free(cfg);
    if (!s_data) {
        ESP_LOGE(TAG, "AFE konnte nicht angelegt werden");
        return false;
    }
    wake_attach(s_afe, s_data);
    xTaskCreatePinnedToCore(feed_task, "afe_feed", 4096, NULL, 6, NULL, 0);
    xTaskCreatePinnedToCore(fetch_task, "afe_fetch", 6144, NULL, 5, NULL, 1);
    return true;
}

void audio_in_set_streaming(bool on)
{
    s_streaming = on;
}

void audio_in_set_wake_enabled(bool on)
{
    s_wake_enabled = on;
}

const char *audio_in_wake_name(void)
{
    return wake_name();
}
