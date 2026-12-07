//! Ton über den Pi: Das Board schickt per USB dieselben Nachrichten wie sonst per WLAN (Rahmen, siehe
//! firmware/main/linkusb.h), der Pi reicht sie über einen WebSocket an den Server weiter und zurück.
//!
//! - Verbunden wird erst, wenn das Board sein `hello` geschickt hat. Es geht bei jedem (Neu-)Verbinden zuerst raus,
//!   weitere `hello` auf derselben Verbindung werden verworfen (der Server erwartet genau eins am Anfang).
//! - Jede Sekunde bekommt das Board einen Herzschlag (Rahmen 0x05) mit dem Zustand der Server-Verbindung.
//!   Bleibt er aus (Pi weg, Ton über den Pi abgeschaltet), wechselt das Board nach 60 s selbst ins WLAN.
//! - Startet das Board neu, verbindet der Pi neu, damit der Server wieder sein `welcome` schickt.

use crate::usb::{Event, frame};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_tungstenite::tungstenite::{self, Message};

static STATUS: Mutex<String> = Mutex::new(String::new());

/// Zustand für die Verwaltungsseite
pub fn status() -> String {
    STATUS.lock().unwrap().clone()
}
fn set_status(s: impl Into<String>) {
    *STATUS.lock().unwrap() = s.into();
}

/// Adresse wie in der Firmware (link.c): "192.168.1.10" → ws://192.168.1.10:8080/board, "host:1234" → ws://host:1234/board,
/// "https://x" → wss://x/board, ws:// und wss:// bleiben.
pub fn ws_url(server: &str) -> String {
    let s = server.trim();
    if s.starts_with("ws://") || s.starts_with("wss://") {
        return s.to_string();
    }
    if let Some((scheme, host)) = s.strip_prefix("https://").map(|h| ("wss", h)).or_else(|| s.strip_prefix("http://").map(|h| ("ws", h))) {
        let host = host.trim_end_matches('/');
        return if host.contains('/') { format!("{scheme}://{host}") } else { format!("{scheme}://{host}/board") };
    }
    if s.contains(':') { format!("ws://{s}/board") } else { format!("ws://{s}:8080/board") }
}

/// Was das Gateway von außen braucht (in Tests ersetzt)
pub trait Io: Send + Sync + 'static {
    /// (Adressen in Reihenfolge: zuerst Cloudflare-Netz, dann öffentlich; Ton über den Pi an?)
    fn config(&self) -> (Vec<String>, bool);
    /// Rahmen ans Board; `droppable` = darf bei Stau verloren gehen
    fn to_board(&self, typ: u8, payload: &[u8], droppable: bool);
    /// Zähler für Neustarts des Boards (usb::opens)
    fn board_restarts(&self) -> u64;
    /// Wartende Wiedergabe zum Board verwerfen
    fn clear_pcm(&self);
    /// Nachricht vom Server für die Station selbst (`media`, `display`; `volume`/`welcome` nur mitgelesen)
    fn for_station(&self, _msg: &Value) {}
}

/// Nachrichten, die nur die Station (Display) angehen
fn is_station_msg(v: &Value) -> bool {
    matches!(v["type"].as_str(), Some("media" | "display" | "library" | "calendar" | "home" | "weather" | "photos" | "photo" | "talk" | "card" | "sync" | "screen"))
}

/// Nachrichten ans Board, die die Station mitliest (Lautstärke für die Anzeige oben); gehen trotzdem ans Board
fn is_peek_msg(v: &Value) -> bool {
    matches!(v["type"].as_str(), Some("volume" | "welcome"))
}

/// hello vom Board mit dem Hinweis, dass hier eine Station mit Display hängt (`screen`)
fn hello_with_screen(first: &[u8]) -> String {
    match serde_json::from_slice::<Value>(first) {
        Ok(mut v) if v.is_object() => {
            v["screen"] = json!(true);
            v.to_string()
        }
        _ => String::from_utf8_lossy(first).into_owned(),
    }
}

pub struct UsbIo;
impl Io for UsbIo {
    fn config(&self) -> (Vec<String>, bool) {
        let c = crate::board::config_full();
        let mut urls = Vec::new();
        if !c.mesh_server.is_empty() && crate::sys::mesh_up() {
            urls.push(c.mesh_server);
        }
        urls.push(c.server);
        (urls, c.via_pi)
    }
    fn to_board(&self, typ: u8, payload: &[u8], droppable: bool) {
        crate::usb::send_frame(typ, payload, droppable);
    }
    fn board_restarts(&self) -> u64 {
        crate::usb::opens()
    }
    fn clear_pcm(&self) {
        crate::usb::clear_pcm();
    }
    fn for_station(&self, msg: &Value) {
        if let Some(f) = STATION.get() {
            f(msg);
        }
    }
}

