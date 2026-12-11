//! WebSocket `/board`: hier verbinden sich die Boards (ESP32). Kein Passwort, das Heimnetz ist vertrauenswürdig.
//!
//! Vom Board (Text/JSON):
//! - `{"type":"hello","id":"aa:bb:cc:dd:ee:ff","name":"Küche","version":"0.1","token":"…"}` – immer als Erstes.
//!   `token` muss stimmen, wenn der Server mit `BOARD_TOKEN` läuft (für den Betrieb übers Internet).
//! - `{"type":"wake"}` – Wake-Word erkannt, danach Mikrofon-Audio schicken
//! - `{"type":"button","action":"mute"|"unmute"|"stop"|"stopword"|"volume_up"|"volume_down"}` (stopword = „Stella stopp“, hält auch Spotify an)
//! - `{"type":"presence","present":true,"name":"Pixel"}` – nur Station: Handy da/weg (Routinen, siehe `routines.rs`)
//! - `{"type":"stats","format":"RMNM","rms":[…],"peak":[…],"out_rms":…,"wakes":…}` – Pegel alle 5 s (Fehlersuche)
//!
//! Vom Board (Binär): Mikrofon-PCM, 16 kHz, mono, 16 Bit, little endian, am besten 20-ms-Blöcke.
//! Das Board schickt Mikrofon-Audio, solange der Zustand `connecting`, `listening` oder `talking` ist.
//!
//! Zum Board (Text/JSON):
//! - `{"type":"welcome","room":"Küche","volume":70,"muted":false}`
//! - `{"type":"state","state":"idle"|"muted"|"connecting"|"listening"|"talking"|"ringing"}`
//! - `{"type":"speech","on":true|false}` – ab dem Wake-Word: gerade spricht jemand (Pegel deutlich über dem Grundrauschen).
//!   Das Board zeigt das am Ring, damit man sieht, was der Server als Sprechen erkennt.
//! - `{"type":"stop"}` – Wiedergabepuffer sofort leeren
//! - `{"type":"screen","on":false}` – nur Station: Display aus (bis Antippen) oder wieder an (Routinen)
//! - `{"type":"volume","value":70}`
//! - `{"type":"wake","level":0..10}` (Wake-Word-Empfindlichkeit, 0 = Standard; auch in `welcome` als `wake_level`)
//! - `{"type":"led","level":10}` (Helligkeit des LED-Rings in Prozent; nachts gedimmt, siehe `night.rs`; auch in `welcome` als `led_level`)
//! - `{"type":"timer","left":290,"total":300}` – nächster Timer des Raums (Wecker nicht) in Sekunden; der Ring zählt
//!   damit selbst herunter. `left` 0 = kein Timer. Kommt nach `welcome` und bei jeder Änderung (gestellt, gelöscht, fällig).
//!
//! Zum Board (Binär): Wiedergabe-PCM (Stimme, Töne und Spotify gemischt), 16 kHz, mono, 16 Bit, little endian,
//! schon im Echtzeit-Takt (640-Byte-Blöcke zu 20 ms).

use crate::call::Cmd;
use crate::room::{Hub, Out, Room};
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use serde::Deserialize;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::mpsc;

pub async fn ws_handler(State(hub): State<Arc<Hub>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| handle(hub, socket))
}

#[derive(Debug, Deserialize)]
struct Hello {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    token: String,
    /// Kommt von der IDA Station (Pi), wenn sie ein Display hat.
    #[serde(default)]
    screen: bool,
}

#[derive(Debug, Deserialize)]
struct FromBoard {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    action: String,
    // "library": Playlist-ID, Suchtext, Spotify-URI
    #[serde(default)]
    id: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    uri: String,
    // "calendar": Zeitraum (YYYY-MM-DD); "home": Prozentwert
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
    #[serde(default)]
    value: Option<i64>,
    // "presence": Handy an der Station da oder weg, Name des Handys
    #[serde(default)]
    present: Option<bool>,
    #[serde(default)]
    name: String,
}

