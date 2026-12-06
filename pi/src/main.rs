//! pi-station: Verwaltungsseite (Port 8081, ohne PIN) und Display (direkt in den Framebuffer, ohne Browser).
//! Status, WLAN (mit Wächter), ida-connect koppeln, Board lesen/einstellen/flashen/automatisch einrichten,
//! Display mit dem echten Zustand des LED-Rings (kommt ab Firmware 0.5 per USB vom Board).

mod board;
mod gateway;
mod screen;
mod sys;
mod usb;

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
use std::time::{Duration, Instant};

const ADMIN_HTML: &str = include_str!("../web/admin.html");

/// Was das Display zeigen soll (vom Board oder von Hand zum Testen)
#[derive(Clone)]
struct Shown {
    /// idle, listening, speech, thinking, talking, ringing, muted, connecting, offline, setup
    mode: String,
    /// Timer: Ende und ganze Dauer in Sekunden
    timer: Option<(Instant, u32)>,
    /// Helligkeit 1..100 (Nachtmodus vom Server); None = nach Uhrzeit
    level: Option<u32>,
    /// gilt bis (Board: Herzschlag alle 5 s, Test von Hand: 30 s)
    until: Instant,
}

#[derive(Default)]
struct Inner {
    /// Zustand des Rings, wie ihn das Board meldet
    ring: Option<Shown>,
    /// Test von der Verwaltungsseite, hat Vorrang
    manual: Option<Shown>,
    job: Vec<String>,
    job_running: bool,
    room: String,
    /// kleine Hinweiszeile unter der Uhr (Adresse der Verwaltungsseite), leer = nichts
    hint: String,
    /// Meldung des automatischen Einrichtens (Verwaltungsseite)
    board_msg: String,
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
    let app: App = Arc::new(Mutex::new(Inner { room, ..Default::default() }));

    let admin = Router::new()
        .route("/", get(|| async { html(ADMIN_HTML) }))
        .route("/api/status", get(status))
        .route("/api/wifi/scan", get(wifi_scan))
        .route("/api/wifi/connect", post(wifi_connect))
        .route("/api/connect/pair", post(connect_pair))
        .route("/api/board", get(board_get))
        .route("/api/board/set", post(board_set))
        .route("/api/board/config", get(board_cfg_get).post(board_cfg_set))
        .route("/api/board/log", get(board_log))
        .route("/api/board/reboot", post(board_reboot))
        .route("/api/update", post(self_update))
        .route("/api/firmware", get(fw_list))
        .route("/api/firmware/flash", post(fw_flash))
        .route("/api/job", get(job))
        .route("/api/display", get(display_get).post(display_set))
        .route("/api/room", post(room_set))
        .route("/api/reboot", post(reboot))
        .with_state(app.clone());
    let a = tokio::net::TcpListener::bind("0.0.0.0:8081").await.expect("Port 8081");
    tracing::info!("Verwaltung :8081");
    tokio::spawn(async {
        sys::install_system().await;
        sys::wifi_watchdog().await;
    });
    {
        // Ton über den Pi: Rahmen vom Board → Gateway → Server
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        usb::set_sink(tx);
        tokio::spawn(gateway::run(gateway::UsbIo, rx));
        let a = app.clone();
        usb::spawn(board::find_port, move |v| on_ring(&a, v));
    }
    spawn_display(app.clone());
    tokio::spawn(hint_loop(app.clone()));
    {
        let (a1, a2) = (app.clone(), app.clone());
        tokio::spawn(board::provision_loop(move |m| a1.lock().unwrap().board_msg = m, move || a2.lock().unwrap().room.clone()));
    }
    axum::serve(a, admin).await.unwrap();
}

/// Ring-Ereignis vom Board: {"type":"ring","mode":…,"level":…,"timer_left_ms":…,"timer_total_ms":…}
fn on_ring(app: &App, v: &Value) {
    let mode = v["mode"].as_str().unwrap_or("idle").to_string();
    let left = v["timer_left_ms"].as_u64().unwrap_or(0);
    let total = v["timer_total_ms"].as_u64().unwrap_or(0).max(left);
    let now = Instant::now();
    let timer = (left > 0).then(|| (now + Duration::from_millis(left), (total / 1000).max(1) as u32));
    let level = v["level"].as_u64().map(|l| l.clamp(1, 100) as u32);
    // Setup meldet das Board nur einmal (es wartet dann im Hotspot); alles andere alle 5 s
    let keep = if mode == "setup" { 3600 } else { 15 };
    app.lock().unwrap().ring = Some(Shown { mode, timer, level, until: now + Duration::from_secs(keep) });
}

