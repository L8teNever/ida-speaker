//! JSON-Schnittstelle: Räume ansehen, einstellen, Gespräch testen. Eine eigene Website gibt es nicht mehr:
//! IDA reicht `/api/state`, `/api/settings` und `/api/rooms/…` durch (Einstellungen → Lautsprecher, `SPEAKER_URL`).
//! Die Schnittstelle hat keine Anmeldung und gehört nur ins interne Netz; ins Internet geht nur `/board`.

use crate::board;
use crate::call::Cmd;
use crate::config::{RoomCfg, Settings};
use crate::room::{Hub, Room, now_s};
use crate::timers;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

type Hubs = State<Arc<Hub>>;

pub fn router(hub: Arc<Hub>) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async {
                "ida-server: Die Einstellungen sind in IDA unter Einstellungen → Lautsprecher."
            }),
        )
        .route("/health", get(|| async { "ok" }))
        .merge(crate::photos::routes())
        .route("/board", get(board::ws_handler))
        .route("/api/state", get(state))
        .route("/api/settings", put(put_settings))
        .route("/api/rooms/{id}", put(put_room).delete(delete_room))
        .route("/api/rooms/{id}/start", post(start))
        .route("/api/rooms/{id}/announce", post(announce))
        .route("/api/rooms/{id}/stop", post(stop))
        .route("/api/rooms/{id}/mute", post(mute))
        .route("/api/rooms/{id}/timers/{tid}", delete(delete_timer))
        .route("/api/rooms/{id}/music", post(music))
        .route("/api/routines", get(get_routines).put(put_routines))
        .route("/api/routines/{id}/run", post(run_routine))
        .route("/api/home", get(home_devices))
        .with_state(hub)
}

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn room_json(r: &Room) -> Value {
    let cfg = r.cfg();
    let phone = r.phone.lock().unwrap().clone();
    let i = r.info.lock().unwrap();
    json!({
        "id": cfg.id,
        "name": cfg.name,
        "device_name": cfg.device_name,
        "device_key_set": !cfg.device_key.is_empty(),
        "prompt": cfg.prompt,
        "volume": cfg.volume,
        "lat": cfg.lat,
        "lon": cfg.lon,
        "radius_m": cfg.radius_m,
        "connected": r.connected(),
        "state": r.state_name(),
        "muted": r.muted.load(Ordering::Relaxed),
        "ringing": r.ringing.load(Ordering::Relaxed),
        "last_result": i.last_result,
        "last_call_at": i.last_call_at,
        "stats": i.stats,
        "firmware": i.firmware,
        "spotify": r.spotify.lock().unwrap().clone(),
        "phone": json!({ "present": phone.present, "name": phone.name, "since": phone.since }),
        "screen": r.has_screen.load(Ordering::Relaxed),
        "texts": i.texts.iter().map(|(w, t)| json!({ "who": w, "text": t })).collect::<Vec<_>>(),
        "logs": i.logs.iter().rev().take(40).collect::<Vec<_>>(),
        "timers": r.timer_list().iter().map(|t| json!({ "id": t.id, "label": t.label, "due": t.due, "alarm": t.alarm })).collect::<Vec<_>>(),
    })
}

async fn state(State(hub): Hubs) -> Json<Value> {
    let s = hub.settings();
    Json(json!({
        "now": now_s(),
        "settings": {
            "ida_url": s.ida.url,
            "device_key_set": !s.ida.device_key.is_empty(),
            "access_client_id": s.ida.access_client_id,
            "access_secret_set": !s.ida.access_client_secret.is_empty(),
            "prompt": s.prompt,
            "smart_home": s.smart_home,
            "silence_end_s": s.silence_end_s,
            "max_minutes": s.max_minutes,
            "speech_rms": s.speech_rms,
            "wake_level": s.wake_level,
            "night_led": s.night_led,
            "night_from": s.night_from,
            "night_to": s.night_to,
            "night_level": s.night_level,
            "tones": s.tones,
        },
        "rooms": hub.rooms().iter().map(|r| room_json(r)).collect::<Vec<_>>(),
    }))
}

/// Felder, die fehlen, bleiben wie sie sind. Leere Geheimnisse ändern nichts.
#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    ida_url: Option<String>,
    device_key: Option<String>,
    access_client_id: Option<String>,
    access_client_secret: Option<String>,
    prompt: Option<String>,
    smart_home: Option<bool>,
    silence_end_s: Option<u32>,
    max_minutes: Option<u32>,
    speech_rms: Option<u32>,
    tones: Option<bool>,
    wake_level: Option<u32>,
    night_led: Option<bool>,
    night_from: Option<u32>,
    night_to: Option<u32>,
    night_level: Option<u32>,
}

