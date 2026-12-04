#include "own_wake.h"

#if IDA_OWN_WAKE

#include <string.h>

#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "frontend.h"
#include "frontend_util.h"
#include "tensorflow/lite/micro/micro_allocator.h"
#include "tensorflow/lite/micro/micro_interpreter.h"
#include "tensorflow/lite/micro/micro_mutable_op_resolver.h"
#include "tensorflow/lite/micro/micro_resource_variable.h"
#include "tensorflow/lite/micro/schema/schema_generated.h"

static const char *TAG = "own_wake";

extern const uint8_t model_start[] asm("_binary_stella_tflite_start");
extern const uint8_t model_end[] asm("_binary_stella_tflite_end");

#define FEATURES 40
#define WINDOW 5              // so viele Werte werden gemittelt
#define ARENA_SIZE (64 * 1024)
#define VAR_ARENA_SIZE 2048
#define COOLDOWN 34           // Durchläufe (je 30 ms) nach Start oder Treffer, in denen nichts ausgelöst wird
#define DEFAULT_CUTOFF (IDA_OWN_WAKE_CUTOFF / 100.0f)

static tflite::MicroInterpreter *s_interp;
static FrontendState s_frontend;
static int s_step;
static uint8_t s_prob[WINDOW];
static int s_pos;
static int s_cooldown = COOLDOWN;
static volatile float s_cutoff = DEFAULT_CUTOFF;
static volatile int s_peak;
static volatile int s_max_us;

static bool add_ops(tflite::MicroMutableOpResolver<20> &r)
{
    return r.AddCallOnce() == kTfLiteOk && r.AddVarHandle() == kTfLiteOk && r.AddReshape() == kTfLiteOk &&
           r.AddReadVariable() == kTfLiteOk && r.AddStridedSlice() == kTfLiteOk && r.AddConcatenation() == kTfLiteOk &&
           r.AddAssignVariable() == kTfLiteOk && r.AddConv2D() == kTfLiteOk && r.AddMul() == kTfLiteOk &&
           r.AddAdd() == kTfLiteOk && r.AddMean() == kTfLiteOk && r.AddFullyConnected() == kTfLiteOk &&
           r.AddLogistic() == kTfLiteOk && r.AddQuantize() == kTfLiteOk && r.AddDepthwiseConv2D() == kTfLiteOk &&
           r.AddAveragePool2D() == kTfLiteOk && r.AddMaxPool2D() == kTfLiteOk && r.AddPad() == kTfLiteOk &&
           r.AddPack() == kTfLiteOk && r.AddSplitV() == kTfLiteOk;
}

// Muss genau zum Training passen (pymicro-features), Werte wie in ESPHome micro_wake_word
static bool init_frontend(void)
{
    FrontendConfig c = {};
    c.window.size_ms = 30;
    c.window.step_size_ms = 10;
    c.filterbank.num_channels = FEATURES;
    c.filterbank.lower_band_limit = 125.0f;
    c.filterbank.upper_band_limit = 7500.0f;
    c.noise_reduction.smoothing_bits = 10;
    c.noise_reduction.even_smoothing = 0.025f;
    c.noise_reduction.odd_smoothing = 0.06f;
    c.noise_reduction.min_signal_remaining = 0.05f;
    c.pcan_gain_control.enable_pcan = 1;
    c.pcan_gain_control.strength = 0.95f;
    c.pcan_gain_control.offset = 80.0f;
    c.pcan_gain_control.gain_bits = 21;
    c.log_scale.enable_log = 1;
    c.log_scale.scale_shift = 6;
    return FrontendPopulateState(&c, &s_frontend, 16000);
}

