// Hardware-Ansteuerung, nach den Waveshare-Beispielen (esp_sr_02, mp3_play_03, factory) für ESP-IDF 5.x.
#include "board.h"

#include <string.h>
#include "driver/gpio.h"
#include "driver/i2c_master.h"
#include "driver/i2s_std.h"
#include "esp_check.h"
#include "esp_codec_dev.h"
#include "esp_codec_dev_defaults.h"
#include "esp_heap_caps.h"
#include "esp_io_expander_tca95xx_16bit.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "led_strip.h"

static const char *TAG = "board";

// Pins (Waveshare ESP32-S3-AUDIO-Board)
#define PIN_I2C_SCL GPIO_NUM_10
#define PIN_I2C_SDA GPIO_NUM_11
#define PIN_I2S_MCLK GPIO_NUM_12
#define PIN_I2S_BCLK GPIO_NUM_13
#define PIN_I2S_WS GPIO_NUM_14
#define PIN_I2S_DIN GPIO_NUM_15
#define PIN_I2S_DOUT GPIO_NUM_16
#define PIN_LED GPIO_NUM_38
#define PIN_BTN_BOOT GPIO_NUM_0 // BOOT-Taste, gedrückt = low

// IO-Expander: Verstärker an EXIO 8, Tasten an EXIO 9/10/11 (gedrückt = low)
#define EXIO_PA IO_EXPANDER_PIN_NUM_8
#define EXIO_BTN_UP IO_EXPANDER_PIN_NUM_9
#define EXIO_BTN_MAIN IO_EXPANDER_PIN_NUM_10
#define EXIO_BTN_DOWN IO_EXPANDER_PIN_NUM_11

#define MIC_GAIN_DB 36.0f // 30 dB war auf Abstand zu leise (Spitzen bei Zimmerlautstärke ~3000 von 32767)
#define PLAY_FRAME_MAX 640 // Samples pro board_play-Aufruf (40 ms)

static i2c_master_bus_handle_t s_i2c;
static i2s_chan_handle_t s_tx, s_rx;
static esp_codec_dev_handle_t s_mic, s_spk;
static esp_io_expander_handle_t s_exio;
static led_strip_handle_t s_led;
static int32_t *s_play_buf; // Stereo, 32 Bit pro Kanal (so wie der Codec am I2S hängt)

static esp_err_t i2c_init(void)
{
    const i2c_master_bus_config_t cfg = {
        .i2c_port = I2C_NUM_0,
        .sda_io_num = PIN_I2C_SDA,
        .scl_io_num = PIN_I2C_SCL,
        .clk_source = I2C_CLK_SRC_DEFAULT,
        .glitch_ignore_cnt = 7,
        .flags.enable_internal_pullup = true,
    };
    return i2c_new_master_bus(&cfg, &s_i2c);
}

// Ein I2S-Port für beide Richtungen: 16 kHz, Stereo, 32 Bit pro Slot.
// Der ES7210 legt darüber 4 Kanäle zu 16 Bit, der ES8311 liest Stereo.
static esp_err_t i2s_init(void)
{
    i2s_chan_config_t chan = I2S_CHANNEL_DEFAULT_CONFIG(I2S_NUM_1, I2S_ROLE_MASTER);
    chan.auto_clear = true; // bei Leerlauf Stille statt alter Daten
    ESP_RETURN_ON_ERROR(i2s_new_channel(&chan, &s_tx, &s_rx), TAG, "i2s channel");
    i2s_std_config_t std = {
        .clk_cfg = I2S_STD_CLK_DEFAULT_CONFIG(BOARD_RATE),
        .slot_cfg = I2S_STD_PHILIPS_SLOT_DEFAULT_CONFIG(I2S_DATA_BIT_WIDTH_32BIT, I2S_SLOT_MODE_STEREO),
        .gpio_cfg = {
            .mclk = PIN_I2S_MCLK,
            .bclk = PIN_I2S_BCLK,
            .ws = PIN_I2S_WS,
            .dout = PIN_I2S_DOUT,
            .din = PIN_I2S_DIN,
        },
    };
    ESP_RETURN_ON_ERROR(i2s_channel_init_std_mode(s_tx, &std), TAG, "i2s tx");
    ESP_RETURN_ON_ERROR(i2s_channel_init_std_mode(s_rx, &std), TAG, "i2s rx");
    ESP_RETURN_ON_ERROR(i2s_channel_enable(s_tx), TAG, "i2s tx enable");
    ESP_RETURN_ON_ERROR(i2s_channel_enable(s_rx), TAG, "i2s rx enable");
    return ESP_OK;
}

