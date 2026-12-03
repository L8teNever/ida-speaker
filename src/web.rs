//! Einstellungs-Website auf Port 8080: Einrichtung, Status, Geräte, Wake-Word, Cloudflare und Tests.
//! Geschützt mit einem Passwort, das beim ersten Öffnen festgelegt wird.

use crate::audio::{self, Beep};
use crate::state::{App, Command, Phase, now_s};
use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::Router;
use axum::extract::{Json, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const INDEX: &str = include_str!("../web/index.html");
const COOKIE: &str = "ida_speaker";
const SESSION_S: u64 = 30 * 24 * 3600;

type S = State<Arc<App>>;

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        // no-cache: nach einem Update sonst alte Seite aus dem Browser-Zwischenspeicher
        .route(
            "/",
            get(|| async { ([(header::CACHE_CONTROL, "no-cache")], Html(INDEX)) }),
        )
        .route("/health", get(|| async { "ok" }))
        .route("/api/status", get(status))
        .route("/api/setup", post(setup))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/password", post(password))
        .route("/api/state", get(state))
        .route("/api/level", get(level))
        .route("/api/devices", get(devices))
        .route("/api/config", post(config))
        .route("/api/test/ida", post(test_ida))
        .route("/api/test/tone", post(test_tone))
        .route("/api/calibrate", post(calibrate))
        .route("/api/wake/learn", post(|s: S, h: HeaderMap| learn(s, h, 0)))
        .route(
            "/api/wake/learn/second",
            post(|s: S, h: HeaderMap| learn(s, h, 1)),
        )
        .route("/api/talk", post(talk))
        .route("/api/stop", post(stop))
        .route("/api/mute", post(mute))
        .route("/api/warp/reconnect", post(warp_reconnect))
        .route("/api/restart", post(restart))
        .route("/api/power", post(power))
        .route("/api/wifi", get(wifi_list))
        .route("/api/wifi/connect", post(wifi_connect))
        .route("/api/wifi/forget", post(wifi_forget))
        .route("/api/wifi/add", post(wifi_add))
        .route("/api/cloudflare/auto", post(cloudflare_auto))
        .route("/api/bluetooth", get(bt_status))
        .route("/api/bluetooth/scan", post(bt_scan))
        .route("/api/bluetooth/connect", post(bt_connect))
        .route("/api/bluetooth/disconnect", post(bt_disconnect))
        .route("/api/bluetooth/forget", post(bt_forget))
        .route("/api/presence/pair", post(presence_pair))
        .route("/api/spotify/{action}", post(spotify_ctrl))
        .route("/api/timer/stop", post(timer_stop))
        .route("/api/timer/{id}/delete", post(timer_delete))
        .fallback(|| async { axum::response::Redirect::temporary("/") })
        .with_state(app)
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "detail": msg.into() }))).into_response()
}

fn token_from(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|p| {
        p.trim()
            .strip_prefix(&format!("{COOKIE}="))
            .map(str::to_string)
    })
}

fn authed(app: &App, headers: &HeaderMap) -> bool {
    let Some(t) = token_from(headers) else {
        return false;
    };
    let mut sessions = app.sessions.lock().unwrap();
    let now = now_s();
    sessions.retain(|_, exp| *exp > now);
    sessions.contains_key(&t)
}

/// Prüft die Anmeldung; gibt die Fehlerantwort zurück, wenn sie fehlt.
#[allow(clippy::result_large_err)]
fn guard(app: &App, headers: &HeaderMap) -> Result<(), Response> {
    if app.cfg().web.password_hash.is_empty() {
        return Err(err(StatusCode::FORBIDDEN, "Erst ein Passwort festlegen"));
    }
    if authed(app, headers) {
        app.last_web.store(now_s(), Ordering::Relaxed);
        Ok(())
    } else {
        Err(err(StatusCode::UNAUTHORIZED, "Bitte anmelden"))
    }
}