async fn handle(hub: Arc<Hub>, mut socket: WebSocket) {
    let Some((room, version, screen)) = hello(&hub, &mut socket).await else {
        let _ = socket.send(Message::Close(None)).await;
        return;
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
    let serial = room.attach(tx);
    room.has_screen.store(screen, Ordering::Relaxed);
    room.link_changed
        .store(crate::room::now_s(), Ordering::Relaxed);
    room.log(format!("Board verbunden{}", version_note(&version)));
    room.info.lock().unwrap().firmware = version;
    let cfg = hub.settings(); // eine Kopie: das Schloss nicht mehrfach in einem Ausdruck nehmen
    let welcome = serde_json::json!({
        "type": "welcome",
        "room": room.name(),
        "volume": room.cfg().volume,
        "muted": room.muted.load(Ordering::Relaxed),
        "wake_level": cfg.wake_level,
        "led_level": crate::night::level_now(&cfg),
    });
    if socket
        .send(Message::text(welcome.to_string()))
        .await
        .is_ok()
    {
        room.send_timer(); // über die Warteschlange, also nach `welcome`
        room.send_media();
        loop {
            tokio::select! {
                msg = socket.recv() => {
                    match msg {
                        Some(Ok(Message::Text(t))) => on_text(&hub, &room, &t),
                        Some(Ok(Message::Binary(b))) => {
                            let speech_rms = hub.settings.lock().unwrap().speech_rms;
                            room.push_mic(b.to_vec(), speech_rms);
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                        Some(Ok(_)) => {} // Ping/Pong beantwortet axum selbst
                    }
                }
                out = rx.recv() => {
                    let sent = match out {
                        Some(Out::Text(t)) => socket.send(Message::text(t)).await,
                        Some(Out::Pcm(b)) => socket.send(Message::binary(b)).await,
                        None => break, // ein neueres Board mit derselben Kennung hat übernommen
                    };
                    if sent.is_err() {
                        break;
                    }
                }
            }
        }
    }
    room.detach(serial);
    if !room.connected() {
        crate::routines::forget(&room);
    }
    room.link_changed
        .store(crate::room::now_s(), Ordering::Relaxed);
    room.log("Board getrennt");
}

fn version_note(v: &str) -> String {
    if v.is_empty() {
        String::new()
    } else {
        format!(" (Firmware {v})")
    }
}

/// Erste Nachricht lesen: `hello` mit Kennung. Gibt Raum und Firmware-Version zurück.
async fn hello(hub: &Arc<Hub>, socket: &mut WebSocket) -> Option<(Arc<Room>, String, bool)> {
    let first = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match socket.recv().await? {
                Ok(Message::Text(t)) => return Some(t.to_string()),
                Ok(Message::Ping(_) | Message::Pong(_)) => {}
                _ => return None,
            }
        }
    })
    .await
    .ok()??;
    let h: Hello = serde_json::from_str(&first).ok()?;
    if h.kind != "hello" {
        return None;
    }
    if !token_ok(&hub.board_token.lock().unwrap(), &h.token) {
        tracing::warn!(
            "Board {} mit falschem oder fehlendem Schlüssel abgewiesen",
            h.id
        );
        return None;
    }
    Some((hub.room_for(&h.id, &h.name)?, h.version, h.screen))
}