type StationFn = Box<dyn Fn(&Value) + Send + Sync>;
static STATION: std::sync::OnceLock<StationFn> = std::sync::OnceLock::new();
/// Empfänger für `media`, `display` (und mitgelesen `volume`, `welcome`) vom Server (Display der Station)
pub fn on_station(f: impl Fn(&Value) + Send + Sync + 'static) {
    let _ = STATION.set(Box::new(f));
}

/// Was der Herzschlag meldet (eigener Task, damit ein hängendes Senden zum Server ihn nie aufhält)
#[derive(Clone, Default)]
struct Beat {
    active: bool,
    up: bool,
    problem: u8,
    error: String,
}

fn heartbeat(io: &dyn Io, up: bool, problem: u8, error: &str) {
    let v = json!({"up": up, "problem": problem, "error": error}).to_string();
    io.to_board(frame::STATE, v.as_bytes(), false);
}

/// Antwort des Boards auf `listen` (Songtext-Abgleich)
fn heard(json: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(json).ok().filter(|v| v["type"] == "heard")
}

fn is_stop(json: &[u8]) -> bool {
    serde_json::from_slice::<Value>(json).is_ok_and(|v| v["type"] == "stop")
}

fn is_hello(json: &[u8]) -> bool {
    serde_json::from_slice::<Value>(json).is_ok_and(|v| v["type"] == "hello")
}

/// Problem-Code wie link.h: 2 = nicht erreichbar, 3 = lässt nicht rein (HTTP 4xx)
fn classify(e: &tungstenite::Error) -> (u8, String) {
    match e {
        tungstenite::Error::Http(r) if r.status().is_client_error() => (3, format!("Server lehnt ab: HTTP {}", r.status())),
        tungstenite::Error::Http(r) => (2, format!("Server: HTTP {}", r.status())),
        e => (2, e.to_string()),
    }
}