fn new_session(app: &App) -> Response {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    app.sessions
        .lock()
        .unwrap()
        .insert(token.clone(), now_s() + SESSION_S);
    let cookie =
        format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_S}");
    ([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response()
}

fn hash(pw: &str) -> anyhow::Result<String> {
    let mut salt = [0u8; 16];
    rand::rng().fill_bytes(&mut salt);
    let salt = SaltString::encode_b64(&salt).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(Argon2::default()
        .hash_password(pw.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_string())
}

fn verify(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
        .unwrap_or(false)
}

#[derive(Deserialize)]
struct Pw {
    password: String,
    #[serde(default)]
    new_password: String,
}

async fn status(State(app): S, headers: HeaderMap) -> Json<Value> {
    Json(json!({
        "setup_needed": app.cfg().web.password_hash.is_empty(),
        "logged_in": authed(&app, &headers),
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn setup(State(app): S, Json(p): Json<Pw>) -> Response {
    let cfg = app.cfg();
    if !cfg.web.password_hash.is_empty() {
        return err(StatusCode::FORBIDDEN, "Passwort ist schon festgelegt");
    }
    if p.password.chars().count() < 8 {
        return err(StatusCode::BAD_REQUEST, "Mindestens 8 Zeichen");
    }
    let mut next = cfg;
    match hash(&p.password) {
        Ok(h) => next.web.password_hash = h,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    if let Err(e) = app.save_config(next) {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Speichern fehlgeschlagen: {e}"),
        );
    }
    app.log("Passwort für die Einstellungsseite festgelegt");
    new_session(&app)
}

async fn login(State(app): S, Json(p): Json<Pw>) -> Response {
    let h = app.cfg().web.password_hash;
    let ok = tokio::task::spawn_blocking(move || verify(&p.password, &h))
        .await
        .unwrap_or(false);
    if !ok {
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        return err(StatusCode::UNAUTHORIZED, "Passwort falsch");
    }
    new_session(&app)
}

async fn logout(State(app): S, headers: HeaderMap) -> Response {
    if let Some(t) = token_from(&headers) {
        app.sessions.lock().unwrap().remove(&t);
    }
    (
        [(header::SET_COOKIE, format!("{COOKIE}=; Path=/; Max-Age=0"))],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn password(State(app): S, headers: HeaderMap, Json(p): Json<Pw>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let cfg = app.cfg();
    if !verify(&p.password, &cfg.web.password_hash) {
        return err(StatusCode::UNAUTHORIZED, "Altes Passwort falsch");
    }
    if p.new_password.chars().count() < 8 {
        return err(StatusCode::BAD_REQUEST, "Mindestens 8 Zeichen");
    }
    let mut next = cfg;
    next.web.password_hash = match hash(&p.new_password) {
        Ok(h) => h,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if let Err(e) = app.save_config(next) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    app.sessions.lock().unwrap().clear();
    new_session(&app)
}

async fn state(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let cfg = app.cfg();
    let s = app.status.lock().unwrap();
    Json(json!({
        "phase": s.phase,
        "muted": app.muted(),
        "config": cfg.public(),
        "audio": s.audio,
        "warp": s.warp,
        "wifi": s.wifi,
        "bluetooth": s.bluetooth,
        "presence": s.presence,
        "spotify": s.spotify,
        "timers": crate::timers::list(),
        "ringing": crate::timers::ringing(),
        "now": crate::timers::now_s(),
        "triggers": s.triggers,
        "logs": s.logs.iter().rev().take(80).collect::<Vec<_>>(),
        "partner": s.partner,
        "conversation": s.last_text.iter().map(|(w, t)| json!({"who": w, "text": t})).collect::<Vec<_>>(),
        "min_conf": cfg.wake.min_conf(),
    }))
    .into_response()
}

async fn level(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let s = app.status.lock().unwrap();
    Json(json!({ "level": app.level.load(Ordering::Relaxed), "phase": s.phase, "heard": s.audio.heard })).into_response()
}

async fn devices(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    Json(
        tokio::task::spawn_blocking(audio::list_devices)
            .await
            .unwrap_or_default(),
    )
    .into_response()
}

async fn config(State(app): S, headers: HeaderMap, Json(patch): Json<Value>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let next = match app.cfg().merge(patch) {
        Ok(n) => n,
        Err(e) => {
            return err(
                StatusCode::BAD_REQUEST,
                format!("Ungültige Einstellungen: {e}"),
            );
        }
    };
    if let Err(e) = app.save_config(next.clone()) {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Speichern fehlgeschlagen: {e}"),
        );
    }
    app.log("Einstellungen gespeichert");
    Json(json!({ "ok": true, "config": next.public() })).into_response()
}

async fn test_ida(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    match crate::session::ticket(&app.cfg()).await {
        Ok(t) => Json(json!({ "ok": true, "message": format!("Verbunden – {} ist bereit{}", if t.name.is_empty() { "IDA" } else { &t.name }, if t.busy { " (gerade beschäftigt)" } else { "" }) })).into_response(),
        Err(e) => Json(json!({ "ok": false, "message": format!("{e:#}") })).into_response(),
    }
}

async fn test_tone(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    audio::beep(&app, Beep::Test);
    Json(json!({ "ok": true })).into_response()
}

/// Misst mit drei Messtönen, wie viel später der Ton wirklich aus dem Lautsprecher kommt, und stellt den Echo-Filter darauf ein.
async fn calibrate(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    if app.talking.load(Ordering::Relaxed) {
        return err(StatusCode::CONFLICT, "Gerade läuft ein Gespräch");
    }
    if app.calib.lock().unwrap().is_some() {
        return err(StatusCode::CONFLICT, "Kalibriert gerade schon");
    }
    let mut cfg = app.cfg();
    if cfg.audio.volume == 0 {
        return Json(
            json!({ "ok": false, "message": "Lautstärke steht auf 0 – erst lauter stellen." }),
        )
        .into_response();
    }
    let mut found: Vec<i64> = Vec::new();
    for _ in 0..3 {
        // Warten, bis nichts mehr spielt, damit nur der Messton zählt
        for _ in 0..100 {
            if !app.playing() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        *app.calib.lock().unwrap() = Some(crate::state::Calib {
            done: Some(tx),
            ..Default::default()
        });
        // Erst kurz Grundrauschen messen
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        audio::beep(&app, Beep::Calibrate);
        match tokio::time::timeout(std::time::Duration::from_secs(15), rx).await {
            Ok(Ok(Some(blocks))) => found.push(blocks * 10),
            Ok(Ok(None)) => {}
            _ => *app.calib.lock().unwrap() = None,
        }
    }
    if found.is_empty() {
        return Json(json!({ "ok": false, "message": "Den Messton nicht im Mikrofon gehört – lauter stellen oder das Mikrofon näher an die Box." })).into_response();
    }
    found.sort();
    let median = found[found.len() / 2];
    let ms = median.clamp(0, i64::from(crate::config::MAX_DELAY_MS)) as u32;
    let all = found
        .iter()
        .map(|v| format!("{v} ms"))
        .collect::<Vec<_>>()
        .join(", ");
    cfg.echo.delay_ms = ms;
    let buffer_hint = if ms > 1000 {
        " Das ist viel – mit „Eigener Puffer“ unter Audio wird es deutlich weniger."
    } else {
        ""
    };
    if let Err(e) = app.save_config(cfg) {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Speichern fehlgeschlagen: {e}"),
        );
    }
    app.log(format!(
        "Kalibriert: Lautsprecher-Verzögerung {ms} ms ({all})"
    ));
    Json(json!({ "ok": true, "message": format!("Gemessen: {ms} ms ({all}) – ist eingestellt.{buffer_hint}") })).into_response()
}

/// „Namen einsprechen“: Signalton, 2,5 s aufnehmen, frei erkennen – das Gehörte zählt danach auch als Name.
async fn learn(State(app): S, headers: HeaderMap, which: usize) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    if app.talking.load(Ordering::Relaxed) {
        return err(StatusCode::CONFLICT, "Gerade läuft ein Gespräch");
    }
    let cfg = app.cfg();
    let name = if which == 0 {
        cfg.wake.word.clone()
    } else {
        cfg.wake.second_word.clone()
    };
    if name.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "Erst einen Namen eintragen");
    }
    if !app.status.lock().unwrap().audio.model {
        return err(StatusCode::CONFLICT, "Kein Sprachmodell geladen");
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut l = app.learn.lock().unwrap();
        if l.is_some() {
            return err(StatusCode::CONFLICT, "Nimmt gerade schon auf");
        }
        *l = Some(crate::state::Learn {
            buf: Vec::new(),
            need: crate::dsp::RATE as usize * 5 / 2,
            done: Some(tx),
        });
    }
    audio::beep(&app, Beep::Listen);
    let heard = match tokio::time::timeout(std::time::Duration::from_secs(10), rx).await {
        Ok(Ok(t)) => t,
        _ => {
            *app.learn.lock().unwrap() = None;
            return Json(json!({ "ok": false, "message": "Aufnahme hat nicht geklappt – läuft das Mikrofon?" })).into_response();
        }
    };
    let phrase = crate::config::normalize_phrase(&heard);
    let target = crate::config::normalize_phrase(&name);
    if phrase.is_empty() {
        return Json(json!({ "ok": false, "message": "Nichts verstanden – nach dem Ton gleich den Namen sagen, etwas lauter." })).into_response();
    }
    let shown = phrase.join(" ");
    if phrase == target {
        return Json(json!({ "ok": true, "message": format!("Gehört: „{shown}“ – passt, das erkennt er schon.") })).into_response();
    }
    if !crate::wake::usable_alias(&phrase) {
        return Json(json!({ "ok": false, "message": format!("Gehört: „{shown}“ – zu allgemein, das würde ständig auslösen. Nochmal versuchen.") })).into_response();
    }
    let mut next = cfg;
    let field = if which == 0 {
        &mut next.wake.alias
    } else {
        &mut next.wake.second_alias
    };
    let mut list = crate::config::split_aliases(field);
    if list.contains(&phrase) {
        return Json(json!({ "ok": true, "message": format!("Gehört: „{shown}“ – steht schon in der Liste.") })).into_response();
    }
    if list.len() >= 10 {
        return Json(
            json!({ "ok": false, "message": "Schon 10 Aussprachen – lösch erst welche." }),
        )
        .into_response();
    }
    list.push(phrase);
    *field = crate::config::join_aliases(&list);
    if let Err(e) = app.save_config(next) {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Speichern fehlgeschlagen: {e}"),
        );
    }
    app.log(format!("Neue Aussprache für „{name}“: „{shown}“"));
    Json(json!({ "ok": true, "message": format!("Gehört: „{shown}“ – zählt jetzt auch als „{name}“.") })).into_response()
}

async fn talk(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    if matches!(app.phase(), Phase::Talking | Phase::Connecting) {
        return err(StatusCode::CONFLICT, "Gespräch läuft schon");
    }
    let _ = app.commands.send(Command::start("Website"));
    Json(json!({ "ok": true })).into_response()
}

async fn stop(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let _ = app.commands.send(Command::Stop);
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct Mute {
    on: bool,
}

async fn mute(State(app): S, headers: HeaderMap, Json(m): Json<Mute>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    app.muted.store(m.on, Ordering::Relaxed);
    if !matches!(
        app.phase(),
        Phase::Talking | Phase::Connecting | Phase::Error | Phase::Starting
    ) {
        app.set_phase(app.idle_phase());
    }
    app.log(if m.on {
        "Stumm: hört nicht auf das Wake-Word"
    } else {
        "Hört wieder zu"
    });
    Json(json!({ "ok": true })).into_response()
}

async fn warp_reconnect(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let out = crate::warp::reconnect().await;
    app.log(format!("WARP neu verbinden: {out}"));
    Json(json!({ "ok": true, "message": out })).into_response()
}

async fn restart(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    app.log("Neustart auf Wunsch");
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        std::process::exit(0); // Docker startet den Container neu (restart: unless-stopped)
    });
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct Power {
    action: String,
}

async fn power(State(app): S, headers: HeaderMap, Json(p): Json<Power>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    app.log(format!(
        "Pi: {}",
        if p.action == "reboot" {
            "Neustart"
        } else {
            "Ausschalten"
        }
    ));
    match crate::system::power(&p.action).await {
        Ok(()) => Json(json!({ "ok": true, "message": "Wird ausgeführt …" })).into_response(),
        Err(e) => Json(json!({ "ok": false, "message": format!("{e:#}") })).into_response(),
    }
}

async fn wifi_list(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let status = crate::wifi::status().await;
    app.status.lock().unwrap().wifi = status.clone();
    let (networks, error) = if status.available {
        match crate::wifi::scan().await {
            Ok(n) => (n, String::new()),
            Err(e) => (vec![], format!("{e:#}")),
        }
    } else {
        (vec![], String::new())
    };
    Json(json!({ "status": status, "networks": networks, "error": error })).into_response()
}

#[derive(Deserialize)]
struct WifiConnect {
    ssid: String,
    #[serde(default)]
    password: String,
}

async fn wifi_connect(State(app): S, headers: HeaderMap, Json(w): Json<WifiConnect>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    if w.ssid.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "WLAN-Name fehlt");
    }
    let on_hotspot = app.status.lock().unwrap().wifi.hotspot;
    app.log(format!("Verbinde mit WLAN „{}“", w.ssid));
    if on_hotspot {
        // Die Seite läuft gerade über das Einrichtungs-WLAN: erst antworten, dann umschalten
        let app2 = app.clone();
        crate::wifi::CONNECTING.store(true, Ordering::Relaxed);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let res = crate::wifi::connect(&w.ssid, &w.password).await;
            match res {
                Ok(_) => {
                    app2.log(format!("Mit „{}“ verbunden", w.ssid));
                    // Es hat geklappt: Wartungsmodus aus, sonst würde das Einrichtungs-WLAN sofort wieder aufgehen
                    let mut cfg = app2.cfg();
                    if cfg.wifi.maintenance {
                        cfg.wifi.maintenance = false;
                        let _ = app2.save_config(cfg);
                    }
                }
                Err(e) => {
                    app2.log(format!(
                        "WLAN „{}“: {e:#} – Einrichtungs-WLAN geht wieder auf",
                        w.ssid
                    ));
                    // Fehlgeschlagen: sofort wieder das Einrichtungs-WLAN, damit die Seite erreichbar bleibt
                    let cfg = app2.cfg().wifi;
                    if let Err(e) =
                        crate::wifi::hotspot_up(&cfg.hotspot_ssid, &cfg.hotspot_password).await
                    {
                        app2.log(format!("Einrichtungs-WLAN geht nicht: {e}"));
                    }
                }
            }
            crate::wifi::CONNECTING.store(false, Ordering::Relaxed);
        });
        let host = app.status.lock().unwrap().wifi.hostname.clone();
        return Json(json!({ "ok": true, "message": format!(
            "Verbinde … Das Einrichtungs-WLAN geht jetzt aus. Verbinde dein Handy wieder mit deinem WLAN und öffne http://{}.local:8080. Klappt es nicht (z. B. falsches Passwort), geht das Einrichtungs-WLAN nach etwa einer Minute wieder auf.",
            if host.is_empty() { "raspberrypi" } else { &host }) })).into_response();
    }
    match crate::wifi::connect(&w.ssid, &w.password).await {
        Ok(_) => Json(json!({ "ok": true, "message": format!("Mit „{}“ verbunden", w.ssid) }))
            .into_response(),
        Err(e) => {
            let msg = format!("{e:#}");
            let need =
                msg == crate::wifi::NEED_PASSWORD || msg.starts_with("Das Passwort passt nicht");
            app.log(format!("WLAN „{}“: {msg}", w.ssid));
            Json(json!({ "ok": false, "message": msg, "need_password": need })).into_response()
        }
    }
}

