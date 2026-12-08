// ida-board: Ohr und Mund für ida-server.
//
// Ablauf: WLAN → WebSocket zum Server → auf das Wake-Word hören. Nach dem Wort (oder der mittleren Taste)
// geht das echo-gefilterte Mikrofon zum Server, bis der Server "idle" meldet. Die Antwort kommt als PCM
// zurück und wird abgespielt. Gesprächslogik, Timer und Einstellungen liegen alle auf dem Server.
#include <math.h>
#include <stdio.h>
#include <string.h>
#include "audio_in.h"
#include "board.h"
#include "cJSON.h"
#include "esp_attr.h"
#include "esp_log.h"
#include "esp_system.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "link.h"
#include "linkusb.h"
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
// Auto-Lautstärke (siehe voice_gain): Referenz-Sprechlautstärke, ab der nichts geändert wird, und Grenzen des Faktors
#define VOICE_REF_RMS 1500.0f
#define VOICE_MIN_RMS 250
#define VOICE_MIN_BLOCKS 10
#define VOICE_GAIN_MIN 0.6f
#define VOICE_GAIN_MAX 1.5f
#define WIFI_KICK_MS 45000       // so lange ohne WLAN: Verbindung neu anstoßen
#define OFFLINE_RESTART_MS 180000 // so lange ohne Server: Board neu starten (letzte Rettung, alles kommt vom Server)
#define PROBLEM_AFTER_MS 15000   // so lange „verbindet“ ohne Erfolg: als Fehler (rot) zeigen

typedef enum { ST_IDLE, ST_MUTED, ST_CONNECTING, ST_LISTENING, ST_TALKING, ST_RINGING } server_state_t;

static volatile server_state_t s_state = ST_IDLE;
static volatile bool s_muted;
static volatile int64_t s_local_wake_until;
static volatile int s_volume = 70;
// Auto-Lautstärke: Wie laut du sprichst, verrät grob die Entfernung. Leise/weit weg → IDA lauter, nah/laut → leiser.
static volatile uint32_t s_voice_sum;   // Summe der Block-RMS-Werte deiner Sprache in diesem Satz
static volatile uint32_t s_voice_count; // Anzahl dieser Blöcke (je 20 ms)
static volatile int64_t s_show_volume_until;
static volatile bool s_speech; // Server erkennt gerade Sprechen (Pegel über seiner Schwelle)
static volatile bool s_heard;  // in diesem Gespräch wurde Sprechen erkannt, die Antwort kommt noch (= IDA denkt nach)
static volatile int64_t s_timer_end;   // nächster Timer läuft ab (now_ms), 0 = keiner
static volatile int64_t s_timer_total; // seine ganze Dauer in ms

// Was der Ring gerade zeigt (für das Display am Pi, über USB): idle, listening, speech, thinking, talking, ringing,
// muted, connecting, offline, volume, setup
static const char *volatile s_ring = "connecting";

static int64_t now_ms(void)
{
    return esp_timer_get_time() / 1000;
}