/// Schlüssel prüfen (Vergleich ohne frühen Abbruch). Ohne eingestellten Schlüssel ist alles erlaubt.
fn token_ok(expected: &str, got: &str) -> bool {
    if expected.is_empty() {
        return true;
    }
    let (a, b) = (expected.as_bytes(), got.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn on_text(hub: &Arc<Hub>, room: &Arc<Room>, text: &str) {
    let Ok(m) = serde_json::from_str::<FromBoard>(text) else {
        return;
    };
    match m.kind.as_str() {
        "wake" => {
            if room.muted.load(Ordering::Relaxed) {
                return;
            }
            let _ = room.cmd.send(Cmd::Start {
                source: "Wake-Word".into(),
                announce: None,
            });
        }
        // Pegel der Mikrofon-Kanäle (alle paar Sekunden), nur zur Fehlersuche: in /api/state zu sehen
        "stats" => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
                if v["streaming"] == false
                    && let Some(rms) = v["out_rms"].as_u64()
                {
                    room.learn_noise(rms as u32);
                }
                room.info.lock().unwrap().stats = v;
            }
        }
        "button" => match m.action.as_str() {
            "mute" => set_muted(room, true),
            // Stumm schickt die Taste „unmute“ statt „wake“: ein klingelnder Wecker geht damit auch aus
            "unmute" => {
                crate::timers::stop_ring(room);
                set_muted(room, false);
            }
            "stop" => {
                let _ = room.cmd.send(Cmd::Stop);
            }
            // „Stella stopp“: wie die Taste, und läuft Spotify, wird es auch angehalten
            "stopword" => {
                room.log("Stopp-Wort");
                let _ = room.cmd.send(Cmd::Stop);
                let playing = {
                    let sp = room.spotify.lock().unwrap();
                    sp.running && sp.playing
                };
                if playing {
                    room.music(crate::spotify::Ctrl::Pause);
                }
            }
            "volume_up" => change_volume(hub, room, 10),
            "volume_down" => change_volume(hub, room, -10),
            _ => {}
        },
        // Tippen auf dem Spotify-Screen der Station: toggle, play, pause, next, prev
        "media" => match crate::spotify::Ctrl::parse(&m.action, None, "") {
            Some(
                c @ (crate::spotify::Ctrl::Play
                | crate::spotify::Ctrl::Pause
                | crate::spotify::Ctrl::Toggle
                | crate::spotify::Ctrl::Next
                | crate::spotify::Ctrl::Prev),
            ) => {
                if !room.music(c) {
                    room.log("Display: Spotify ist hier nicht verbunden");
                }
            }
            _ => room.log(format!("Display: unbekannter Befehl {}", m.action)),
        },
        // Songtext-Abgleich: der Player soll den Messton spielen
        "sync" => {
            if room.has_screen.load(Ordering::Relaxed) && !room.music(crate::spotify::Ctrl::Beep) {
                room.log("Display: Spotify ist hier nicht verbunden");
            }
        }
        // Playlists, Lieder und Suche für den Spotify-Teil der Station: playlists, tracks (id), search (q), play (uri)
        "library" => {
            if !room.has_screen.load(Ordering::Relaxed) {
                return;
            }
            if m.action == "play" {
                let ok = m.uri.starts_with("spotify:")
                    && room.music(crate::spotify::Ctrl::Load(m.uri.clone()));
                room.log(if ok {
                    format!("Display: spielt {}", m.uri)
                } else {
                    "Display: Spotify ist hier nicht verbunden".into()
                });
                return;
            }
            let (hub, room) = (hub.clone(), room.clone());
            tokio::spawn(async move {
                let reply = crate::spotify::library(&hub, &room, &m.action, &m.id, &m.q).await;
                room.send_json(reply);
            });
        }
        // Station: Handy da oder weg (löst Routinen aus)
        "presence" => {
            match m.present {
                Some(present) => crate::routines::on_presence(hub, room, present, &m.name),
                None => crate::routines::forget(room), // Handy an der Station entfernt
            }
        }
        // Fotorahmen der Station: Liste der Fotos oder eines davon
        "photo" => {
            if !room.has_screen.load(Ordering::Relaxed) {
                return;
            }
            let (data, room) = (hub.dir.clone(), room.clone());
            tokio::task::spawn_blocking(move || {
                room.send_json(crate::photos::station(&data, &m.action, &m.id));
            });
        }
        // Für die Station: calendar (from, to), home (list, toggle, position), tasks (list, add q, done/undo id) und weather
        "calendar" | "home" | "weather" | "tasks" => {
            if !room.has_screen.load(Ordering::Relaxed) {
                return;
            }
            if m.kind == "home" && m.action != "list" {
                room.log(format!("Display: {} {}", m.action, m.id));
            }
            if m.kind == "tasks" && m.action != "list" {
                room.log(format!("Display: Aufgabe {}", m.action));
            }
            let room = room.clone();
            tokio::spawn(async move {
                let reply = match m.kind.as_str() {
                    "calendar" => crate::home::calendar(&m.from, &m.to).await,
                    "weather" => crate::home::weather().await,
                    "tasks" => crate::home::tasks(&m.action, &m.id, &m.q).await,
                    _ => crate::home::home(&m.action, &m.id, m.value).await,
                };
                room.send_json(reply);
            });
        }
        _ => {}
    }
}

pub fn set_muted(room: &Room, muted: bool) {
    if room.muted.swap(muted, Ordering::Relaxed) != muted {
        room.log(if muted { "Stumm" } else { "Nicht mehr stumm" });
    }
}

pub fn set_volume(hub: &Hub, room: &Room, volume: u32) {
    room.cfg.lock().unwrap().volume = volume.min(100);
    room.send_volume();
    hub.save_rooms();
}

pub fn change_volume(hub: &Hub, room: &Room, delta: i32) {
    {
        let mut c = room.cfg.lock().unwrap();
        c.volume = (c.volume as i32 + delta).clamp(0, 100) as u32;
    }
    room.send_volume();
    hub.save_rooms();
}