static esp_err_t mic_init(void)
{
    audio_codec_i2s_cfg_t i2s_cfg = {.port = I2S_NUM_1, .rx_handle = s_rx, .tx_handle = NULL};
    const audio_codec_data_if_t *data_if = audio_codec_new_i2s_data(&i2s_cfg);
    audio_codec_i2c_cfg_t i2c_cfg = {.addr = ES7210_CODEC_DEFAULT_ADDR, .bus_handle = s_i2c};
    const audio_codec_ctrl_if_t *ctrl_if = audio_codec_new_i2c_ctrl(&i2c_cfg);
    es7210_codec_cfg_t es7210 = {
        .ctrl_if = ctrl_if,
        .mic_selected = ES7210_SEL_MIC1 | ES7210_SEL_MIC2 | ES7210_SEL_MIC3 | ES7210_SEL_MIC4,
    };
    const audio_codec_if_t *codec_if = es7210_codec_new(&es7210);
    esp_codec_dev_cfg_t dev = {.codec_if = codec_if, .data_if = data_if, .dev_type = ESP_CODEC_DEV_TYPE_IN};
    s_mic = esp_codec_dev_new(&dev);
    if (!s_mic) {
        return ESP_FAIL;
    }
    esp_codec_dev_sample_info_t fs = {.sample_rate = BOARD_RATE, .channel = 2, .bits_per_sample = 32};
    if (esp_codec_dev_open(s_mic, &fs) != ESP_CODEC_DEV_OK) {
        return ESP_FAIL;
    }
    for (int ch = 0; ch < BOARD_MIC_CHANNELS; ch++) {
        esp_codec_dev_set_in_channel_gain(s_mic, ESP_CODEC_DEV_MAKE_CHANNEL_MASK(ch), MIC_GAIN_DB);
    }
    return ESP_OK;
}

static esp_err_t spk_init(void)
{
    audio_codec_i2s_cfg_t i2s_cfg = {.port = I2S_NUM_1, .rx_handle = NULL, .tx_handle = s_tx};
    const audio_codec_data_if_t *data_if = audio_codec_new_i2s_data(&i2s_cfg);
    audio_codec_i2c_cfg_t i2c_cfg = {.addr = ES8311_CODEC_DEFAULT_ADDR, .bus_handle = s_i2c};
    const audio_codec_ctrl_if_t *ctrl_if = audio_codec_new_i2c_ctrl(&i2c_cfg);
    const audio_codec_gpio_if_t *gpio_if = audio_codec_new_gpio();
    es8311_codec_cfg_t es8311 = {
        .codec_mode = ESP_CODEC_DEV_WORK_MODE_DAC,
        .ctrl_if = ctrl_if,
        .gpio_if = gpio_if,
        .pa_pin = -1, // Verstärker hängt am IO-Expander, nicht an einem GPIO
        .use_mclk = false,
    };
    const audio_codec_if_t *codec_if = es8311_codec_new(&es8311);
    esp_codec_dev_cfg_t dev = {.codec_if = codec_if, .data_if = data_if, .dev_type = ESP_CODEC_DEV_TYPE_OUT};
    s_spk = esp_codec_dev_new(&dev);
    if (!s_spk) {
        return ESP_FAIL;
    }
    esp_codec_dev_set_out_vol(s_spk, 70);
    esp_codec_dev_sample_info_t fs = {.sample_rate = BOARD_RATE, .channel = 2, .bits_per_sample = 32};
    if (esp_codec_dev_open(s_spk, &fs) != ESP_CODEC_DEV_OK) {
        return ESP_FAIL;
    }
    return ESP_OK;
}

static esp_err_t exio_init(void)
{
    ESP_RETURN_ON_ERROR(esp_io_expander_new_i2c_tca95xx_16bit(s_i2c, ESP_IO_EXPANDER_I2C_TCA9555_ADDRESS_000, &s_exio),
                        TAG, "tca9555");
    esp_io_expander_set_dir(s_exio, EXIO_PA, IO_EXPANDER_OUTPUT);
    esp_io_expander_set_dir(s_exio, EXIO_BTN_UP | EXIO_BTN_MAIN | EXIO_BTN_DOWN, IO_EXPANDER_INPUT);
    // Ohne diesen Schritt bleibt der Lautsprecher stumm (im Waveshare-Spracherkennungs-Beispiel fehlt er)
    esp_io_expander_set_level(s_exio, EXIO_PA, 1);
    return ESP_OK;
}

static esp_err_t led_init(void)
{
    led_strip_config_t strip = {
        .strip_gpio_num = PIN_LED,
        .max_leds = BOARD_LED_COUNT,
        .led_model = LED_MODEL_WS2812,
        .color_component_format = LED_STRIP_COLOR_COMPONENT_FMT_RGB, // wie im Waveshare-Beispiel
    };
    led_strip_rmt_config_t rmt = {.clk_src = RMT_CLK_SRC_DEFAULT, .resolution_hz = 10 * 1000 * 1000};
    ESP_RETURN_ON_ERROR(led_strip_new_rmt_device(&strip, &rmt, &s_led), TAG, "led");
    led_strip_clear(s_led);
    return ESP_OK;
}