// Netz da? Bei Ton über den Pi (USB) braucht das Board kein eigenes WLAN.
static bool net_ok(void)
{
    return lu_active() || net_connected();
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

// Messton der Station gehört (Songtext-Abgleich)
static void on_heard(int ago_ms)
{
    char buf[48];
    snprintf(buf, sizeof(buf), "{\"type\":\"heard\",\"ago_ms\":%d}", ago_ms);
    link_send_json(buf);
}

// „Stella stopp“: bricht ab, was gerade läuft – Antwort, Gespräch, Musik, Wecker (der Server pausiert auch Spotify)
static void on_stop_word(void)
{
    s_local_wake_until = 0;
    player_flush();
    if (link_connected()) {
        send_button("stopword");
    }
}

// Mikrofon in 20-ms-Blöcken (320 Samples) zum Server, wie im Protokoll beschrieben (die AFE liefert 32-ms-Blöcke)
static void voice_measure(const int16_t *pcm, size_t samples)
{
    if (samples == 0 || s_state == ST_TALKING) { // IDAs Antwort (Echo-Reste) nicht mitmessen
        return;
    }
    uint64_t sq = 0;
    for (size_t i = 0; i < samples; i++) {
        sq += (int32_t)pcm[i] * pcm[i];
    }
    uint32_t rms = (uint32_t)sqrtf((float)sq / (float)samples);
    if (rms >= VOICE_MIN_RMS) { // nur Sprache, kein Rauschen
        s_voice_sum += rms;
        s_voice_count++;
    }
}

// Lautstärke-Faktor aus deiner Sprechlautstärke, 1.0 = normal. Leise gesprochen (weit weg) → größer.
static float voice_gain(void)
{
    uint32_t n = s_voice_count;
    if (n < VOICE_MIN_BLOCKS) {
        return 1.0f;
    }
    float rms = (float)s_voice_sum / (float)n;
    float g = powf(VOICE_REF_RMS / rms, 0.6f);
    return g < VOICE_GAIN_MIN ? VOICE_GAIN_MIN : (g > VOICE_GAIN_MAX ? VOICE_GAIN_MAX : g);
}

static void apply_auto_volume(bool talking)
{
    int v = s_volume;
    if (talking) {
        float g = voice_gain();
        v = (int)(s_volume * g + 0.5f);
        ESP_LOGI(TAG, "Auto-Lautstärke: Stimme rms %u (%u Blöcke) -> Faktor %.2f, Lautstärke %d",
                 s_voice_count ? (unsigned)(s_voice_sum / s_voice_count) : 0, (unsigned)s_voice_count, g, v);
        s_voice_sum = 0;
        s_voice_count = 0;
    }
    board_set_volume(v < 0 ? 0 : (v > 100 ? 100 : v));
}

static void on_mic(const int16_t *pcm, size_t samples)
{
    voice_measure(pcm, samples);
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
        cJSON *ll = cJSON_GetObjectItem(m, "led_level");
        if (cJSON_IsNumber(ll)) {
            board_led_dim(ll->valueint);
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
            if (n != s_state) {
                apply_auto_volume(n == ST_TALKING);
            }
            s_state = n;
            if (n != ST_CONNECTING && n != ST_LISTENING) {
                s_heard = false; // spricht IDA oder ist das Gespräch zu: das Nachdenken ist vorbei
            }
            s_muted = n == ST_MUTED;
            if (n == ST_IDLE || n == ST_MUTED || n == ST_RINGING) {
                s_local_wake_until = 0; // Gespräch vorbei: Mikrofon zu
                s_speech = false;
            }
        }
    } else if (strcmp(type, "speech") == 0) {
        s_speech = cJSON_IsTrue(cJSON_GetObjectItem(m, "on"));
        if (s_speech) {
            s_heard = true;
        }
    } else if (strcmp(type, "listen") == 0) {
        cJSON *ms = cJSON_GetObjectItem(m, "ms");
        audio_in_listen(cJSON_IsNumber(ms) ? ms->valueint : 5000);
    } else if (strcmp(type, "stop") == 0) {
        player_flush();
    } else if (strcmp(type, "wake") == 0) {
        cJSON *wl = cJSON_GetObjectItem(m, "level");
        if (cJSON_IsNumber(wl)) {
            wake_set_level(wl->valueint);
        }
    } else if (strcmp(type, "led") == 0) {
        cJSON *ll = cJSON_GetObjectItem(m, "level");
        if (cJSON_IsNumber(ll)) {
            board_led_dim(ll->valueint); // Nachtmodus: Ring dunkler
        }
        cJSON *off = cJSON_GetObjectItem(m, "off"); // nur von der Station: Ring ganz aus
        if (cJSON_IsBool(off)) {
            board_led_off(cJSON_IsTrue(off));
        }
    } else if (strcmp(type, "timer") == 0) {
        // Restzeit vom Server (er hat die Uhr); der Ring zählt ab hier selbst herunter
        cJSON *l = cJSON_GetObjectItem(m, "left");
        cJSON *tt = cJSON_GetObjectItem(m, "total");
        double left = cJSON_IsNumber(l) ? l->valuedouble : 0;
        double total = cJSON_IsNumber(tt) ? tt->valuedouble : 0;
        if (left > 0) {
            if (total < left) {
                total = left;
            }
            s_timer_total = (int64_t)(total * 1000);
            s_timer_end = now_ms() + (int64_t)(left * 1000);
        } else {
            s_timer_end = 0;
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
        s_heard = false;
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

// Rot heißt immer Fehler, sonst ist nichts rot. Die Zahl der LEDs sagt, was los ist, das Tempo, wer etwas tun muss
// (Tabelle im README):
//   1 langsam = WLAN nicht gefunden oder weg · 1 schnell = WLAN-Passwort falsch
//   2 langsam = Server oder Internet nicht erreichbar · 3 schnell = Server lässt das Board nicht rein (Adresse/Schlüssel)
//   4 langsam = Board-Speicher voll
// Langsam: das Board versucht es weiter. Schnell: eine Einstellung ist falsch.
// Nur „verbindet gerade“ ohne Fehler: ein weißer Punkt läuft im Kreis, erst nach PROBLEM_AFTER_MS wird es rot.
static void show_problem(int64_t t, int64_t since)
{
    int count = 0;
    bool fast = false;
    if (!net_ok()) {
        switch (net_problem()) {
        case NET_NO_AP: count = 1; break;
        case NET_AUTH: count = 1; fast = true; break;
        default: count = t - since >= PROBLEM_AFTER_MS ? 1 : 0; break;
        }
    } else {
        switch (link_problem()) {
        case LINK_UNREACHABLE: count = 2; break;
        case LINK_REJECTED: count = 3; fast = true; break;
        case LINK_NO_MEMORY: count = 4; break;
        default: count = t - since >= PROBLEM_AFTER_MS ? 2 : 0; break;
        }
    }
    s_ring = count == 0 ? "connecting" : "offline";
    if (count == 0) { // verbindet gerade: weißer Lauf-Punkt
        int pos = (int)((t / 200) % BOARD_LED_COUNT);
        for (int i = 0; i < BOARD_LED_COUNT; i++) {
            uint8_t v = i == pos ? LED_LEVEL / 3 : 0;
            board_led_set(i, v, v, v);
        }
        board_led_show();
        return;
    }
    bool on = fast ? (t / 150) % 2 == 0 : (t / 700) % 2 == 0; // schnell 0,15 s, langsam 0,7 s an/aus
    for (int i = 0; i < BOARD_LED_COUNT; i++) {
        board_led_set(i, on && i < count ? LED_LEVEL : 0, 0, 0);
    }
    board_led_show();
}

// Timer-Countdown: ein leuchtender Bogen dreht sich um den Ring. Anfangs ist er fast der ganze Ring und dreht sich
// ganz langsam, mit der ablaufenden Zeit wird er kürzer und schneller. Zum Schluss dreht sich nur noch eine einzige
// LED sehr schnell. Der Bogen hat weiche Kanten (Helligkeit je nach Überdeckung der LED).
// Liefert false, wenn kein Timer läuft.
static bool show_timer(int64_t t, uint8_t r, uint8_t g, uint8_t b)
{
    static int64_t last_t;
    static float phase; // Kopf des Bogens in LED-Einheiten (0..BOARD_LED_COUNT)
    int64_t end = s_timer_end, total = s_timer_total;
    if (end == 0 || total <= 0 || t >= end) {
        last_t = 0;
        return false;
    }
    float frac = (float)(end - t) / (float)total; // Restzeit 1..0
    if (frac > 1.0f) {
        frac = 1.0f;
    }
    float dt = last_t ? (float)(t - last_t) / 1000.0f : 0.0f;
    last_t = t;
    float inv = 1.0f - frac;
    float rps = 0.12f + 1.6f * inv * inv * inv; // Umdrehungen pro Sekunde
    if (frac < 0.15f) {
        rps += 3.5f * (0.15f - frac) / 0.15f;      // ganz am Ende: eine LED rast herum
    }
    phase += rps * dt * BOARD_LED_COUNT;
    while (phase >= BOARD_LED_COUNT) {
        phase -= BOARD_LED_COUNT;
    }
    float len = frac * BOARD_LED_COUNT; // Länge des Bogens in LEDs, mindestens eine
    if (len < 1.0f) {
        len = 1.0f;
    }
    for (int i = 0; i < BOARD_LED_COUNT; i++) {
        float d = phase - ((float)i + 0.5f) + 0.5f; // Abstand hinter dem Kopf
        while (d < 0) {
            d += BOARD_LED_COUNT;
        }
        while (d >= BOARD_LED_COUNT) {
            d -= BOARD_LED_COUNT;
        }
        d -= 0.5f;
        float tail = len - d + 0.5f;  // Ende des Bogens
        float head = d + 0.5f;        // Anfang des Bogens
        float v = tail < head ? tail : head;
        v = v < 0 ? 0 : (v > 1 ? 1 : v);
        board_led_set(i, (uint8_t)(r * v), (uint8_t)(g * v), (uint8_t)(b * v));
    }
    board_led_show();
    return true;
}

// Nachdenken: ein orangefarbener Punkt mit Schweif läuft weich im Kreis um den Ring (kein Blinken).
static void show_thinking(int64_t t)
{
    const int turn_ms = 1100;                                    // eine Runde
    float pos = (float)(t % turn_ms) * BOARD_LED_COUNT / turn_ms; // Position des Punkts in LED-Einheiten
    for (int i = 0; i < BOARD_LED_COUNT; i++) {
        float d = pos - (float)i;                                 // Abstand hinter dem Punkt
        if (d < 0) {
            d += BOARD_LED_COUNT;
        }
        float v = d < 3.0f ? (1.0f - d / 3.0f) : 0.0f;            // Schweif über gut 3 LEDs
        v = 0.08f + 0.92f * v * v;                                // dünnes Grundleuchten, damit der Ring nie ganz dunkel ist
        board_led_set(i, (uint8_t)(LED_LEVEL * v), (uint8_t)(LED_LEVEL * v * 0.4f), 0);
    }
    board_led_show();
}

// Zuhören: blau, langsam atmend (ca. 2 s) = das Mikrofon ist offen, du kannst sprechen. Sobald der Server Sprache erkennt,
// leuchtet der Ring dauerhaft blau. Gilt nach dem Wake-Wort und auch, wenn IDA nach einer Frage auf deine Antwort wartet.
static void show_listening(int64_t t)
{
    int phase = (int)((t / 20) % 100); // 100 * 20 ms = 2 s
    int v = phase < 50 ? phase : 100 - phase; // 0..50..0
    board_led_fill(0, 0, (uint8_t)(LED_LEVEL / 6 + v * LED_LEVEL / 90));
}

static void leds_update(void)
{
    static int64_t offline_since;
    int64_t t = now_ms();
    bool online = net_ok() && link_connected();
    if (online || offline_since == 0) {
        offline_since = t;
    }
    if (t < s_show_volume_until) {
        s_ring = "volume";
        int lit = (s_volume * BOARD_LED_COUNT + 50) / 100;
        for (int i = 0; i < BOARD_LED_COUNT; i++) {
            uint8_t v = i < lit ? LED_LEVEL : 0;
            board_led_set(i, v, v, v);
        }
        board_led_show();
        return;
    }
    if (!online) {
        show_problem(t, offline_since);
        return;
    }
    server_state_t st = s_state;
    if (st == ST_IDLE && t < s_local_wake_until) {
        st = ST_CONNECTING;
    }
    if (st == ST_RINGING) { // türkis blinkend: Wecker/Timer klingelt, „Computer“ macht ihn aus
        s_ring = "ringing";
        bool on = (t / 250) % 2 == 0;
        board_led_fill(0, on ? LED_LEVEL : 0, on ? LED_LEVEL : 0);
    } else if (st == ST_TALKING) { // grün pulsierend: IDA spricht
        s_ring = "talking";
        int phase = (t / 20) % 100;
        int v = phase < 50 ? phase : 100 - phase;
        board_led_fill(0, (uint8_t)(LED_LEVEL / 4 + v * LED_LEVEL / 70), 0);
    } else if ((st == ST_CONNECTING || st == ST_LISTENING) && s_heard && !s_speech) { // orange kreisend: IDA denkt nach
        s_ring = "thinking";
        show_thinking(t);
    } else if (st != ST_IDLE && st != ST_MUTED && s_speech) { // blau: der Server hört gerade Sprechen
        s_ring = "speech";
        board_led_fill(0, 0, LED_LEVEL);
    } else if (st == ST_CONNECTING || st == ST_LISTENING) { // blau atmend: das Mikrofon ist offen, sprich jetzt
        s_ring = "listening";
        show_listening(t);
    } else if (s_muted) { // gelb: stumm (läuft ein Timer, zählt er in Gelb herunter)
        s_ring = "muted";
        if (!show_timer(t, LED_LEVEL / 2, LED_LEVEL / 2, 0)) {
            board_led_fill(LED_LEVEL / 3, LED_LEVEL / 3, 0);
        }
    } else {
        s_ring = "idle"; // läuft ein Timer, zeigt das Display ihn dazu (timer_left_ms)
        if (!show_timer(t, 0, LED_LEVEL, LED_LEVEL)) { // türkis: Timer läuft
            board_led_fill(0, 0, 0);
        }
    }
}

// Zustand des Rings über USB an den Pi (Display): bei jeder Änderung und alle 5 s. Ohne Pi geht die Zeile verloren.
static void ring_report(void)
{
    static const char *last;
    static int64_t last_end, last_t;
    static int last_level = -1, last_volume = -1;
    int64_t t = now_ms();
    const char *mode = s_ring;
    int64_t end = s_timer_end;
    int level = board_led_level();
    int volume = s_volume;
    if (mode == last && end == last_end && level == last_level && volume == last_volume && t - last_t < 5000) {
        return;
    }
    last = mode;
    last_end = end;
    last_level = level;
    last_volume = volume;
    last_t = t;
    long long left = end > t ? (long long)(end - t) : 0;
    char buf[200];
    snprintf(buf, sizeof(buf),
             "{\"type\":\"ring\",\"mode\":\"%s\",\"level\":%d,\"volume\":%d,\"timer_left_ms\":%lld,\"timer_total_ms\":%lld}",
             mode, level, volume, left, left ? (long long)s_timer_total : 0LL);
    usbcfg_event(buf);
}

// Start-Wächter: Hängt das Anlegen der Mikrofon-Kette (esp-sr), startet das Board neu. Nach zwei Hängern in Folge
// startet es einmal ohne Mikrofon (nur Tasten), damit WLAN und Server trotzdem laufen und man es aus der Ferne sieht.
#define BOOT_MAGIC 0x1DA5B007u
#define AUDIO_START_TIMEOUT_US (25 * 1000 * 1000)
static RTC_NOINIT_ATTR uint32_t s_boot_magic;
static RTC_NOINIT_ATTR uint32_t s_audio_hangs;

static void audio_hang(void *arg)
{
    s_audio_hangs++; // kein Log hier: der Neustart darf an nichts hängen; gemeldet wird beim nächsten Start
    esp_restart();
}

static bool audio_start_guarded(void)
{
    if (s_boot_magic != BOOT_MAGIC) { // Einschalten: RTC-Speicher ist zufällig
        s_boot_magic = BOOT_MAGIC;
        s_audio_hangs = 0;
    }
    if (s_audio_hangs > 0) {
        ESP_LOGW(TAG, "Mikrofon-Kette hing beim letzten Start (%u. Mal in Folge)", (unsigned)s_audio_hangs);
    }
    if (s_audio_hangs >= 2) {
        ESP_LOGE(TAG, "Mikrofon-Kette hing zweimal beim Start: dieses Mal ohne Mikrofon (nur Tasten)");
        s_audio_hangs = 0; // beim nächsten Neustart wieder versuchen
        return false;
    }
    esp_timer_handle_t guard = NULL;
    const esp_timer_create_args_t args = {.callback = audio_hang, .name = "audio_guard"};
    if (esp_timer_create(&args, &guard) == ESP_OK) {
        esp_timer_start_once(guard, AUDIO_START_TIMEOUT_US);
    }
    bool ok = audio_in_start(on_wake, on_mic);
    if (guard) {
        esp_timer_stop(guard);
        esp_timer_delete(guard);
    }
    s_audio_hangs = 0;
    return ok;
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
    // Ton über den Pi: WLAN und Server braucht das Board nicht, ins Setup nur auf Tastendruck
    bool setup = settings_flag("setup") || (!lu_active() && !settings_complete(&s)) || (board_buttons() & BOARD_BTN_MAIN);
    if (setup) {
        settings_set_flag("setup", false);
        board_led_fill(LED_LEVEL, 0, LED_LEVEL); // lila: Setup
        usbcfg_event("{\"type\":\"ring\",\"mode\":\"setup\"}");
        net_setup_portal(&s);                     // kehrt nicht zurück
    }

    player_start();
    audio_in_set_stop_cb(on_stop_word);
    audio_in_set_heard_cb(on_heard);
    if (!audio_start_guarded()) {
        ESP_LOGE(TAG, "Mikrofon-Kette fehlt, nur Tasten");
    }
    ESP_LOGI(TAG, "Board %s, Wake-Word: %s", settings_board_id(), audio_in_wake_name());

    board_led_fill(0, 0, 0);
    board_led_set(0, LED_LEVEL / 3, LED_LEVEL / 3, LED_LEVEL / 3); // weiß: verbindet (rot nur bei Fehlern)
    board_led_show();
    bool ok = lu_active() || net_connect(&s, settings_flag("wifi_ok") ? 15000 : FIRST_WIFI_WAIT_MS);
    if (lu_active()) {
        // kein WLAN: der Pi reicht alles weiter
    } else if (ok) {
        settings_set_flag("wifi_ok", true);
    } else if (settings_flag("via_pi")) {
        ESP_LOGW(TAG, "WLAN-Notbetrieb: \"%s\" geht (noch) nicht, versuche weiter", s.ssid); // kein Setup, der Pi kommt wieder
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
        if (net_ok()) {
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
        ring_report();
        if (tick % 250 == 0 && link_connected()) { // alle 5 s: Pegel, WLAN und Laufzeit an den Server (Fehlersuche)
            char stats[448];
            audio_in_stats_json(stats, 320);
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
