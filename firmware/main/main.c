// ida-board: Ohr und Mund für ida-server.
//
// Ablauf: WLAN → WebSocket zum Server → auf das Wake-Word hören. Nach dem Wort (oder der mittleren Taste)
// geht das echo-gefilterte Mikrofon zum Server, bis der Server "idle" meldet. Die Antwort kommt als PCM
// zurück und wird abgespielt. Gesprächslogik, Timer und Einstellungen liegen alle auf dem Server.
#include <stdio.h>
#include <string.h>
#include "audio_in.h"
#include "board.h"
#include "cJSON.h"
#include "esp_log.h"
#include "esp_system.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "link.h"
#include "net.h"
#include "nvs_flash.h"
#include "player.h"
#include "settings.h"
#include "usbcfg.h"
#include "wake.h"

static const char *TAG = "ida";

#define LOCAL_WAKE_MS 4000      // so lange streamen, bis der Server das Gespräch bestätigt
#define LONG_PRESS_MS 1000      // Mitte lang: stumm
#define SETUP_PRESS_MS 8000     // Mitte sehr lang: Setup-Hotspot
#define FIRST_WIFI_WAIT_MS 120000 // neue Einstellungen, WLAN klappt nicht: zurück ins Setup
#define LED_LEVEL 40
#define WIFI_KICK_MS 45000       // so lange ohne WLAN: Verbindung neu anstoßen
#define OFFLINE_RESTART_MS 180000 // so lange ohne Server: Board neu starten (letzte Rettung, alles kommt vom Server)

typedef enum { ST_IDLE, ST_MUTED, ST_CONNECTING, ST_LISTENING, ST_TALKING, ST_RINGING } server_state_t;

static volatile server_state_t s_state = ST_IDLE;
static volatile bool s_muted;
static volatile int64_t s_local_wake_until;
static volatile int s_volume = 70;
static volatile int64_t s_show_volume_until;
static volatile bool s_speech; // Server erkennt gerade Sprechen (Pegel über seiner Schwelle)

static int64_t now_ms(void)
{
    return esp_timer_get_time() / 1000;
}

static bool server_active(void)
{
    return s_state == ST_CONNECTING || s_state == ST_LISTENING || s_state == ST_TALKING;
}

static void send_button(const char *action)
{
    char buf[64];
    snprintf(buf, sizeof(buf), "{\"type\":\"button\",\"action\":\"%s\"}", action);
    link_send_json(buf);
}

// Wake-Word oder Taste: sofort streamen (nicht auf den Server warten, sonst fehlen die ersten Worte)
static void start_talking(void)
{
    if (s_muted || !link_connected()) {
        return;
    }
    s_local_wake_until = now_ms() + LOCAL_WAKE_MS;
    audio_in_set_streaming(true);
    link_send_json("{\"type\":\"wake\"}");
}

static void on_wake(void)
{
    start_talking();
}

// Mikrofon in 20-ms-Blöcken (320 Samples) zum Server, wie im Protokoll beschrieben (die AFE liefert 32-ms-Blöcke)
static void on_mic(const int16_t *pcm, size_t samples)
{
    static int16_t block[BOARD_RATE / 50];
    static size_t fill;
    while (samples > 0) {
        size_t n = sizeof(block) / sizeof(block[0]) - fill;
        if (n > samples) {
            n = samples;
        }
        memcpy(block + fill, pcm, n * sizeof(int16_t));
        fill += n;
        pcm += n;
        samples -= n;
        if (fill == sizeof(block) / sizeof(block[0])) {
            link_send_pcm(block, fill);
            fill = 0;
        }
    }
}

static void set_volume(int v)
{
    s_volume = v < 0 ? 0 : (v > 100 ? 100 : v);
    board_set_volume(s_volume);
}