async fn wifi_add(State(app): S, headers: HeaderMap, Json(w): Json<WifiConnect>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let ssid = w.ssid.trim();
    if ssid.is_empty() {
        return err(StatusCode::BAD_REQUEST, "WLAN-Name fehlt");
    }
    match crate::wifi::add_only(ssid, &w.password).await {
        Ok(()) => {
            app.log(format!("WLAN „{ssid}“ vorab gespeichert"));
            Json(json!({ "ok": true, "message": format!("„{ssid}“ gespeichert – der Pi verbindet sich damit, sobald es in Reichweite ist") })).into_response()
        }
        Err(e) => Json(json!({ "ok": false, "message": format!("{e:#}") })).into_response(),
    }
}

#[derive(Deserialize)]
struct WifiForget {
    ssid: String,
}

async fn wifi_forget(State(app): S, headers: HeaderMap, Json(w): Json<WifiForget>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    match crate::wifi::forget(&w.ssid).await {
        Ok(()) => Json(json!({ "ok": true, "message": format!("„{}“ vergessen", w.ssid) }))
            .into_response(),
        Err(e) => Json(json!({ "ok": false, "message": format!("{e:#}") })).into_response(),
    }
}

async fn cloudflare_auto(
    State(app): S,
    headers: HeaderMap,
    Json(req): Json<crate::cloudflare::Request>,
) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    Json(crate::cloudflare::auto(&app, req).await).into_response()
}