pub async fn run(io: impl Io, mut rx: UnboundedReceiver<Event>) {
    let io: std::sync::Arc<dyn Io> = std::sync::Arc::new(io);
    let beat = std::sync::Arc::new(Mutex::new(Beat::default()));
    {
        let (io, beat) = (io.clone(), beat.clone());
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(1));
            loop {
                t.tick().await;
                let b = beat.lock().unwrap().clone();
                if b.active {
                    heartbeat(&*io, b.up, b.problem, &b.error);
                }
            }
        });
    }
    // Zustand setzen und sofort einmal melden
    let set_beat = |active: bool, up: bool, problem: u8, error: &str| {
        let mut b = beat.lock().unwrap();
        *b = Beat { active, up, problem, error: error.to_string() };
        if active {
            heartbeat(&*io, up, problem, error);
        }
    };
    // hello mit dem Neustart-Zähler, zu dem es gehört: nach einem Neustart des Boards gilt nur ein frisches
    let mut hello: Option<(Vec<u8>, u64)> = None;
    let mut port_open = false;
    let mut problem: (u8, String) = (1, String::new());
    let mut backoff = Duration::from_secs(1);
    // Fehlversuche über das Cloudflare-Netz: nach 3 in Folge einmal die öffentliche Adresse (Notweg), dann wieder Mesh
    let mut mesh_fails = 0u32;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // ---- Warten, bis es etwas zu verbinden gibt ----
        let (urls, enabled) = io.config();
        if hello.as_ref().is_some_and(|(_, g)| *g != io.board_restarts()) {
            hello = None;
        }
        let active = enabled && port_open;
        {
            let mut b = beat.lock().unwrap();
            if b.active != active || b.up {
                *b = Beat { active, up: false, problem: problem.0, error: problem.1.clone() };
            }
        }
        if !active || hello.is_none() {
            set_status(match (enabled, port_open) {
                (false, _) => "aus (Board nutzt eigenes WLAN)".to_string(),
                (_, false) => "kein Board am USB".to_string(),
                _ => "wartet auf das Board (Ton über den Pi: ab Firmware 0.6)".to_string(),
            });
            tokio::select! {
                ev = rx.recv() => match ev {
                    None => return,
                    Some(Event::Opened) => port_open = true,
                    Some(Event::Closed) => { port_open = false; hello = None; }
                    Some(Event::Frame(frame::JSON_UP, d)) if is_hello(&d) => hello = Some((d, io.board_restarts())),
                    Some(Event::Frame(..)) => {}
                },
                _ = tick.tick() => {}
            }
            continue;
        }
        // ---- Verbinden: zuerst über das Cloudflare-Netz (wenn der Pi im Mesh ist), sonst öffentlich ----
        let via_mesh = urls.len() > 1 && mesh_fails < 3;
        let url = ws_url(if via_mesh { &urls[0] } else { urls.last().map(String::as_str).unwrap_or_default() });
        let way = if via_mesh { "Cloudflare-Netz" } else if urls.len() > 1 { "öffentlich (Notweg)" } else { "öffentlich" };
        if !via_mesh {
            mesh_fails = 0; // nächstes Mal wieder zuerst das Mesh
        }
        set_status(format!("verbindet ({way}) mit {url} …"));
        set_beat(true, false, 1, "");
        let limit = Duration::from_secs(if via_mesh { 6 } else { 10 });
        let conn = tokio::time::timeout(limit, tokio_tungstenite::connect_async(url.as_str())).await;
        if via_mesh && !matches!(conn, Ok(Ok(_))) {
            mesh_fails += 1;
        }
        let mut ws = match conn {
            Ok(Ok((ws, _))) => {
                mesh_fails = 0;
                ws
            }
            Ok(Err(e)) => {
                problem = classify(&e);
                set_status(format!("Fehler: {} (neuer Versuch in {} s)", problem.1, backoff.as_secs()));
                tracing::warn!("Gateway: {url}: {}", problem.1);
                set_beat(true, false, problem.0, &problem.1);
                wait_events(&mut rx, backoff, &mut port_open, &mut hello, &*io).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
            Err(_) => {
                problem = (2, "Zeitüberschreitung beim Verbinden".into());
                set_status(format!("Fehler: {}", problem.1));
                set_beat(true, false, problem.0, &problem.1);
                wait_events(&mut rx, backoff, &mut port_open, &mut hello, &*io).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        let (first, restarts) = hello.clone().unwrap_or_default();
        if ws.send(Message::Text(hello_with_screen(&first).into())).await.is_err() {
            continue;
        }
        tracing::info!("Gateway: verbunden mit {url}");
        set_status(format!("verbunden ({way}) mit {url}"));
        backoff = Duration::from_secs(1);
        set_beat(true, true, 0, "");
        let mut ping = tokio::time::interval(Duration::from_secs(10));
        ping.tick().await;
        let reason = loop {
            tokio::select! {
                ev = rx.recv() => match ev {
                    None => return,
                    Some(Event::Closed) => { port_open = false; hello = None; break "Board abgesteckt".to_string(); }
                    Some(Event::Opened) => { port_open = true; hello = None; break "Board neu am USB".to_string(); }
                    Some(Event::Frame(frame::JSON_UP, d)) => {
                        if is_hello(&d) {
                            // schon gesendet; das Board schickt es beim Verbinden noch einmal
                        } else if let Some(v) = heard(&d) {
                            io.for_station(&v); // Messton gehört: nur für die Station
                        } else if ws.send(Message::Text(String::from_utf8_lossy(&d).into_owned().into())).await.is_err() {
                            break "Senden fehlgeschlagen".to_string();
                        }
                    }
                    Some(Event::Frame(frame::PCM_UP, d)) => {
                        if ws.send(Message::Binary(d.into())).await.is_err() {
                            break "Senden fehlgeschlagen".to_string();
                        }
                    }
                    Some(Event::Frame(..)) => {}
                },
                msg = ws.next() => match msg {
                    Some(Ok(Message::Text(t))) => {
                        let b = t.as_bytes();
                        if let Ok(v) = serde_json::from_slice::<Value>(b) {
                            if is_station_msg(&v) {
                                io.for_station(&v);
                                continue;
                            }
                            if is_peek_msg(&v) {
                                io.for_station(&v);
                            }
                        }
                        if is_stop(b) {
                            io.clear_pcm(); // „stop“: nichts Gestautes mehr abspielen
                        }
                        if b.len() <= frame::MAX {
                            io.to_board(frame::JSON_DOWN, b, false);
                        } else {
                            tracing::warn!("Gateway: Nachricht vom Server zu lang ({} B), verworfen", b.len());
                        }
                    }
                    Some(Ok(Message::Binary(b))) => {
                        for chunk in b.chunks(1024) {
                            io.to_board(frame::PCM_DOWN, chunk, true);
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break "Server hat getrennt".to_string(),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break e.to_string(),
                },
                _ = tick.tick() => {
                    if !io.config().1 { break "Ton über den Pi abgeschaltet".to_string(); }
                    if io.board_restarts() != restarts {
                        hello = None; // auf das frische hello warten, sonst verpasst das Board sein welcome
                        break "Board neu gestartet".to_string();
                    }
                }
                _ = ping.tick() => {
                    if ws.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break "Ping fehlgeschlagen".to_string();
                    }
                }
            }
        };
        tracing::info!("Gateway: getrennt ({reason})");
        let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
        io.clear_pcm();
        problem = (2, reason);
        set_beat(port_open && io.config().1, false, problem.0, &problem.1);
    }
}

/// Pause vor dem nächsten Versuch; Port-Ereignisse und neue hello dabei mitnehmen
async fn wait_events(rx: &mut UnboundedReceiver<Event>, d: Duration, port_open: &mut bool, hello: &mut Option<(Vec<u8>, u64)>, io: &dyn Io) {
    let end = tokio::time::Instant::now() + d;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(end) => return,
            ev = rx.recv() => match ev {
                None => return,
                Some(Event::Opened) => *port_open = true,
                Some(Event::Closed) => { *port_open = false; *hello = None; return; }
                Some(Event::Frame(frame::JSON_UP, dd)) if is_hello(&dd) => *hello = Some((dd, io.board_restarts())),
                Some(Event::Frame(..)) => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn urls() {
        assert_eq!(ws_url("192.168.1.10"), "ws://192.168.1.10:8080/board");
        assert_eq!(ws_url("host:1234"), "ws://host:1234/board");
        assert_eq!(ws_url("https://ida.example.com/"), "wss://ida.example.com/board");
        assert_eq!(ws_url("https://ida.example.com/api/v1/speaker/board"), "wss://ida.example.com/api/v1/speaker/board");
        assert_eq!(ws_url("wss://a/b"), "wss://a/b");
    }

    #[derive(Clone)]
    struct TestIo {
        urls: Vec<String>,
        sent: Arc<Mutex<Vec<(u8, Vec<u8>)>>>,
        restarts: Arc<AtomicU64>,
        station: Arc<Mutex<Vec<Value>>>,
    }
    impl Io for TestIo {
        fn config(&self) -> (Vec<String>, bool) {
            (self.urls.clone(), true)
        }
        fn to_board(&self, typ: u8, payload: &[u8], _: bool) {
            self.sent.lock().unwrap().push((typ, payload.to_vec()));
        }
        fn board_restarts(&self) -> u64 {
            self.restarts.load(Ordering::SeqCst)
        }
        fn clear_pcm(&self) {}
        fn for_station(&self, msg: &Value) {
            self.station.lock().unwrap().push(msg.clone());
        }
    }

    /// hello, wie es beim Server ankommt: mit `screen`
    fn sent_hello(m: Message) -> Value {
        let v: Value = serde_json::from_slice(m.into_data().as_ref()).unwrap();
        assert_eq!(v["screen"], true, "Station meldet ihr Display");
        v
    }

    async fn wait_for(io: &TestIo, f: impl Fn(&[(u8, Vec<u8>)]) -> bool) {
        for _ in 0..500 {
            if f(&io.sent.lock().unwrap()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("nicht eingetroffen: {:?}", io.sent.lock().unwrap().iter().map(|(t, d)| (*t, d.len())).collect::<Vec<_>>());
    }

    fn up_count(s: &[(u8, Vec<u8>)], up: bool) -> usize {
        s.iter().filter(|(t, d)| *t == frame::STATE && serde_json::from_slice::<Value>(d).unwrap()["up"] == up).count()
    }

    /// Mit einem Attrappen-Server: hello zuerst und nur einmal, JSON und PCM 1:1 in beide Richtungen,
    /// nach dem Trennen bekommt das Board „getrennt“ und das hello geht beim Neuverbinden wieder zuerst raus.
    #[tokio::test]
    async fn gateway_with_mock_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/board", listener.local_addr().unwrap());
        // Mesh-Adresse, die nicht antwortet (Port zu): nach 3 Versuchen nimmt das Gateway die zweite Adresse
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap(); // sofort wieder frei
        let io = TestIo { urls: vec![format!("ws://{dead}/board"), url], sent: Arc::default(), restarts: Arc::default(), station: Arc::default() };
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(run(io.clone(), rx));
        let hello = br#"{"type":"hello","id":"aa:bb","version":"0.6.0"}"#.to_vec();
        let hello_srv = json!({"type": "hello", "id": "aa:bb", "version": "0.6.0", "screen": true});
        tx.send(Event::Opened).unwrap();
        tx.send(Event::Frame(frame::JSON_UP, hello.clone())).unwrap();

        // 1. Verbindung
        let (sock, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
        let first = ws.next().await.unwrap().unwrap();
        assert_eq!(sent_hello(first), hello_srv);
        wait_for(&io, |s| up_count(s, true) > 0).await;
        // weiteres hello wird verworfen, dann wake und Mikrofon
        tx.send(Event::Frame(frame::JSON_UP, hello.clone())).unwrap();
        tx.send(Event::Frame(frame::JSON_UP, br#"{"type":"wake"}"#.to_vec())).unwrap();
        tx.send(Event::Frame(frame::PCM_UP, vec![1u8; 640])).unwrap();
        let m = ws.next().await.unwrap().unwrap();
        assert_eq!(m, Message::Text(r#"{"type":"wake"}"#.into()));
        let m = ws.next().await.unwrap().unwrap();
        assert_eq!(m, Message::Binary(vec![1u8; 640].into()));
        // Server → Board
        ws.send(Message::Text(r#"{"type":"welcome","volume":40}"#.into())).await.unwrap();
        ws.send(Message::Text(r#"{"type":"media","playing":true,"track":"Lied"}"#.into())).await.unwrap();
        ws.send(Message::Text(r#"{"type":"display","until":123}"#.into())).await.unwrap();
        ws.send(Message::Text(r#"{"type":"talk","heard":"Hallo"}"#.into())).await.unwrap();
        ws.send(Message::Text(r#"{"type":"card","big":"56"}"#.into())).await.unwrap();
        ws.send(Message::Text(r#"{"type":"screen","on":false}"#.into())).await.unwrap();
        ws.send(Message::Binary(vec![9u8; 3000].into())).await.unwrap();
        wait_for(&io, |s| s.iter().filter(|(t, _)| *t == frame::PCM_DOWN).count() == 3).await;
        {
            // media/display gehen an die Station, nicht ans Board; welcome liest die Station mit (Lautstärke)
            let st = io.station.lock().unwrap();
            assert_eq!(st.len(), 6);
            assert_eq!(st[5]["on"], false, "Display aus (Routine) geht an die Station");
            assert_eq!(st[3]["heard"], "Hallo");
            assert_eq!(st[4]["big"], "56");
            assert_eq!(st[0]["volume"], 40);
            assert_eq!(st[1]["track"], "Lied");
            assert_eq!(st[2]["until"], 123);
            let s = io.sent.lock().unwrap();
            assert!(!s.iter().any(|(t, d)| *t == frame::JSON_DOWN && String::from_utf8_lossy(d).contains("media")));
            assert!(s.iter().any(|(t, d)| *t == frame::JSON_DOWN && d.as_slice() == br#"{"type":"welcome","volume":40}"#));
            let pcm: Vec<usize> = s.iter().filter(|(t, _)| *t == frame::PCM_DOWN).map(|(_, d)| d.len()).collect();
            assert_eq!(pcm, [1024, 1024, 952]);
        }
        // Server trennt → Board bekommt „getrennt“, Pi verbindet neu, hello wieder zuerst
        ws.close(None).await.unwrap();
        drop(ws);
        wait_for(&io, |s| up_count(s, false) > 1).await;
        let (sock, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
        let first = ws.next().await.unwrap().unwrap();
        assert_eq!(sent_hello(first), hello_srv);
        // Board neu gestartet → trennen und erst mit frischem hello neu verbinden
        io.restarts.fetch_add(1, Ordering::SeqCst);
        assert!(ws.next().await.is_none_or(|m| m.is_err() || matches!(m, Ok(Message::Close(_)))));
        assert!(tokio::time::timeout(Duration::from_millis(2500), listener.accept()).await.is_err(), "ohne neues hello kein Verbinden");
        tx.send(Event::Frame(frame::JSON_UP, hello.clone())).unwrap();
        let (sock, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept()).await.unwrap().unwrap();
        let mut ws2 = tokio_tungstenite::accept_async(sock).await.unwrap();
        let first = ws2.next().await.unwrap().unwrap();
        assert_eq!(sent_hello(first), hello_srv);
        // Board abgesteckt → kein Neuverbinden mehr
        tx.send(Event::Closed).unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(1500), listener.accept()).await.is_err());
        drop(ws);
    }
}