static void on_text(const char *json, size_t len)
{
    cJSON *m = cJSON_ParseWithLength(json, len);
    if (!m) {
        return;
    }
    const char *type = cJSON_GetStringValue(cJSON_GetObjectItem(m, "type"));
    if (!type) {
        cJSON_Delete(m);
        return;
    }
    if (strcmp(type, "welcome") == 0) {
        cJSON *v = cJSON_GetObjectItem(m, "volume");
        if (cJSON_IsNumber(v)) {
            set_volume(v->valueint);
        }
        s_muted = cJSON_IsTrue(cJSON_GetObjectItem(m, "muted"));
        cJSON *wl = cJSON_GetObjectItem(m, "wake_level");
        if (cJSON_IsNumber(wl)) {
            wake_set_level(wl->valueint);
        }
        const char *room = cJSON_GetStringValue(cJSON_GetObjectItem(m, "room"));
        ESP_LOGI(TAG, "Raum: %s", room ? room : "?");
    } else if (strcmp(type, "state") == 0) {
        const char *st = cJSON_GetStringValue(cJSON_GetObjectItem(m, "state"));
        if (st) {
            server_state_t n = ST_IDLE;
            if (strcmp(st, "muted") == 0) {
                n = ST_MUTED;
            } else if (strcmp(st, "connecting") == 0) {
                n = ST_CONNECTING;
            } else if (strcmp(st, "listening") == 0) {
                n = ST_LISTENING;
            } else if (strcmp(st, "talking") == 0) {
                n = ST_TALKING;
            } else if (strcmp(st, "ringing") == 0) {
                n = ST_RINGING; // Wecker/Timer: Wake-Word bleibt an, Mikrofon zu (wie idle)
            }
            s_state = n;
            s_muted = n == ST_MUTED;
            if (n == ST_IDLE || n == ST_MUTED || n == ST_RINGING) {
                s_local_wake_until = 0; // Gespräch vorbei: Mikrofon zu
                s_speech = false;
            }
        }
    } else if (strcmp(type, "speech") == 0) {
        s_speech = cJSON_IsTrue(cJSON_GetObjectItem(m, "on"));
    } else if (strcmp(type, "stop") == 0) {
        player_flush();
    } else if (strcmp(type, "wake") == 0) {
        cJSON *wl = cJSON_GetObjectItem(m, "level");
        if (cJSON_IsNumber(wl)) {
            wake_set_level(wl->valueint);
        }
    } else if (strcmp(type, "volume") == 0) {
        cJSON *v = cJSON_GetObjectItem(m, "value");
        if (cJSON_IsNumber(v)) {
            set_volume(v->valueint);
            s_show_volume_until = now_ms() + 1500;
        }
    }
    cJSON_Delete(m);
}

static void on_link(bool connected)
{
    if (!connected) {
        s_state = ST_IDLE;
        s_local_wake_until = 0;
        s_speech = false;
        player_flush();
    }
}

// ---------------------------------------------------------------------------------------------
// Tasten

// Ohne Gespräch startet jede Taste eins, genau wie das Wake-Word (stumm: erst wieder einschalten).
// Im Gespräch: lauter/leiser ändern die Lautstärke, Mitte und BOOT beenden es.
// Ohne Server gehen lauter/leiser direkt am Board.
static void on_short(uint32_t btn)
{
    bool online = link_connected();
    bool volume_btn = btn == BOARD_BTN_UP || btn == BOARD_BTN_DOWN;
    bool up = btn == BOARD_BTN_UP;
    if (!online) {
        if (volume_btn) {
            set_volume(s_volume + (up ? 10 : -10));
            s_show_volume_until = now_ms() + 1500;
        }
    } else if (server_active() || now_ms() < s_local_wake_until) {
        if (volume_btn) {
            send_button(up ? "volume_up" : "volume_down"); // Server merkt sich die Lautstärke und schickt sie zurück
        } else {
            s_local_wake_until = 0;
            player_flush();
            send_button("stop");
        }
    } else if (s_muted) {
        send_button("unmute");
        s_muted = false;
    } else {
        start_talking();
    }
}

static void on_long(uint32_t btn)
{
    if (btn == BOARD_BTN_MAIN) {
        s_muted = !s_muted;
        send_button(s_muted ? "mute" : "unmute");
        if (s_muted) {
            s_local_wake_until = 0;
        }
    }
}

