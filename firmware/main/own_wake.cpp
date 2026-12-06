#include "own_wake.h"

#if IDA_OWN_WAKE || IDA_STOP_WORD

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

#if IDA_OWN_WAKE
extern const uint8_t wake_model_start[] asm("_binary_stella_tflite_start");
extern const uint8_t wake_model_end[] asm("_binary_stella_tflite_end");
#endif
#if IDA_STOP_WORD
extern const uint8_t stop_model_start[] asm("_binary_stella_stop_tflite_start");
extern const uint8_t stop_model_end[] asm("_binary_stella_stop_tflite_end");
#endif

#define FEATURES 40
#define WINDOW 5              // so viele Werte werden gemittelt
#define ARENA_SIZE (64 * 1024)
#define VAR_ARENA_SIZE 2048
#define COOLDOWN 34           // Durchläufe (je 30 ms) nach Start oder Treffer, in denen nichts ausgelöst wird

// Ein Modell: eigener Interpreter, eigener Zustand (die Streaming-Werte stecken in seinen Resource-Variablen)
struct Detector {
    const char *name;
    tflite::MicroInterpreter *interp;
    int step;
    uint8_t prob[WINDOW];
    int pos;
    int cooldown;
    float default_cutoff;
    volatile float cutoff;
    volatile int peak;
    volatile int max_us;
};

static Detector s_wake = {"Weckwort", nullptr, 0, {}, 0, COOLDOWN, 0.9f, 0.9f, 0, 0};
static Detector s_stop = {"Stopp-Wort", nullptr, 0, {}, 0, COOLDOWN, 0.9f, 0.9f, 0, 0};
static FrontendState s_frontend; // einmal für beide: dieselben Merkmale
static bool s_frontend_ok;
static tflite::MicroMutableOpResolver<20> s_ops;
static bool s_ops_ok;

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

static bool common_init(void)
{
    if (!s_ops_ok) {
        s_ops_ok = add_ops(s_ops);
    }
    if (!s_frontend_ok) {
        s_frontend_ok = init_frontend();
    }
    return s_ops_ok && s_frontend_ok;
}

static bool load(Detector &d, const uint8_t *start, const uint8_t *end, float cutoff)
{
    d.default_cutoff = d.cutoff = cutoff;
    size_t size = end - start;
    // Ausgerichtete Kopie im PSRAM: eingebettete Dateien sind nicht auf 16 Byte ausgerichtet
    uint8_t *model = (uint8_t *)heap_caps_aligned_alloc(16, size, MALLOC_CAP_SPIRAM);
    uint8_t *arena = (uint8_t *)heap_caps_aligned_alloc(16, ARENA_SIZE, MALLOC_CAP_SPIRAM);
    uint8_t *vars = (uint8_t *)heap_caps_aligned_alloc(16, VAR_ARENA_SIZE, MALLOC_CAP_SPIRAM);
    if (!model || !arena || !vars || !common_init()) {
        ESP_LOGE(TAG, "%s: zu wenig Speicher", d.name);
        return false;
    }
    memcpy(model, start, size);
    const tflite::Model *m = tflite::GetModel(model);
    if (m->version() != TFLITE_SCHEMA_VERSION) {
        ESP_LOGE(TAG, "%s: Modell hat ein unbekanntes Format", d.name);
        return false;
    }
    tflite::MicroAllocator *va = tflite::MicroAllocator::Create(vars, VAR_ARENA_SIZE);
    tflite::MicroResourceVariables *rv = va ? tflite::MicroResourceVariables::Create(va, 20) : nullptr;
    auto *interp = new tflite::MicroInterpreter(m, s_ops, arena, ARENA_SIZE, rv);
    if (!rv || interp->AllocateTensors() != kTfLiteOk) {
        ESP_LOGE(TAG, "%s: Modell lässt sich nicht laden", d.name);
        delete interp;
        return false;
    }
    TfLiteTensor *in = interp->input(0), *out = interp->output(0);
    if (in->type != kTfLiteInt8 || in->dims->size != 3 || in->dims->data[2] != FEATURES || out->type != kTfLiteUInt8) {
        ESP_LOGE(TAG, "%s: Modell hat falsche Ein- oder Ausgänge", d.name);
        delete interp;
        return false;
    }
    d.interp = interp;
    ESP_LOGI(TAG, "%s geladen: %u Byte, Arbeitsspeicher %u Byte, Schritt %d, Schwelle %.2f", d.name, (unsigned)size,
             (unsigned)interp->arena_used_bytes(), in->dims->data[1], (double)d.cutoff);
    return true;
}

