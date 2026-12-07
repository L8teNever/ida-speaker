#include "audio_in.h"

#include <math.h>
#include <stdio.h>
#include <string.h>

#include "board.h"
#include "esp_afe_config.h"
#include "esp_afe_sr_models.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/idf_additions.h"
#include "freertos/task.h"
#include "model_path.h"
#include "own_wake.h"
#include "player.h"
#include "wake.h"

static const char *TAG = "audio_in";

static const esp_afe_sr_iface_t *s_afe;
static esp_afe_sr_data_t *s_data;
static audio_wake_cb_t s_on_wake;
static audio_pcm_cb_t s_on_pcm;
static audio_stop_cb_t s_on_stop;
static audio_heard_cb_t s_on_heard;
static volatile bool s_streaming;
static volatile bool s_wake_enabled = true;

// Songtext-Abgleich der Station: Auf dem rohen Mikrofon (vor dem Echo-Filter, der den eigenen Lautsprecher
// herausrechnet) auf den Messton von 2000 Hz warten. Gemeldet wird, wann er anfing.
#define LISTEN_WINDOW 128                 // 8 ms
#define LISTEN_COEFF 1.41421356f          // 2*cos(2*pi*2000/16000)
#define LISTEN_MIN_RMS 60.0f
static volatile int64_t s_listen_until;   // 0 = aus
static volatile int64_t s_heard_at;       // 0 = nichts Neues
static int s_listen_hits;
static int64_t s_listen_onset;

// Anteil des Fensters, der auf 2000 Hz liegt (reiner Ton = 1)
static bool is_tone(const int16_t *buf, int nch, int ch, int from)
{
    float s1 = 0, s2 = 0, energy = 0;
    for (int i = from; i < from + LISTEN_WINDOW; i++) {
        float v = buf[i * nch + ch];
        float s0 = v + LISTEN_COEFF * s1 - s2;
        s2 = s1;
        s1 = s0;
        energy += v * v;
    }
    if (energy < LISTEN_MIN_RMS * LISTEN_MIN_RMS * LISTEN_WINDOW) {
        return false;
    }
    float power = s1 * s1 + s2 * s2 - LISTEN_COEFF * s1 * s2;
    return 2.0f * power / (LISTEN_WINDOW * energy) > 0.4f;
}

static void listen_feed(const int16_t *buf, int chunk, int nch)
{
    int64_t now = esp_timer_get_time(); // Ende des Blocks
    if (now > s_listen_until) {
        s_listen_until = 0;
        return;
    }
    for (int from = 0; from + LISTEN_WINDOW <= chunk; from += LISTEN_WINDOW) {
        bool hit = false;
        for (int c = 0; c < nch && BOARD_MIC_FORMAT[c]; c++) {
            hit |= BOARD_MIC_FORMAT[c] == 'M' && is_tone(buf, nch, c, from);
        }
        if (!hit) {
            s_listen_hits = 0;
            continue;
        }
        if (s_listen_hits++ == 0) {
            s_listen_onset = now - (int64_t)(chunk - from) * 1000000 / BOARD_RATE;
        }
        if (s_listen_hits >= 3) {
            s_heard_at = s_listen_onset;
            s_listen_until = 0;
            return;
        }
    }
}

void audio_in_listen(int ms)
{
    s_listen_hits = 0;
    s_heard_at = 0;
    s_listen_until = esp_timer_get_time() + (int64_t)ms * 1000;
}

void audio_in_set_heard_cb(audio_heard_cb_t on_heard)
{
    s_on_heard = on_heard;
}

// Pegel-Messung (nur Summen, ausgewertet in audio_in_stats_json)
#define STATS_MAX_CH 8
static portMUX_TYPE s_stats_lock = portMUX_INITIALIZER_UNLOCKED;
static double s_raw_sq[STATS_MAX_CH];
static int16_t s_raw_peak[STATS_MAX_CH];
static uint32_t s_raw_n;
static double s_out_sq;
static uint32_t s_out_n;
static uint32_t s_wakes;
static uint32_t s_own_wakes; // davon mit dem eigenen Wort
static uint32_t s_stop_words; // „Stella stopp“ erkannt (und befolgt)
static int s_nch;