async fn bt_status(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let ok = crate::bluetooth::available().await;
    let status = {
        let mut s = app.status.lock().unwrap();
        s.bluetooth.available = ok.is_ok();
        s.bluetooth.error = ok.clone().err().unwrap_or_default();
        s.bluetooth.clone()
    };
    Json(json!({ "status": status })).into_response()
}

async fn bt_scan(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    if let Err(e) = crate::bluetooth::available().await {
        return Json(json!({ "ok": false, "message": e, "devices": [] })).into_response();
    }
    match crate::bluetooth::scan(10).await {
        Ok(d) => Json(json!({ "ok": true, "devices": d })).into_response(),
        Err(e) => {
            Json(json!({ "ok": false, "message": format!("{e:#}"), "devices": [] })).into_response()
        }
    }
}

#[derive(Deserialize)]
struct BtDevice {
    mac: String,
    #[serde(default)]
    name: String,
}

#[allow(clippy::result_large_err)]
fn bt_mac(d: &BtDevice) -> Result<String, Response> {
    let mac = d.mac.trim().to_uppercase();
    if crate::bluetooth::valid_mac(&mac) {
        Ok(mac)
    } else {
        Err(err(StatusCode::BAD_REQUEST, "Ungültige Bluetooth-Adresse"))
    }
}