static void reset(Detector &d)
{
    memset(d.prob, 0, sizeof(d.prob));
    d.cooldown = COOLDOWN;
}

// Ein Merkmals-Streifen (10 ms). true = Wort erkannt
static bool feed(Detector &d, const FrontendOutput &f)
{
    if (!d.interp) {
        return false;
    }
    TfLiteTensor *in = d.interp->input(0);
    int8_t *dst = in->data.int8 + d.step * FEATURES;
    for (size_t i = 0; i < FEATURES; i++) {
        int32_t v = (f.values[i] * 256 + 333) / 666 - 128;
        dst[i] = v > 127 ? 127 : v;
    }
    if (++d.step < in->dims->data[1]) {
        return false;
    }
    d.step = 0;
    int64_t t = esp_timer_get_time();
    if (d.interp->Invoke() != kTfLiteOk) {
        return false;
    }
    int us = esp_timer_get_time() - t;
    if (us > d.max_us) {
        d.max_us = us;
    }
    d.prob[d.pos] = d.interp->output(0)->data.uint8[0];
    d.pos = (d.pos + 1) % WINDOW;
    int sum = 0;
    for (int i = 0; i < WINDOW; i++) {
        sum += d.prob[i];
    }
    float avg = sum / (255.0f * WINDOW);
    if (d.cooldown > 0) {
        d.cooldown--;
        return false;
    }
    if ((int)(avg * 100) > d.peak) {
        d.peak = avg * 100;
    }
    if (avg < d.cutoff) {
        return false;
    }
    ESP_LOGI(TAG, "%s erkannt mit %.2f (Schwelle %.2f)", d.name, (double)avg, (double)d.cutoff);
    reset(d);
    return true;
}

bool own_wake_init(void)
{
    bool any = false;
#if IDA_OWN_WAKE
    any |= load(s_wake, wake_model_start, wake_model_end, IDA_OWN_WAKE_CUTOFF / 100.0f);
#endif
#if IDA_STOP_WORD
    any |= load(s_stop, stop_model_start, stop_model_end, IDA_STOP_WORD_CUTOFF / 100.0f);
#endif
    return any;
}

int own_wake_feed(const int16_t *pcm, size_t samples)
{
    if (!s_wake.interp && !s_stop.interp) {
        return 0;
    }
    int hits = 0;
    while (samples > 0) {
        size_t used = 0;
        FrontendOutput f = FrontendProcessSamples(&s_frontend, pcm, samples, &used);
        pcm += used;
        samples -= used;
        if (f.size != FEATURES) {
            continue;
        }
        if (feed(s_stop, f)) {
            hits |= OWN_HIT_STOP;
        }
        if (feed(s_wake, f)) {
            hits |= OWN_HIT_WAKE;
        }
    }
    return hits;
}

bool own_wake_detect(const int16_t *pcm, size_t samples)
{
    return own_wake_feed(pcm, samples) & OWN_HIT_WAKE;
}

void own_wake_reset(void)
{
    reset(s_wake);
}

void own_wake_set_level(int level)
{
    s_wake.cutoff = level <= 0 ? s_wake.default_cutoff : 1.0f - 0.05f * (level > 10 ? 10 : level);
}

int own_wake_peak(void)
{
    int p = s_wake.peak;
    s_wake.peak = 0;
    return s_wake.interp ? p : -1;
}

int own_wake_max_us(void)
{
    int us = s_wake.max_us + s_stop.max_us;
    s_wake.max_us = s_stop.max_us = 0;
    return us;
}

bool stop_word_available(void)
{
    return s_stop.interp != nullptr;
}

void stop_word_reset(void)
{
    reset(s_stop);
}

int stop_word_peak(void)
{
    int p = s_stop.peak;
    s_stop.peak = 0;
    return s_stop.interp ? p : -1;
}

#else

bool own_wake_init(void) { return false; }
int own_wake_feed(const int16_t *pcm, size_t samples) { return 0; }
bool own_wake_detect(const int16_t *pcm, size_t samples) { return false; }
void own_wake_reset(void) {}
void own_wake_set_level(int level) {}
int own_wake_peak(void) { return -1; }
int own_wake_max_us(void) { return 0; }
bool stop_word_available(void) { return false; }
void stop_word_reset(void) {}
int stop_word_peak(void) { return -1; }

#endif