async fn put_settings(State(hub): Hubs, Json(i): Json<SettingsIn>) -> Response {
    let mut s: Settings = hub.settings();
    if let Some(v) = i.ida_url {
        s.ida.url = v;
    }
    if let Some(v) = i.device_key.filter(|v| !v.trim().is_empty()) {
        s.ida.device_key = v;
    }
    if let Some(v) = i.access_client_id {
        s.ida.access_client_id = v;
    }
    if let Some(v) = i.access_client_secret.filter(|v| !v.trim().is_empty()) {
        s.ida.access_client_secret = v;
    }
    if let Some(v) = i.prompt {
        s.prompt = v;
    }
    s.smart_home = i.smart_home.unwrap_or(s.smart_home);
    s.silence_end_s = i.silence_end_s.unwrap_or(s.silence_end_s);
    s.max_minutes = i.max_minutes.unwrap_or(s.max_minutes);
    s.speech_rms = i.speech_rms.unwrap_or(s.speech_rms);
    s.tones = i.tones.unwrap_or(s.tones);
    s.wake_level = i.wake_level.unwrap_or(s.wake_level);
    s.night_led = i.night_led.unwrap_or(s.night_led);
    s.night_from = i.night_from.unwrap_or(s.night_from);
    s.night_to = i.night_to.unwrap_or(s.night_to);
    s.night_level = i.night_level.unwrap_or(s.night_level);
    match hub.save_settings(s) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("nicht gespeichert: {e}"),
        ),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RoomIn {
    name: Option<String>,
    device_name: Option<String>,
    device_key: Option<String>,
    clear_device_key: bool,
    prompt: Option<String>,
    volume: Option<u32>,
    lat: Option<f64>,
    lon: Option<f64>,
    radius_m: Option<u32>,
}

async fn put_room(State(hub): Hubs, Path(id): Path<String>, Json(i): Json<RoomIn>) -> Response {
    let Some(room) = hub.room(&id) else {
        return err(StatusCode::NOT_FOUND, "Raum nicht gefunden");
    };
    let volume_changed = {
        let mut c: std::sync::MutexGuard<RoomCfg> = room.cfg.lock().unwrap();
        let before = c.volume;
        if let Some(v) = i.name {
            c.name = v;
        }
        if let Some(v) = i.device_name {
            c.device_name = v;
        }
        if i.clear_device_key {
            c.device_key.clear();
        } else if let Some(v) = i.device_key.filter(|v| !v.trim().is_empty()) {
            c.device_key = v;
        }
        if let Some(v) = i.prompt {
            c.prompt = v;
        }
        if let Some(v) = i.volume {
            c.volume = v;
        }
        if let Some(v) = i.lat {
            c.lat = v;
        }
        if let Some(v) = i.lon {
            c.lon = v;
        }
        if let Some(v) = i.radius_m {
            c.radius_m = v;
        }
        c.clean();
        c.volume != before
    };
    if volume_changed {
        room.send_volume();
    }
    hub.save_rooms();
    Json(json!({ "ok": true })).into_response()
}

async fn delete_room(State(hub): Hubs, Path(id): Path<String>) -> Response {
    if hub.remove_room(&id) {
        Json(json!({ "ok": true })).into_response()
    } else {
        not_found()
    }
}

fn not_found() -> Response {
    err(StatusCode::NOT_FOUND, "Raum nicht gefunden")
}

async fn start(State(hub): Hubs, Path(id): Path<String>) -> Response {
    let Some(r) = hub.room(&id) else {
        return not_found();
    };
    if !r.connected() {
        return err(StatusCode::CONFLICT, "Kein Board verbunden");
    }
    let _ = r.cmd.send(Cmd::Start {
        source: "Website".into(),
        announce: None,
    });
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct AnnounceIn {
    text: String,
}

/// IDA meldet sich von sich aus: nur wenn das Board frei ist (kein Gespräch, kein Klingeln, nicht stumm).
/// Ob der Nutzer überhaupt in der Nähe ist, prüft IDA vorher (Handy-Standort gegen Ort und Umkreis des Raums).
async fn announce(State(hub): Hubs, Path(id): Path<String>, Json(i): Json<AnnounceIn>) -> Response {
    let Some(r) = hub.room(&id) else {
        return not_found();
    };
    let text: String = i.text.trim().chars().take(800).collect();
    if text.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Kein Text");
    }
    if !r.connected() {
        return err(StatusCode::CONFLICT, "Kein Board verbunden");
    }
    if r.state_name() != "idle" {
        return err(
            StatusCode::CONFLICT,
            "Das Board ist gerade belegt oder stumm",
        );
    }
    r.log(format!(
        "Meldung von IDA: {}",
        text.chars().take(60).collect::<String>()
    ));
    let _ = r.cmd.send(Cmd::Start {
        source: "Meldung".into(),
        announce: Some(text),
    });
    Json(json!({ "ok": true })).into_response()
}