async fn bt_connect(State(app): S, headers: HeaderMap, Json(d): Json<BtDevice>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let mac = match bt_mac(&d) {
        Ok(m) => m,
        Err(r) => return r,
    };
    app.log(format!("Bluetooth: verbinde „{}“", d.name));
    if let Err(e) = crate::bluetooth::pair_connect(&mac).await {
        app.log(format!("Bluetooth: {e:#}"));
        return Json(json!({ "ok": false, "message": format!("{e:#}") })).into_response();
    }
    let name = if d.name.trim().is_empty() {
        crate::bluetooth::info(&mac).await.name
    } else {
        d.name.trim().to_string()
    };
    crate::bluetooth::write_asoundrc(&mac, &name);
    app.status.lock().unwrap().bluetooth.connected = true;
    let mut next = app.cfg();
    next.audio.bluetooth = mac;
    next.audio.bluetooth_name = name.clone();
    next.audio.output = crate::bluetooth::OUTPUT_ID.into();
    if let Err(e) = app.save_config(next) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    app.rebuild_audio.store(true, Ordering::Relaxed);
    Json(json!({ "ok": true, "message": format!("„{name}“ verbunden – Stella spricht jetzt darüber. Mit „Testton“ prüfen.") })).into_response()
}

async fn bt_disconnect(State(app): S, headers: HeaderMap, Json(d): Json<BtDevice>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let mac = match bt_mac(&d) {
        Ok(m) => m,
        Err(r) => return r,
    };
    match crate::bluetooth::disconnect(&mac).await {
        Ok(()) => Json(json!({ "ok": true, "message": "Getrennt" })).into_response(),
        Err(e) => Json(json!({ "ok": false, "message": format!("{e:#}") })).into_response(),
    }
}