bool own_wake_init(void)
{
    size_t size = model_end - model_start;
    // Ausgerichtete Kopie im PSRAM: eingebettete Dateien sind nicht auf 16 Byte ausgerichtet
    uint8_t *model = (uint8_t *)heap_caps_aligned_alloc(16, size, MALLOC_CAP_SPIRAM);
    uint8_t *arena = (uint8_t *)heap_caps_aligned_alloc(16, ARENA_SIZE, MALLOC_CAP_SPIRAM);
    uint8_t *vars = (uint8_t *)heap_caps_aligned_alloc(16, VAR_ARENA_SIZE, MALLOC_CAP_SPIRAM);
    static tflite::MicroMutableOpResolver<20> ops;
    if (!model || !arena || !vars || !add_ops(ops) || !init_frontend()) {
        ESP_LOGE(TAG, "Zu wenig Speicher");
        return false;
    }
    memcpy(model, model_start, size);
    const tflite::Model *m = tflite::GetModel(model);
    if (m->version() != TFLITE_SCHEMA_VERSION) {
        ESP_LOGE(TAG, "Modell hat ein unbekanntes Format");
        return false;
    }
    tflite::MicroAllocator *va = tflite::MicroAllocator::Create(vars, VAR_ARENA_SIZE);
    tflite::MicroResourceVariables *rv = va ? tflite::MicroResourceVariables::Create(va, 20) : nullptr;
    auto *interp = new tflite::MicroInterpreter(m, ops, arena, ARENA_SIZE, rv);
    if (!rv || interp->AllocateTensors() != kTfLiteOk) {
        ESP_LOGE(TAG, "Modell lässt sich nicht laden");
        delete interp;
        return false;
    }
    TfLiteTensor *in = interp->input(0), *out = interp->output(0);
    if (in->type != kTfLiteInt8 || in->dims->size != 3 || in->dims->data[2] != FEATURES || out->type != kTfLiteUInt8) {
        ESP_LOGE(TAG, "Modell hat falsche Ein- oder Ausgänge");
        delete interp;
        return false;
    }
    s_interp = interp;
    ESP_LOGI(TAG, "Modell geladen: %u Byte, Arbeitsspeicher %u Byte, Schritt %d, Schwelle %.2f", (unsigned)size,
             (unsigned)interp->arena_used_bytes(), in->dims->data[1], (double)s_cutoff);
    return true;
}

// Ein Merkmals-Streifen (10 ms). true = Wort erkannt
static bool feed(const FrontendOutput &f)
{
    TfLiteTensor *in = s_interp->input(0);
    int8_t *dst = in->data.int8 + s_step * FEATURES;
    for (size_t i = 0; i < FEATURES; i++) {
        int32_t v = (f.values[i] * 256 + 333) / 666 - 128;
        dst[i] = v > 127 ? 127 : v;
    }
    if (++s_step < in->dims->data[1]) {
        return false;
    }
    s_step = 0;
    int64_t t = esp_timer_get_time();
    if (s_interp->Invoke() != kTfLiteOk) {
        return false;
    }
    int us = esp_timer_get_time() - t;
    if (us > s_max_us) {
        s_max_us = us;
    }
    s_prob[s_pos] = s_interp->output(0)->data.uint8[0];
    s_pos = (s_pos + 1) % WINDOW;
    int sum = 0;
    for (int i = 0; i < WINDOW; i++) {
        sum += s_prob[i];
    }
    float avg = sum / (255.0f * WINDOW);
    if (s_cooldown > 0) {
        s_cooldown--;
        return false;
    }
    if ((int)(avg * 100) > s_peak) {
        s_peak = avg * 100;
    }
    if (avg < s_cutoff) {
        return false;
    }
    ESP_LOGI(TAG, "Erkannt mit %.2f (Schwelle %.2f)", (double)avg, (double)s_cutoff);
    own_wake_reset();
    return true;
}

bool own_wake_detect(const int16_t *pcm, size_t samples)
{
    if (!s_interp) {
        return false;
    }
    bool hit = false;
    while (samples > 0) {
        size_t used = 0;
        FrontendOutput f = FrontendProcessSamples(&s_frontend, pcm, samples, &used);
        pcm += used;
        samples -= used;
        if (f.size == FEATURES && feed(f)) {
            hit = true;
        }
    }
    return hit;
}

void own_wake_reset(void)
{
    memset(s_prob, 0, sizeof(s_prob));
    s_cooldown = COOLDOWN;
}

void own_wake_set_level(int level)
{
    s_cutoff = level <= 0 ? DEFAULT_CUTOFF : 1.0f - 0.05f * (level > 10 ? 10 : level);
}

int own_wake_peak(void)
{
    int p = s_peak;
    s_peak = 0;
    return s_interp ? p : -1;
}

int own_wake_max_us(void)
{
    int us = s_max_us;
    s_max_us = 0;
    return us;
}

#else

bool own_wake_init(void) { return false; }
bool own_wake_detect(const int16_t *pcm, size_t samples) { return false; }
void own_wake_reset(void) {}
void own_wake_set_level(int level) {}
int own_wake_peak(void) { return -1; }
int own_wake_max_us(void) { return 0; }

#endif