static void feed_task(void *arg)
{
    int chunk = s_afe->get_feed_chunksize(s_data);
    int nch = s_afe->get_feed_channel_num(s_data);
    s_nch = nch;
    size_t bytes = chunk * nch * sizeof(int16_t);
    int16_t *buf = heap_caps_malloc(bytes, MALLOC_CAP_SPIRAM);
    assert(buf);
    for (;;) {
        if (board_mic_read(buf, bytes) == ESP_OK) {
            double sq[STATS_MAX_CH] = {0};
            int16_t pk[STATS_MAX_CH] = {0};
            for (int i = 0; i < chunk; i++) {
                for (int c = 0; c < nch && c < STATS_MAX_CH; c++) {
                    int16_t v = buf[i * nch + c];
                    sq[c] += (double)v * v;
                    int16_t a = v < 0 ? (v == INT16_MIN ? INT16_MAX : -v) : v;
                    if (a > pk[c]) {
                        pk[c] = a;
                    }
                }
            }
            taskENTER_CRITICAL(&s_stats_lock);
            for (int c = 0; c < nch && c < STATS_MAX_CH; c++) {
                s_raw_sq[c] += sq[c];
                if (pk[c] > s_raw_peak[c]) {
                    s_raw_peak[c] = pk[c];
                }
            }
            s_raw_n += chunk;
            taskEXIT_CRITICAL(&s_stats_lock);
            if (s_listen_until) {
                listen_feed(buf, chunk, nch);
            }
            s_afe->feed(s_data, buf);
        } else {
            vTaskDelay(pdMS_TO_TICKS(10));
        }
    }
}

// Umgebungslärm im Leerlauf (RMS des gefilterten Signals, 16 Bit): ab NOISE_ON gilt es als laut, unter NOISE_OFF wieder ruhig.
// Die Werte sind geschätzt; die Logzeile „Umgebung laut“ zeigt, wo dein Raum liegt.
#define NOISE_ON_RMS 350.0f
#define NOISE_OFF_RMS 200.0f
#define NOISE_CLIP_RMS 1500.0f
#define NOISE_ALPHA 0.02f // ca. 1,5 s Mittelung bei 32-ms-Blöcken
// Stopp-Wort gilt noch so lange nach dem letzten Ton: die Pausen zwischen Wecker-Pieptönen und zwischen zwei Sätzen
#define STOP_HOLD_US (3 * 1000 * 1000)

