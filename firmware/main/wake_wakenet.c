// Wake-Word mit Espressif WakeNet (esp-sr). Das Wort wird in menuconfig gewählt
// ("ESP Speech Recognition" → "Load Wake Word Model"), Standard ist "Computer".
#include "sdkconfig.h"

#if CONFIG_IDA_WAKE_WAKENET

#include <string.h>
#include "esp_log.h"
#include "esp_wn_iface.h"
#include "esp_wn_models.h"
#include "own_wake.h"
#include "wake.h"

static const char *TAG = "wake";

static const esp_afe_sr_iface_t *s_afe;
static esp_afe_sr_data_t *s_data;
static char s_name[32] = "wakenet";
static bool s_paused;

const char *wake_name(void)
{
    return s_name;
}

void wake_configure(afe_config_t *cfg, srmodel_list_t *models)
{
    cfg->wakenet_init = true;
    cfg->wakenet_mode = (det_mode_t)CONFIG_IDA_WAKE_DET_MODE;
    char *model = esp_srmodel_filter(models, ESP_WN_PREFIX, NULL);
    if (model) {
        cfg->wakenet_model_name = model;
        // "wn9_jarvis_tts" → "jarvis"
        const char *p = strchr(model, '_');
        p = p ? p + 1 : model;
        size_t n = strcspn(p, "_");
        if (n >= sizeof(s_name)) {
            n = sizeof(s_name) - 1;
        }
        memcpy(s_name, p, n);
        s_name[n] = 0;
        ESP_LOGI(TAG, "Wake-Word-Modell: %s", model);
    } else {
        ESP_LOGE(TAG, "Kein WakeNet-Modell in der model-Partition");
        cfg->wakenet_init = false;
    }
}

void wake_attach(const esp_afe_sr_iface_t *afe, esp_afe_sr_data_t *data)
{
    s_afe = afe;
    s_data = data;
}

bool wake_detect(const afe_fetch_result_t *res)
{
    if (s_paused) {
        return false;
    }
    // Bei mehreren Mikrofonen meldet die AFE erst DETECTED und dann CHANNEL_VERIFIED; eins reicht.
    return res->wakeup_state == WAKENET_DETECTED;
}

#define MUSIC_BOOST 3 // so viele Stufen empfindlicher, solange Musik läuft

static int s_level;
static bool s_music;

static void apply_level(void)
{
    if (!s_afe || !s_data) {
        return;
    }
    int level = s_level;
    if (s_music) {
        // Standard des Modells entspricht etwa Stufe 2 (Schwelle ~0,77)
        level = (level <= 0 ? 2 : level) + MUSIC_BOOST;
    }
    own_wake_set_level(level);
    if (level <= 0) {
        s_afe->reset_wakenet_threshold(s_data, 1);
        ESP_LOGI(TAG, "Empfindlichkeit: Standard");
    } else {
        float t = 0.85f - 0.04f * (level > 10 ? 10 : level);
        s_afe->set_wakenet_threshold(s_data, 1, t);
        ESP_LOGI(TAG, "Empfindlichkeit %d%s (Schwelle %.2f)", level, s_music ? " mit Musik" : "", t);
    }
}

void wake_set_level(int level)
{
    s_level = level;
    apply_level();
}

void wake_set_music(bool on)
{
    s_music = on;
    apply_level();
}

void wake_pause(void)
{
    if (!s_paused && s_afe) {
        s_afe->disable_wakenet(s_data);
    }
    s_paused = true;
}

void wake_resume(void)
{
    if (s_paused && s_afe) {
        s_afe->enable_wakenet(s_data);
    }
    s_paused = false;
}

#endif