/// Vergessen: entkoppeln; war es der gewählte Lautsprecher, wieder über das normale Gerät spielen.
async fn bt_forget(State(app): S, headers: HeaderMap, Json(d): Json<BtDevice>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let mac = match bt_mac(&d) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let res = crate::bluetooth::remove(&mac).await;
    let mut next = app.cfg();
    if next.audio.bluetooth == mac {
        next.audio.bluetooth.clear();
        next.audio.bluetooth_name.clear();
        if next.audio.output == crate::bluetooth::OUTPUT_ID {
            next.audio.output.clear();
        }
        crate::bluetooth::write_asoundrc("", "");
        let _ = app.save_config(next);
    }
    match res {
        Ok(()) => Json(json!({ "ok": true, "message": "Vergessen" })).into_response(),
        Err(e) => Json(json!({ "ok": false, "message": format!("{e:#}") })).into_response(),
    }
}

/// Handy für die Anwesenheit koppeln (ohne Audio-Verbindung) und auswählen.
async fn presence_pair(State(app): S, headers: HeaderMap, Json(d): Json<BtDevice>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let mac = match bt_mac(&d) {
        Ok(m) => m,
        Err(r) => return r,
    };
    if app.cfg().audio.bluetooth == mac {
        return Json(json!({ "ok": false, "message": "Das ist der Bluetooth-Lautsprecher – nimm dein Handy." })).into_response();
    }
    if let Err(e) = crate::bluetooth::pair(&mac, false).await {
        return Json(json!({ "ok": false, "message": format!("{e:#} – öffne am Handy die Bluetooth-Einstellungen, damit es sichtbar ist, und bestätige die Kopplung dort.") })).into_response();
    }
    let name = if d.name.trim().is_empty() {
        crate::bluetooth::info(&mac).await.name
    } else {
        d.name.trim().to_string()
    };
    let mut next = app.cfg();
    next.presence.mac = mac;
    next.presence.name = name.clone();
    next.presence.enabled = true;
    if let Err(e) = app.save_config(next) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    app.log(format!("Anwesenheit: „{name}“ gekoppelt"));
    Json(json!({ "ok": true, "message": format!("„{name}“ ist jetzt dein Handy. Ist es weg, hört der Lautsprecher nicht auf das Wake-Word.") })).into_response()
}