esp_err_t board_init(void)
{
    ESP_RETURN_ON_ERROR(i2c_init(), TAG, "i2c");
    ESP_RETURN_ON_ERROR(i2s_init(), TAG, "i2s");
    ESP_RETURN_ON_ERROR(mic_init(), TAG, "ES7210");
    ESP_RETURN_ON_ERROR(spk_init(), TAG, "ES8311");
    if (exio_init() != ESP_OK) {
        ESP_LOGE(TAG, "IO-Expander fehlt: kein Verstärker, keine Tasten");
    }
    if (led_init() != ESP_OK) {
        ESP_LOGE(TAG, "LED-Ring nicht gefunden");
    }
    const gpio_config_t boot = {
        .pin_bit_mask = 1ULL << PIN_BTN_BOOT,
        .mode = GPIO_MODE_INPUT,
        .pull_up_en = GPIO_PULLUP_ENABLE,
    };
    gpio_config(&boot);
    s_play_buf = heap_caps_malloc(PLAY_FRAME_MAX * 2 * sizeof(int32_t), MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
    return s_play_buf ? ESP_OK : ESP_ERR_NO_MEM;
}

esp_err_t board_mic_read(int16_t *buf, size_t bytes)
{
    return esp_codec_dev_read(s_mic, buf, bytes) == ESP_CODEC_DEV_OK ? ESP_OK : ESP_FAIL;
}

esp_err_t board_play(const int16_t *mono, size_t samples)
{
    while (samples > 0) {
        size_t n = samples > PLAY_FRAME_MAX ? PLAY_FRAME_MAX : samples;
        for (size_t i = 0; i < n; i++) {
            int32_t v = (int32_t)mono[i] << 16;
            s_play_buf[2 * i] = v;
            s_play_buf[2 * i + 1] = v;
        }
        if (esp_codec_dev_write(s_spk, s_play_buf, n * 2 * sizeof(int32_t)) != ESP_CODEC_DEV_OK) {
            return ESP_FAIL;
        }
        mono += n;
        samples -= n;
    }
    return ESP_OK;
}

void board_set_volume(int volume)
{
    if (volume < 0) {
        volume = 0;
    } else if (volume > 100) {
        volume = 100;
    }
    esp_codec_dev_set_out_vol(s_spk, volume);
}

uint32_t board_buttons(void)
{
    uint32_t pressed = gpio_get_level(PIN_BTN_BOOT) == 0 ? BOARD_BTN_BOOT : 0;
    if (!s_exio) {
        return pressed;
    }
    uint32_t level = 0;
    if (esp_io_expander_get_level(s_exio, EXIO_BTN_UP | EXIO_BTN_MAIN | EXIO_BTN_DOWN, &level) != ESP_OK) {
        return pressed;
    }
    if (!(level & EXIO_BTN_UP)) {
        pressed |= BOARD_BTN_UP;
    }
    if (!(level & EXIO_BTN_MAIN)) {
        pressed |= BOARD_BTN_MAIN;
    }
    if (!(level & EXIO_BTN_DOWN)) {
        pressed |= BOARD_BTN_DOWN;
    }
    return pressed;
}

static int s_led_pct = 100; // Nachtmodus: Helligkeit in Prozent, vom Server
static volatile bool s_led_off; // Station: Ring ganz aus, der Rand des Displays zeigt den Zustand (vom Pi)

static uint8_t dim(uint8_t v)
{
    if (s_led_off) {
        return 0;
    }
    uint8_t d = (uint8_t)(v * s_led_pct / 100);
    return (v > 0 && d == 0) ? 1 : d; // gedimmt, aber nicht ganz aus
}

void board_led_dim(int percent)
{
    s_led_pct = percent < 1 ? 1 : (percent > 100 ? 100 : percent);
}

void board_led_off(bool off)
{
    s_led_off = off;
}

int board_led_level(void)
{
    return s_led_pct;
}

void board_led_set(int index, uint8_t r, uint8_t g, uint8_t b)
{
    if (s_led && index >= 0 && index < BOARD_LED_COUNT) {
        led_strip_set_pixel(s_led, index, dim(r), dim(g), dim(b));
    }
}

void board_led_show(void)
{
    if (s_led) {
        led_strip_refresh(s_led);
    }
}

void board_led_fill(uint8_t r, uint8_t g, uint8_t b)
{
    for (int i = 0; i < BOARD_LED_COUNT; i++) {
        board_led_set(i, r, g, b);
    }
    board_led_show();
}