async fn stop(State(hub): Hubs, Path(id): Path<String>) -> Response {
    let Some(r) = hub.room(&id) else {
        return not_found();
    };
    timers::stop_ring(&r);
    let _ = r.cmd.send(Cmd::Stop);
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct MuteIn {
    muted: bool,
}

async fn mute(State(hub): Hubs, Path(id): Path<String>, Json(i): Json<MuteIn>) -> Response {
    let Some(r) = hub.room(&id) else {
        return not_found();
    };
    board::set_muted(&r, i.muted);
    Json(json!({ "ok": true })).into_response()
}

async fn delete_timer(State(hub): Hubs, Path((id, tid)): Path<(String, u64)>) -> Response {
    let Some(r) = hub.room(&id) else {
        return not_found();
    };
    if timers::cancel_id(&hub, &r, tid) {
        Json(json!({ "ok": true })).into_response()
    } else {
        err(StatusCode::NOT_FOUND, "Timer nicht gefunden")
    }
}

#[derive(Deserialize)]
struct MusicIn {
    action: String,
    #[serde(default)]
    value: Option<i64>,
    #[serde(default)]
    uri: String,
}

/// Spotify im Raum steuern (Website): play, pause, next, prev, volume …
async fn music(State(hub): Hubs, Path(id): Path<String>, Json(i): Json<MusicIn>) -> Response {
    let Some(r) = hub.room(&id) else {
        return not_found();
    };
    let Some(c) = crate::spotify::Ctrl::parse(&i.action, i.value, &i.uri) else {
        return err(StatusCode::BAD_REQUEST, "Unbekannter Befehl");
    };
    if r.music(c) {
        Json(json!({ "ok": true })).into_response()
    } else {
        err(
            StatusCode::CONFLICT,
            "Spotify ist in diesem Raum nicht verbunden",
        )
    }
}

// ---- Routinen (Handy kommt/geht), siehe routines.rs ----

async fn get_routines(State(hub): Hubs) -> Json<Value> {
    let list = hub.routines.lock().unwrap().clone();
    Json(json!({ "routines": list }))
}

#[derive(Deserialize)]
struct RoutinesIn {
    routines: Vec<crate::routines::Routine>,
}

async fn put_routines(State(hub): Hubs, Json(i): Json<RoutinesIn>) -> Response {
    let mut list = i.routines;
    crate::routines::clean_all(&mut list);
    if let Err(e) = crate::routines::save(&hub.dir, &list) {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Nicht gespeichert: {e}"),
        );
    }
    *hub.routines.lock().unwrap() = list.clone();
    Json(json!({ "routines": list })).into_response()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunIn {
    /// Station, die als „hier“ gilt (leer = die erste)
    room: String,
}

/// Zum Ausprobieren: Aktionen jetzt ausführen, ohne auf das Handy zu warten
async fn run_routine(
    State(hub): Hubs,
    Path(id): Path<String>,
    body: Option<Json<RunIn>>,
) -> Response {
    let Some(r) = hub
        .routines
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.id == id)
        .cloned()
    else {
        return err(
            StatusCode::NOT_FOUND,
            "Routine nicht gefunden (erst speichern)",
        );
    };
    let want = body.map(|b| b.0.room).unwrap_or_default();
    let room = hub.room(&want).or_else(|| hub.rooms().into_iter().next());
    let Some(room) = room else {
        return err(StatusCode::NOT_FOUND, "Kein Lautsprecher da");
    };
    crate::routines::run(&hub, &room, &r).await;
    Json(json!({ "ok": true })).into_response()
}

/// Geräte aus Home Assistant für die Auswahl in den Routinen (dieselbe Liste wie am Display)
async fn home_devices() -> Json<Value> {
    Json(crate::home::home("list", "", None).await)
}