static void fetch_task(void *arg)
{
    bool paused = false;
    bool music = false;
    bool noisy = false;
    float noise_ema = 0;
    int64_t stop_until = 0;
    for (;;) {
        afe_fetch_result_t *res = s_afe->fetch(s_data);
        if (!res || res->ret_value == ESP_FAIL) {
            continue;
        }
        // Messton gehört: von hier melden (Task mit genug Stack zum Senden)
        if (s_heard_at) {
            int ago = (int)((esp_timer_get_time() - s_heard_at) / 1000);
            s_heard_at = 0;
            if (s_on_heard) {
                s_on_heard(ago);
            }
        }
        // Pausieren/Fortsetzen nur hier, im selben Task wie fetch()
        bool want_pause = s_streaming || !s_wake_enabled;
        if (want_pause != paused) {
            if (want_pause) {
                wake_pause();
            } else {
                wake_resume();
                own_wake_reset();
            }
            paused = want_pause;
        }
        // Läuft Musik, ist die Stimme trotz Echo-Filter schwächer: Wake-Word dann empfindlicher
        bool playing = player_active();
        // Laufen im Raum Gespräche oder Musik von woanders (gemessen am gefilterten Signal im Leerlauf), gilt dasselbe:
        // Stimme geht im Lärm unter, also Wake-Wort empfindlicher. Mit Hysterese, damit es nicht hin- und herspringt.
        if (!s_streaming && !playing && res->data_size > 0) {
            const int16_t *d = res->data;
            int n = res->data_size / sizeof(int16_t);
            double sq = 0;
            for (int i = 0; i < n; i++) {
                sq += (double)d[i] * d[i];
            }
            float rms = (float)sqrt(sq / n);
            if (rms > NOISE_CLIP_RMS) {
                rms = NOISE_CLIP_RMS; // dein „Hey Stella“ selbst soll den Mittelwert nicht hochziehen
            }
            noise_ema += NOISE_ALPHA * (rms - noise_ema);
            if (!noisy && noise_ema > NOISE_ON_RMS) {
                noisy = true;
                ESP_LOGI(TAG, "Umgebung laut (rms %.0f): Wake-Wort empfindlicher", noise_ema);
            } else if (noisy && noise_ema < NOISE_OFF_RMS) {
                noisy = false;
                ESP_LOGI(TAG, "Umgebung wieder ruhig (rms %.0f)", noise_ema);
            }
        }
        bool boost = playing || noisy;
        if (boost != music) {
            wake_set_music(boost);
            music = boost;
        }
        {
            const int16_t *d = res->data;
            int n = res->data_size / sizeof(int16_t);
            double sq = 0;
            for (int i = 0; i < n; i++) {
                sq += (double)d[i] * d[i];
            }
            taskENTER_CRITICAL(&s_stats_lock);
            s_out_sq += sq;
            s_out_n += n;
            taskEXIT_CRITICAL(&s_stats_lock);
        }
        // Eigene Modelle immer füttern (kostet wenig): so sind sie sofort bereit, wenn etwas zu spielen anfängt
        int hits = own_wake_feed(res->data, res->data_size / sizeof(int16_t));
        int64_t now = esp_timer_get_time();
        if (s_streaming || playing) {
            stop_until = now + STOP_HOLD_US;
        }
        // „Stella stopp“ nur, solange etwas läuft (Gespräch, Antwort, Musik, Wecker) – und vor dem Weckwort, sonst
        // würde das „Stella“ darin gleich ein neues Gespräch starten
        if ((hits & OWN_HIT_STOP) && s_wake_enabled && now < stop_until) {
            ESP_LOGI(TAG, "Stopp-Wort erkannt");
            s_stop_words++;
            own_wake_reset();
            if (s_on_stop) {
                s_on_stop();
            }
            continue;
        }
        if (s_streaming) {
            if (s_on_pcm) {
                s_on_pcm(res->data, res->data_size / sizeof(int16_t));
            }
        } else if (!paused) {
            bool own = hits & OWN_HIT_WAKE;
            if (!wake_detect(res) && !own) {
                continue;
            }
            ESP_LOGI(TAG, "Wake-Word erkannt (%s)", own ? "eigenes" : wake_name());
            s_wakes++;
            s_own_wakes += own;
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
    if (!models || models->num <= 0) {
        // Alte Partitionstabelle oder Modell nicht mitgeflasht: ohne Modell stürzt die AFE beim Anlegen ab
        ESP_LOGE(TAG, "Kein Wake-Word-Modell im Flash (Partition \"model\"), Board bitte komplett flashen");
        return false;
    }
    afe_config_t *cfg = afe_config_init(BOARD_MIC_FORMAT, models, AFE_TYPE_SR, AFE_MODE_HIGH_PERF);
    if (!cfg) {
        ESP_LOGE(TAG, "AFE-Konfiguration fehlgeschlagen");
        return false;
    }
    cfg->aec_init = true;  // Echo-Filter: Referenzkanal "R" ist der Lautsprecher-Ausgang
    // AGGR (Standard) dämpft bei laufender Musik vermutlich auch die Stimme: gemessen lag der Ausgang mit Musik
    // unter dem Wert in Stille. NORMAL dämpft weniger nach, das Echo nimmt der lineare Filter trotzdem raus.
    cfg->aec_nlp_level = AEC_NLP_LEVEL_NORMAL;
    cfg->se_init = true;   // zwei Mikrofone bündeln
    cfg->ns_init = true;   // Rauschen dämpfen (hilft auch dem Server)
    cfg->vad_init = false; // Sprachende erkennt der Server
    cfg->memory_alloc_mode = AFE_MEMORY_ALLOC_MORE_PSRAM;
    wake_configure(cfg, models);
    ESP_LOGI(TAG, "AEC: mode %d, Filterlänge %d, NLP %d", cfg->aec_mode, cfg->aec_filter_length, cfg->aec_nlp_level);
    s_afe = esp_afe_handle_from_config(cfg);
    if (!s_afe) {
        ESP_LOGE(TAG, "AFE fehlt");
        afe_config_free(cfg);
        return false;
    }
    s_data = s_afe->create_from_config(cfg);
    afe_config_free(cfg);
    if (!s_data) {
        ESP_LOGE(TAG, "AFE konnte nicht angelegt werden");
        return false;
    }
    wake_attach(s_afe, s_data);
    own_wake_init();
    // Stack im PSRAM (internes RAM ist knapp, siehe link.c); der Task schreibt nie in den Flash
    if (xTaskCreatePinnedToCoreWithCaps(feed_task, "afe_feed", 4096, NULL, 6, NULL, 0, MALLOC_CAP_SPIRAM) != pdPASS) {
        ESP_LOGE(TAG, "Mikrofon-Task startet nicht");
    }
    xTaskCreatePinnedToCore(fetch_task, "afe_fetch", 6144, NULL, 5, NULL, 1);
    return true;
}

void audio_in_set_stop_cb(audio_stop_cb_t on_stop)
{
    s_on_stop = on_stop;
}

void audio_in_set_streaming(bool on)
{
    s_streaming = on;
}

void audio_in_set_wake_enabled(bool on)
{
    s_wake_enabled = on;
}

bool audio_in_running(void)
{
    return s_data != NULL;
}

const char *audio_in_wake_name(void)
{
    return wake_name();
}

void audio_in_stats_json(char *out, size_t len)
{
    double sq[STATS_MAX_CH];
    int16_t pk[STATS_MAX_CH];
    uint32_t n, on;
    double osq;
    taskENTER_CRITICAL(&s_stats_lock);
    memcpy(sq, s_raw_sq, sizeof(sq));
    memcpy(pk, s_raw_peak, sizeof(pk));
    n = s_raw_n;
    osq = s_out_sq;
    on = s_out_n;
    memset(s_raw_sq, 0, sizeof(s_raw_sq));
    memset(s_raw_peak, 0, sizeof(s_raw_peak));
    s_raw_n = 0;
    s_out_sq = 0;
    s_out_n = 0;
    taskEXIT_CRITICAL(&s_stats_lock);
    int o = snprintf(out, len, "{\"type\":\"stats\",\"format\":\"%s\",\"wakes\":%lu,\"rms\":[", BOARD_MIC_FORMAT,
                     (unsigned long)s_wakes);
    for (int c = 0; c < s_nch && c < STATS_MAX_CH && o < (int)len; c++) {
        o += snprintf(out + o, len - o, "%s%d", c ? "," : "", n ? (int)sqrt(sq[c] / n) : 0);
    }
    if (o < (int)len) {
        o += snprintf(out + o, len - o, "],\"peak\":[");
    }
    for (int c = 0; c < s_nch && c < STATS_MAX_CH && o < (int)len; c++) {
        o += snprintf(out + o, len - o, "%s%d", c ? "," : "", pk[c]);
    }
    if (o < (int)len) {
        snprintf(out + o, len - o,
                 "],\"out_rms\":%d,\"streaming\":%s,\"own_wakes\":%lu,\"own_peak\":%d,\"own_us\":%d,"
                 "\"stop_words\":%lu,\"stop_peak\":%d}",
                 on ? (int)sqrt(osq / on) : 0, s_streaming ? "true" : "false", (unsigned long)s_own_wakes,
                 own_wake_peak(), own_wake_max_us(), (unsigned long)s_stop_words, stop_word_peak());
    }
}
