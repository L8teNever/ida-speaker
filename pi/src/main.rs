//! pi-station: Verwaltungsseite (Port 8081, ohne PIN) und Display (direkt in den Framebuffer, ohne Browser).
//! Version 0.1: Status, WLAN, ida-connect koppeln, Board lesen/einstellen/flashen, Display-Test.

mod board;
mod screen;
mod sys;

use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ADMIN_HTML: &str = include_str!("../web/admin.html");

#[derive(Default)]
struct Inner {
    /// Zustand, den das Display zeigt (idle, listening, thinking, talking, ringing, muted, connecting, offline)
    display: String,
    timer: Option<(u32, u32)>,
    job: Vec<String>,
    job_running: bool,
    room: String,
    /// kleine Hinweiszeile unter der Uhr (Adresse der Verwaltungsseite), leer = nichts
    hint: String,
}
type App = Arc<Mutex<Inner>>;
type Res = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(code: StatusCode, msg: impl ToString) -> (StatusCode, Json<Value>) {
    (code, Json(json!({"error": msg.to_string()})))
}
fn bad(msg: String) -> (StatusCode, Json<Value>) {
    err(StatusCode::BAD_GATEWAY, msg)
}
fn html(s: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], s).into_response()
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let room = std::fs::read_to_string("/etc/ida/room").unwrap_or_default().trim().to_string();
    let app: App = Arc::new(Mutex::new(Inner { display: "idle".into(), room, ..Default::default() }));

    let admin = Router::new()
        .route("/", get(|| async { html(ADMIN_HTML) }))
        .route("/api/status", get(status))
        .route("/api/wifi/scan", get(wifi_scan))
        .route("/api/wifi/connect", post(wifi_connect))
        .route("/api/connect/pair", post(connect_pair))
        .route("/api/board", get(board_get))
        .route("/api/board/set", post(board_set))
        .route("/api/firmware", get(fw_list))
        .route("/api/firmware/flash", post(fw_flash))
        .route("/api/job", get(job))
        .route("/api/display", get(display_get).post(display_set))
        .route("/api/room", post(room_set))
        .route("/api/reboot", post(reboot))
        .with_state(app.clone());
    let a = tokio::net::TcpListener::bind("0.0.0.0:8081").await.expect("Port 8081");
    tracing::info!("Verwaltung :8081");
    spawn_display(app.clone());
    tokio::spawn(hint_loop(app));
    axum::serve(a, admin).await.unwrap();
}