/// Klingeln beenden (Knopf auf der Website).
async fn timer_stop(State(app): S, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let was = crate::timers::stop(&app);
    Json(json!({ "ok": true, "message": if was { "Klingeln aus." } else { "Es klingelt gerade nichts." } })).into_response()
}

async fn timer_delete(State(app): S, headers: HeaderMap, Path(id): Path<u64>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let ok = crate::timers::cancel_id(&app, id);
    Json(json!({ "ok": ok, "message": if ok { "Gelöscht." } else { "Gibt es nicht mehr." } }))
        .into_response()
}

/// Knöpfe auf der Website: Pause, Weiter, Lied vor/zurück.
async fn spotify_ctrl(State(app): S, headers: HeaderMap, Path(action): Path<String>) -> Response {
    if let Err(r) = guard(&app, &headers) {
        return r;
    }
    let Some(c) = crate::spotify::Ctrl::parse(&action, None, "") else {
        return err(StatusCode::BAD_REQUEST, "unbekannter Befehl");
    };
    if !app.music(c) {
        return Json(json!({ "ok": false, "message": "Spotify ist aus." })).into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_roundtrip() {
        let h = hash("richtig-lang").unwrap();
        assert!(verify("richtig-lang", &h));
        assert!(!verify("falsch", &h));
        assert!(!verify("x", "kein-hash"));
    }

    #[test]
    fn cookie_parsing() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=1; ida_speaker=abc; b=2".parse().unwrap());
        assert_eq!(token_from(&h).as_deref(), Some("abc"));
    }
}