/// Was jetzt gezeigt wird: Test von Hand vor Board; ohne frische Meldung vom Board nur die Uhr.
fn shown(a: &Inner, now: Instant) -> Option<Shown> {
    a.manual.clone().filter(|m| m.until > now).or_else(|| a.ring.clone().filter(|r| r.until > now && usb::port().is_some()))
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
        let mut backlight = screen::Backlight::find();
        let start = Instant::now();
        let mut was_animating = true;
        let mut dirty = true;
        loop {
            let now = Instant::now();
            let t = start.elapsed().as_millis() as u64;
            let (cur, hint) = {
                let a = app.lock().unwrap();
                (shown(&a, now), a.hint.clone())
            };
            let mode = screen::Mode::parse(cur.as_ref().map(|c| c.mode.as_str()).unwrap_or("idle"));
            let timer = cur.as_ref().and_then(|c| c.timer).and_then(|(end, total)| {
                let left = end.saturating_duration_since(now).as_secs_f32().ceil() as u32;
                (left > 0).then_some((left, total.max(left)))
            });
            let (hhmm, hour) = screen::local_hhmm();
            let night = !(7..22).contains(&hour);
            // Helligkeit: vom Server (über das Board), sonst Nachtmodus 22–7 Uhr mit 10 %
            let level = cur.as_ref().and_then(|c| c.level).unwrap_or(if night { 10 } else { 100 });
            if let Some(b) = backlight.as_mut() {
                b.set(if level <= 30 || night { 12 } else { 100 });
            }
            dirty |= r.set_clock(&hhmm, &hint, if level <= 30 { 150 } else { 255 });
            let animating = mode != screen::Mode::Idle || timer.is_some();
            if animating || was_animating {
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

/// Hinweiszeile unter der Uhr: nur wenn etwas fehlt (kein Netzwerk), sonst steht dort nichts.
async fn hint_loop(app: App) {
    loop {
        let st = sys::status("").await;
        let ip = st["ip"][0].as_str().unwrap_or("").to_string();
        let hint = if ip.is_empty() { "Kein Netzwerk · WLAN einrichten".to_string() } else { String::new() };
        app.lock().unwrap().hint = hint;
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn status(State(app): State<App>) -> Json<Value> {
    let room = app.lock().unwrap().room.clone();
    let mut v = sys::status(&room).await;
    v["board_port"] = json!(usb::port().or_else(board::find_port));
    v["board_silent_s"] = json!(usb::silent_ms().map(|m| m / 1000));
    let shown = shown(&app.lock().unwrap(), Instant::now());
    v["display"] = json!(shown.map(|s| s.mode).unwrap_or_else(|| "idle".into()));
    v["board_msg"] = json!(app.lock().unwrap().board_msg.clone());
    v["gateway"] = json!(gateway::status());
    Json(v)
}

async fn board_cfg_get() -> Json<Value> {
    let c = board::config_full();
    Json(json!({"server": c.server, "has_token": !c.token.is_empty(), "via_pi": c.via_pi}))
}

#[derive(Deserialize)]
struct BoardCfg {
    #[serde(default)]
    server: String,
    #[serde(default)]
    token: String,
    via_pi: Option<bool>,
}
async fn board_cfg_set(Json(c): Json<BoardCfg>) -> Res {
    board::save_config(&c.server, &c.token, c.via_pi).map_err(bad)?;
    Ok(Json(json!({"ok": true})))
}

async fn board_log() -> Json<Value> {
    Json(json!({"lines": usb::log_lines()}))
}

async fn board_reboot() -> Res {
    tokio::task::spawn_blocking(|| board::ask(json!({"cmd": "reboot"}), "reboot", Duration::from_secs(4)))
        .await
        .map_err(|e| bad(e.to_string()))?
        .map(Json)
        .map_err(bad)
}

/// Neues pi-station aus dem Release holen und neu starten (ohne neue SD-Karte).
async fn self_update() -> Res {
    let url = "https://github.com/L8teNever/ida-speaker/releases/download/pi-latest/pi-station-aarch64";
    let bytes = reqwest::get(url)
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| bad(e.to_string()))?
        .bytes()
        .await
        .map_err(|e| bad(e.to_string()))?;
    if bytes.len() < 1_000_000 {
        return Err(bad("Datei zu klein".into()));
    }
    let tmp = "/usr/local/bin/pi-station.new";
    std::fs::write(tmp, &bytes).map_err(|e| bad(e.to_string()))?;
    sys::run("chmod", &["755", tmp]).await.map_err(bad)?;
    std::fs::rename(tmp, "/usr/local/bin/pi-station").map_err(|e| bad(e.to_string()))?;
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = sys::run("systemctl", &["restart", "pi-station"]).await;
    });
    Ok(Json(json!({"ok": true, "msg": "Aktualisiert, startet neu"})))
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
    let now = Instant::now();
    let cur = shown(&a, now);
    let timer = cur.as_ref().and_then(|c| c.timer).map(|(end, total)| json!({"left": end.saturating_duration_since(now).as_secs(), "total": total}));
    Json(json!({"state": cur.as_ref().map(|c| c.mode.clone()).unwrap_or_else(|| "idle".into()), "timer": timer, "from_board": a.ring.as_ref().is_some_and(|r| r.until > now), "room": a.room}))
}

#[derive(Deserialize)]
struct DisplaySet {
    state: String,
    timer: Option<(u32, u32)>,
}
/// Zum Testen: Zustand von Hand setzen, gilt 30 s (danach wieder der Zustand vom Board). "auto" beendet den Test.
async fn display_set(State(app): State<App>, Json(d): Json<DisplaySet>) -> Json<Value> {
    let mut a = app.lock().unwrap();
    let now = Instant::now();
    a.manual = (d.state != "auto").then(|| Shown {
        mode: d.state,
        timer: d.timer.filter(|(l, _)| *l > 0).map(|(l, t)| (now + Duration::from_secs(l as u64), t.max(l))),
        level: None,
        until: now + Duration::from_secs(30),
    });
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
    board::reprovision(); // das Board bekommt den neuen Raum
    Ok(Json(json!({"ok": true})))
}

async fn reboot() -> Res {
    sys::run("systemctl", &["reboot"]).await.map(|_| Json(json!({"ok": true}))).map_err(bad)
}