static void buttons_poll(void)
{
    static uint32_t last;
    static int64_t since[4];
    static bool long_done[4];
    uint32_t now = board_buttons();
    const uint32_t bits[4] = {BOARD_BTN_UP, BOARD_BTN_MAIN, BOARD_BTN_DOWN, BOARD_BTN_BOOT};
    int64_t t = now_ms();
    for (int i = 0; i < 4; i++) {
        bool down = now & bits[i];
        bool was = last & bits[i];
        if (down && !was) {
            since[i] = t;
            long_done[i] = false;
        } else if (down && was) {
            if (!long_done[i] && t - since[i] >= LONG_PRESS_MS) {
                long_done[i] = true;
                on_long(bits[i]);
            }
            if (bits[i] == BOARD_BTN_MAIN && t - since[i] >= SETUP_PRESS_MS) {
                ESP_LOGW(TAG, "Setup angefordert");
                settings_set_flag("setup", true);
                board_led_fill(LED_LEVEL, 0, LED_LEVEL);
                vTaskDelay(pdMS_TO_TICKS(300));
                esp_restart();
            }
        } else if (!down && was && !long_done[i]) {
            on_short(bits[i]);
        }
    }
    last = now;
}

// ---------------------------------------------------------------------------------------------
// LED-Ring

// Fehler am Ring (Tabelle im README):
//   rot langsam = WLAN nicht gefunden · rot schnell = WLAN-Passwort falsch · orange langsam = WLAN verbindet/verloren
//   gelb langsam = Server verbindet · gelb schnell = Server/Internet nicht erreichbar · gelb doppelt = Server lässt nicht rein
//   weiß langsam = Board-Speicher voll
static void show_problem(int64_t t)
{
    bool slow = (t / 700) % 2 == 0;       // 0,7 s an, 0,7 s aus
    bool fast = (t / 150) % 2 == 0;       // 0,15 s an/aus
    int p = (int)(t % 1600);              // doppelt: zweimal kurz, dann Pause
    bool twice = p < 150 || (p >= 300 && p < 450);
    uint8_t r = 0, g = 0, b = 0;
    bool on = slow;
    if (!net_connected()) {
        switch (net_problem()) {
        case NET_NO_AP: r = LED_LEVEL; break;
        case NET_AUTH: r = LED_LEVEL; on = fast; break;
        default: r = LED_LEVEL; g = LED_LEVEL / 3; break;
        }
    } else {
        switch (link_problem()) {
        case LINK_UNREACHABLE: r = LED_LEVEL; g = LED_LEVEL; on = fast; break;
        case LINK_REJECTED: r = LED_LEVEL; g = LED_LEVEL; on = twice; break;
        case LINK_NO_MEMORY: r = g = b = LED_LEVEL; break;
        default: r = LED_LEVEL; g = LED_LEVEL; break;
        }
    }
    if (on) {
        board_led_fill(r, g, b);
    } else {
        board_led_fill(0, 0, 0);
    }
}

static void leds_update(void)
{
    int64_t t = now_ms();
    if (t < s_show_volume_until) {
        int lit = (s_volume * BOARD_LED_COUNT + 50) / 100;
        for (int i = 0; i < BOARD_LED_COUNT; i++) {
            uint8_t v = i < lit ? LED_LEVEL : 0;
            board_led_set(i, v, v, v);
        }
        board_led_show();
        return;
    }
    if (!net_connected() || !link_connected()) {
        show_problem(t);
        return;
    }
    if (s_muted) {
        board_led_fill(LED_LEVEL / 2, 0, 0);
        return;
    }
    server_state_t st = s_state;
    if (st == ST_IDLE && t < s_local_wake_until) {
        st = ST_CONNECTING;
    }
    if (st == ST_RINGING) { // türkis blinkend: Wecker/Timer klingelt, „Computer“ macht ihn aus
        bool on = (t / 250) % 2 == 0;
        board_led_fill(0, on ? LED_LEVEL : 0, on ? LED_LEVEL : 0);
    } else if (st == ST_TALKING) { // grün pulsierend: IDA spricht
        int phase = (t / 20) % 100;
        int v = phase < 50 ? phase : 100 - phase;
        board_led_fill(0, (uint8_t)(LED_LEVEL / 4 + v * LED_LEVEL / 70), 0);
    } else if (st != ST_IDLE && s_speech) { // blau: der Server hört gerade Sprechen
        board_led_fill(0, 0, LED_LEVEL);
    } else {
        board_led_fill(0, 0, 0);
    }
}