/// Display in eigenem Thread: Uhr, Rand-Leuchten. Läuft ohne Framebuffer (z. B. am PC) einfach nicht.
fn spawn_display(app: App) {
    std::thread::spawn(move || {
        let path = std::env::var("IDA_FB").unwrap_or_else(|_| "/dev/fb0".into());
        let mut fb = loop {
            match screen::Fb::open(&path) {
                Ok(f) => break f,
                Err(e) => {
                    tracing::warn!("Display: {e}, neuer Versuch in 5 s");
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
        };
        screen::Fb::graphics_mode();
        let mut r = screen::Renderer::new(fb.w, fb.h);
        let start = std::time::Instant::now();
        let mut was_animating = true;
        let mut dirty = true;
        loop {
            let t = start.elapsed().as_millis() as u64;
            let (mode, timer, hint) = {
                let a = app.lock().unwrap();
                (screen::Mode::parse(&a.display), a.timer, a.hint.clone())
            };
            let (hhmm, hour) = screen::local_hhmm();
            dirty |= r.set_clock(&hhmm, &hint);
            let animating = mode != screen::Mode::Idle || timer.is_some();
            if animating || was_animating {
                // Nachtmodus: 22–7 Uhr nur 10 % Helligkeit (später kommt der Wert vom Server)
                let level = if !(7..22).contains(&hour) { 10 } else { 100 };
                r.glow(mode, t, level, timer);
                dirty = true;
            }
            was_animating = animating;
            if dirty {
                fb.blit(&r.buf, r.w, r.h);
                dirty = false;
            }
            std::thread::sleep(Duration::from_millis(if animating { 33 } else { 400 }));
        }
    });
}

/// Hinweiszeile: in den ersten 10 Minuten oder ohne WLAN steht die Adresse der Verwaltungsseite unter der Uhr.
async fn hint_loop(app: App) {
    loop {
        let st = sys::status("").await;
        let ip = st["ip"][0].as_str().unwrap_or("").to_string();
        let wifi = st["wifi"]["ssid"].is_string();
        let young = st["uptime_s"].as_u64().unwrap_or(0) < 600;
        let hint = if ip.is_empty() {
            "Kein Netzwerk – WLAN einrichten".to_string()
        } else if young || !wifi {
            format!("http://{ip}:8081")
        } else {
            String::new()
        };
        app.lock().unwrap().hint = hint;
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn status(State(app): State<App>) -> Json<Value> {
    let room = app.lock().unwrap().room.clone();
    let mut v = sys::status(&room).await;
    v["board_port"] = json!(board::find_port());
    Json(v)
}

async fn wifi_scan() -> Res {
    sys::wifi_scan().await.map(Json).map_err(bad)
}

#[derive(Deserialize)]
struct Wifi {
    ssid: String,
    #[serde(default)]
    pass: String,
}
async fn wifi_connect(Json(w): Json<Wifi>) -> Res {
    sys::wifi_connect(&w.ssid, &w.pass).await.map(|m| Json(json!({"ok": true, "msg": m}))).map_err(bad)
}

#[derive(Deserialize)]
struct Pair {
    #[serde(default)]
    server: String,
    code: String,
}
async fn connect_pair(Json(p): Json<Pair>) -> Res {
    sys::connect_pair(&p.server, &p.code).await.map(|m| Json(json!({"ok": true, "msg": m}))).map_err(bad)
}

async fn board_get() -> Res {
    tokio::task::spawn_blocking(|| board::ask(json!({"cmd": "get"}), "info", Duration::from_secs(5)))
        .await
        .map_err(|e| bad(e.to_string()))?
        .map(Json)
        .map_err(bad)
}

async fn board_set(Json(mut m): Json<Value>) -> Res {
    m["cmd"] = json!("set");
    tokio::task::spawn_blocking(move || board::ask(m, "set", Duration::from_secs(5)))
        .await
        .map_err(|e| bad(e.to_string()))?
        .map(Json)
        .map_err(bad)
}

async fn fw_list() -> Res {
    board::releases().await.map(Json).map_err(bad)
}

#[derive(Deserialize)]
struct Flash {
    tag: String,
    #[serde(default)]
    erase: bool,
}
async fn fw_flash(State(app): State<App>, Json(f): Json<Flash>) -> Res {
    {
        let mut a = app.lock().unwrap();
        if a.job_running {
            return Err(err(StatusCode::CONFLICT, "Es läuft schon ein Vorgang"));
        }
        a.job_running = true;
        a.job.clear();
    }
    let app2 = app.clone();
    tokio::spawn(async move {
        let log = |m: String| app2.lock().unwrap().job.push(m);
        let r = board::flash(&f.tag, f.erase, log).await;
        let mut a = app2.lock().unwrap();
        match r {
            Ok(()) => a.job.push("OK".into()),
            Err(e) => a.job.push(format!("FEHLER: {e}")),
        }
        a.job_running = false;
    });
    Ok(Json(json!({"ok": true})))
}

async fn job(State(app): State<App>) -> Json<Value> {
    let a = app.lock().unwrap();
    Json(json!({"running": a.job_running, "log": a.job}))
}

async fn display_get(State(app): State<App>) -> Json<Value> {
    let a = app.lock().unwrap();
    Json(json!({"state": a.display, "timer": a.timer.map(|(l, t)| json!({"left": l, "total": t})), "room": a.room}))
}

#[derive(Deserialize)]
struct DisplaySet {
    state: String,
    timer: Option<(u32, u32)>,
}
/// Zum Testen: Zustand von Hand setzen (später kommt er vom Board/Server).
async fn display_set(State(app): State<App>, Json(d): Json<DisplaySet>) -> Json<Value> {
    let mut a = app.lock().unwrap();
    a.display = d.state;
    a.timer = d.timer;
    Json(json!({"ok": true}))
}

#[derive(Deserialize)]
struct Room {
    room: String,
}
async fn room_set(State(app): State<App>, Json(r): Json<Room>) -> Res {
    let room = r.room.trim().to_string();
    let _ = std::fs::create_dir_all("/etc/ida");
    std::fs::write("/etc/ida/room", &room).map_err(|e| bad(e.to_string()))?;
    app.lock().unwrap().room = room;
    Ok(Json(json!({"ok": true})))
}

async fn reboot() -> Res {
    sys::run("systemctl", &["reboot"]).await.map(|_| Json(json!({"ok": true}))).map_err(bad)
}