// ---------------------------------------------------------------------------------------------

static void init_nvs(void)
{
    esp_err_t err = nvs_flash_init();
    if (err == ESP_ERR_NVS_NO_FREE_PAGES || err == ESP_ERR_NVS_NEW_VERSION_FOUND) {
        nvs_flash_erase();
        nvs_flash_init();
    }
}

void app_main(void)
{
    init_nvs();
    usbcfg_start(); // vor dem Setup: Einstellungen per USB-Kabel gehen auch beim ersten Start
    if (board_init() != ESP_OK) {
        ESP_LOGE(TAG, "Hardware-Start fehlgeschlagen");
    }

    settings_t s;
    settings_load(&s);
    bool setup = settings_flag("setup") || !settings_complete(&s) || (board_buttons() & BOARD_BTN_MAIN);
    if (setup) {
        settings_set_flag("setup", false);
        board_led_fill(LED_LEVEL, 0, LED_LEVEL); // lila: Setup
        net_setup_portal(&s);                     // kehrt nicht zurück
    }

    player_start();
    if (!audio_in_start(on_wake, on_mic)) {
        ESP_LOGE(TAG, "Mikrofon-Kette fehlt, nur Tasten");
    }
    ESP_LOGI(TAG, "Board %s, Wake-Word: %s", settings_board_id(), audio_in_wake_name());

    board_led_fill(LED_LEVEL, LED_LEVEL / 3, 0);
    bool ok = net_connect(&s, settings_flag("wifi_ok") ? 15000 : FIRST_WIFI_WAIT_MS);
    if (ok) {
        settings_set_flag("wifi_ok", true);
    } else if (!settings_flag("wifi_ok")) {
        // Neue Einstellungen und nie verbunden: wohl Tippfehler im Passwort → zurück ins Setup
        ESP_LOGW(TAG, "WLAN \"%s\" geht nicht, zurück ins Setup", s.ssid);
        settings_set_flag("setup", true);
        esp_restart();
    }
    link_start(&s, audio_in_wake_name(), on_text, player_push, on_link);

    int tick = 0;
    int64_t online_at = now_ms(), wifi_at = now_ms();
    for (;;) {
        // Wächter: Verbindung hängt fest (schwaches WLAN, Internet weg) → erst WLAN anstoßen, dann neu starten
        int64_t t = now_ms();
        if (net_connected()) {
            wifi_at = t;
        } else if (t - wifi_at > WIFI_KICK_MS) {
            net_kick();
            wifi_at = t;
        }
        if (link_connected()) {
            online_at = t;
        } else if (t - online_at > OFFLINE_RESTART_MS) {
            ESP_LOGW(TAG, "seit %d s ohne Server, Neustart", OFFLINE_RESTART_MS / 1000);
            esp_restart();
        }
        // Mikrofon offen, solange der Server ein Gespräch führt oder kurz nach dem eigenen Wake-Word
        bool stream = link_connected() && !s_muted && (server_active() || now_ms() < s_local_wake_until);
        audio_in_set_streaming(stream);
        audio_in_set_wake_enabled(!s_muted);
        if (tick % 2 == 0) {
            buttons_poll(); // alle 40 ms (I2C)
        }
        leds_update();
        if (tick % 250 == 0 && link_connected()) { // alle 5 s: Pegel, WLAN und Laufzeit an den Server (Fehlersuche)
            char stats[384];
            audio_in_stats_json(stats, 256);
            // Laufzeit und Reset-Grund zeigen, ob das Board neu gestartet ist oder nur die Verbindung weg war
            size_t n = strlen(stats) - 1; // schließende Klammer ersetzen
            snprintf(stats + n, sizeof(stats) - n, ",\"rssi\":%d,\"uptime_s\":%lld,\"reset\":%d}", net_rssi(),
                     (long long)(now_ms() / 1000), (int)esp_reset_reason());
            link_send_json(stats);
        }
        tick++;
        vTaskDelay(pdMS_TO_TICKS(20));
    }
}
