//! Spotify Connect pro Raum: Jeder Raum erscheint in der Spotify-App als eigener Lautsprecher (Spotify Premium).
//!
//! Abgespielt wird im Container `spotify` (Ordner `spotify/`): pro Raum ein Chrome mit Spotifys offiziellem Web-Player.
//! Er lädt seine Seite von hier, schickt den Ton als PCM zurück (16 kHz mono, wie Stellas Stimme) und wird über einen
//! WebSocket gesteuert. Der Mischer des Raums legt die Musik unter die Stimme.
//!
//! Anmeldung: nur in IDA (`/api/v1/spotify/login`). Die Seite bekommt ihr Token über diesen Server von IDA.
//!
//! Die Schnittstelle für den Player läuft auf einem eigenen Port (`PLAYER_PORT`), der nur im Docker-Netz erreichbar sein
//! darf: Sie gibt das Spotify-Token heraus. Nie veröffentlichen.

use crate::room::{Hub, Room};
use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Vorrat, bevor Musik losgeht (Samples bei 16 kHz): fängt Schwankungen zwischen Player und Mischer ab.
const PREBUFFER: usize = 3200;
/// Mehr Vorrat gibt es nie, sonst kommt „Pause“ spürbar zu spät.
const MAX_AHEAD: usize = 9600;
/// So lange gilt die Antwort von IDA auf „ist Spotify angemeldet?“.
const LOGIN_OK: Duration = Duration::from_secs(60);
const LOGIN_FAILED: Duration = Duration::from_secs(10);

/// Zustand des Spotify-Geräts eines Raums (für IDA und das Ticket).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Status {
    /// Mit Spotify verbunden, in der App sichtbar.
    pub running: bool,
    /// Name in der Spotify-App.
    pub name: String,
    pub playing: bool,
    pub track: String,
    pub artist: String,
    /// Spotify-Lautstärke in Prozent.
    pub volume: Option<u32>,
    pub error: String,
    /// Cover des Albums (URL bei Spotify), fürs Display.
    pub cover: String,
    pub duration_ms: u64,
    /// Woraus gerade gespielt wird (Playlist-, Album-URI, Lieblingssongs: `spotify:user:…:collection`).
    pub context: String,
    /// Stelle im Lied, als der Zustand gemeldet wurde.
    pub position_ms: u64,
    /// Wann dieser Zustand ankam (für die Stelle beim späteren Weitergeben).
    #[serde(skip)]
    pub at: Option<Instant>,
}

impl Status {
    /// Stelle im Lied jetzt: seit der Meldung ist die Zeit weitergelaufen.
    pub fn position_now(&self) -> u64 {
        let since = match self.at {
            Some(at) if self.playing => at.elapsed().as_millis() as u64,
            _ => 0,
        };
        let p = self.position_ms + since;
        if self.duration_ms > 0 {
            p.min(self.duration_ms)
        } else {
            p
        }
    }

    /// Hat sich etwas geändert, das das Display zeigt?
    fn media_differs(&self, o: &Status) -> bool {
        (
            self.running,
            self.playing,
            &self.track,
            &self.artist,
            &self.cover,
            &self.context,
            self.duration_ms,
            self.position_ms,
        ) != (
            o.running,
            o.playing,
            &o.track,
            &o.artist,
            &o.cover,
            &o.context,
            o.duration_ms,
            o.position_ms,
        )
    }
}

/// Befehle an das Spotify-Gerät eines Raums (von IDA).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", content = "value", rename_all = "snake_case")]
pub enum Ctrl {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
    /// Lautstärke in Prozent.
    Volume(u32),
    /// Lauter (+) oder leiser (−) in Prozentpunkten.
    VolumeBy(i32),
    /// Spotify-URI abspielen (Lied, Album, Playlist, Künstler).
    Load(String),
    /// Messton für den Songtext-Abgleich der Station (nicht für IDA).
    Beep,
}

impl Ctrl {
    pub fn parse(action: &str, value: Option<i64>, uri: &str) -> Option<Self> {
        Some(match action {
            "play" | "resume" => Ctrl::Play,
            "pause" | "stop" => Ctrl::Pause,
            "toggle" => Ctrl::Toggle,
            "next" => Ctrl::Next,
            "prev" | "previous" => Ctrl::Prev,
            "volume" => Ctrl::Volume(value?.clamp(0, 100) as u32),
            "louder" => Ctrl::VolumeBy(value.unwrap_or(10).clamp(1, 100) as i32),
            "quieter" => Ctrl::VolumeBy(-(value.unwrap_or(10).clamp(1, 100) as i32)),
            "load" if uri.starts_with("spotify:") => Ctrl::Load(uri.to_string()),
            _ => return None,
        })
    }
}

/// Antwort auf eine Anfrage der Station (`library`): Listen aus Spotify für den Playlist-Bildschirm.
/// `action`: playlists, tracks (`id` = Playlist, `liked` = Lieblingssongs), search (`q`). Bei Fehlern steht er in `error`.
pub async fn library(hub: &Hub, room: &Room, action: &str, id: &str, q: &str) -> serde_json::Value {
    use serde_json::{Value, json};
    let fail = |e: String| json!({"type": "library", "kind": action, "title": "", "items": [], "error": e});
    let tok = match token(hub, room).await {
        Ok(t) => t,
        Err(e) => return fail(e),
    };
    let (path, query): (String, Vec<(&str, String)>) = match action {
        "playlists" => ("/me/playlists".into(), vec![("limit", "50".into())]),
        "tracks" if id == "liked" => ("/me/tracks".into(), vec![("limit", "50".into())]),
        "tracks" if !id.is_empty() => (
            format!("/playlists/{id}/tracks"),
            vec![("limit", "50".into())],
        ),
        "search" if !q.trim().is_empty() => (
            "/search".into(),
            vec![
                ("q", q.trim().into()),
                ("type", "track,playlist".into()),
                ("limit", "10".into()),
            ],
        ),
        _ => return fail("unbekannte Anfrage".into()),
    };
    let res = match reqwest::Client::new()
        .get(format!("https://api.spotify.com/v1{path}"))
        .bearer_auth(&tok)
        .query(&query)
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return fail(format!("Spotify nicht erreichbar: {e}")),
    };
    let status = res.status();
    let body: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body["error"]["message"].as_str().unwrap_or("").to_string();
        return fail(format!("Spotify HTTP {}: {msg}", status.as_u16()));
    }
    let mut out = reply_items(action, id, &body);
    out["type"] = json!("library");
    out["kind"] = json!(action);
    out["id"] = json!(id);
    out["error"] = json!("");
    out
}

fn artists(t: &serde_json::Value) -> String {
    t["artists"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// Kleinstes Bild, das für die Vorschau in der Liste reicht (ab 60 px). Eigene Playlist-Bilder haben oft
/// keine Größenangabe, dann das letzte der Liste (Spotify sortiert von groß nach klein).
fn thumb(images: &serde_json::Value) -> &str {
    let Some(a) = images.as_array() else {
        return "";
    };
    a.iter()
        .filter(|i| i["width"].as_u64().is_some_and(|w| w >= 60))
        .min_by_key(|i| i["width"].as_u64())
        .or_else(|| a.last())
        .and_then(|i| i["url"].as_str())
        .unwrap_or("")
}

fn track_item(t: &serde_json::Value) -> Option<serde_json::Value> {
    let (name, uri) = (t["name"].as_str()?, t["uri"].as_str()?);
    Some(
        serde_json::json!({"name": name, "sub": artists(t), "uri": uri, "id": t["id"].as_str().unwrap_or(""), "kind": "track", "cover": thumb(&t["album"]["images"])}),
    )
}

fn playlist_item(p: &serde_json::Value) -> Option<serde_json::Value> {
    let (name, uri) = (p["name"].as_str()?, p["uri"].as_str()?);
    // Spotify zählt die Lieder unter `tracks` oder (neuere Schnittstelle) `items`
    let n = p["tracks"]["total"]
        .as_u64()
        .or_else(|| p["items"]["total"].as_u64());
    let sub = n.map(|n| format!("{n} Titel")).unwrap_or_else(|| {
        p["owner"]["display_name"]
            .as_str()
            .unwrap_or("")
            .to_string()
    });
    Some(
        serde_json::json!({"name": name, "sub": sub, "uri": uri, "id": p["id"].as_str().unwrap_or(""), "kind": "playlist", "cover": thumb(&p["images"])}),
    )
}

/// Antwort von Spotify in die Liste für die Station umbauen (title + items)
fn reply_items(action: &str, id: &str, body: &serde_json::Value) -> serde_json::Value {
    use serde_json::json;
    let list = |v: &serde_json::Value| v.as_array().cloned().unwrap_or_default();
    match action {
        "playlists" => {
            let mut items = vec![
                json!({"name": "Lieblingssongs", "sub": "Deine gespeicherten Lieder", "uri": "", "id": "liked", "kind": "playlist"}),
            ];
            items.extend(list(&body["items"]).iter().filter_map(playlist_item));
            json!({"title": "Deine Playlists", "items": items})
        }
        "tracks" => {
            // Eintrag heißt `track` (oder `item` in der neueren Schnittstelle); gelöschte Lieder sind null
            let items: Vec<_> = list(&body["items"])
                .iter()
                .filter_map(|i| {
                    track_item(if i["track"].is_object() {
                        &i["track"]
                    } else {
                        &i["item"]
                    })
                })
                .collect();
            json!({"title": if id == "liked" { "Lieblingssongs" } else { "Playlist" }, "items": items})
        }
        _ => {
            let mut items: Vec<_> = list(&body["playlists"]["items"])
                .iter()
                .filter_map(playlist_item)
                .collect();
            items.extend(list(&body["tracks"]["items"]).iter().filter_map(track_item));
            json!({"title": "Suche", "items": items})
        }
    }
}

/// Angemeldet oder warum nicht.
type Login = Result<(), String>;

/// Letzte Auskunft von IDA pro Raum.
#[derive(Default)]
pub struct Logins(Mutex<HashMap<String, (Instant, Login)>>);

/// Name in der Spotify-App: der Raumname.
fn device_name(room: &Room) -> String {
    let n = room.name();
    let n = n.trim();
    if n.is_empty() {
        "IDA Lautsprecher".into()
    } else {
        n.to_string()
    }
}

/// Frisches Spotify-Token von IDA. Das Ergebnis merkt sich der Server als „angemeldet ja/nein“.
async fn token(hub: &Hub, room: &Room) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default)]
        token: String,
        #[serde(default)]
        detail: String,
    }
    let s = hub.settings();
    let res = match crate::call::device_request(&s, room, "spotify") {
        Err(e) => Err(format!("{e:#}")),
        Ok(req) => match req.send().await {
            Err(e) => Err(format!("IDA nicht erreichbar: {e}")),
            Ok(r) => {
                let status = r.status();
                match r.json::<Reply>().await {
                    Ok(b) if status.is_success() && !b.token.is_empty() => Ok(b.token),
                    Ok(b) if !b.detail.is_empty() => Err(b.detail),
                    _ => Err(format!("IDA gibt kein Spotify-Token (HTTP {status})")),
                }
            }
        },
    };
    let login = res.as_ref().map(|_| ()).map_err(Clone::clone);
    let mut l = hub.spotify.0.lock().unwrap();
    l.insert(room.id(), (Instant::now(), login));
    res
}

async fn logged_in(hub: &Hub, room: &Room) -> Result<(), String> {
    let known = hub.spotify.0.lock().unwrap().get(&room.id()).cloned();
    if let Some((at, r)) = known {
        let valid = if r.is_ok() { LOGIN_OK } else { LOGIN_FAILED };
        if at.elapsed() < valid {
            return r;
        }
    }
    token(hub, room).await.map(|_| ())
}

/// Schnittstelle für den Player-Container (eigener Port, nur Docker-Netz).
pub fn router(hub: Arc<Hub>) -> Router {
    Router::new()
        .route("/rooms", get(rooms))
        .route("/player/{id}", get(page))
        .route("/player/{id}/token", get(get_token))
        .route("/player/{id}/ws", get(ws))
        .route("/player/{id}/audio", post(audio))
        .with_state(hub)
}

/// Räume, für die ein Player laufen soll: pro Zeile Kennung und 1/0 (Player verbunden).
async fn rooms(State(hub): State<Arc<Hub>>) -> String {
    let mut out = String::new();
    for r in hub.rooms() {
        match logged_in(&hub, &r).await {
            Ok(()) => {
                let up = r.spotify_tx.lock().unwrap().is_some();
                out += &format!("{} {}\n", r.id(), up as u8);
            }
            Err(e) => {
                *r.spotify.lock().unwrap() = Status {
                    error: e,
                    ..Status::default()
                }
            }
        }
    }
    out
}

async fn page(State(hub): State<Arc<Hub>>, Path(id): Path<String>) -> Response {
    match hub.room(&id) {
        Some(_) => Html(include_str!("player.html")).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn get_token(State(hub): State<Arc<Hub>>, Path(id): Path<String>) -> Response {
    let Some(room) = hub.room(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match token(&hub, &room).await {
        Ok(t) => t.into_response(),
        Err(e) => (StatusCode::CONFLICT, e).into_response(),
    }
}

async fn ws(State(hub): State<Arc<Hub>>, Path(id): Path<String>, up: WebSocketUpgrade) -> Response {
    match hub.room(&id) {
        Some(room) => up.on_upgrade(move |s| player(room, s)),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Verbindung zur Player-Seite: sie meldet ihren Zustand, der Server schickt Befehle.
async fn player(room: Arc<Room>, mut ws: WebSocket) {
    let name = device_name(&room);
    let (tx, mut rx) = mpsc::unbounded_channel();
    *room.spotify_tx.lock().unwrap() = Some(tx.clone());
    let hello = serde_json::json!({ "action": "name", "value": name }).to_string();
    let mut open = ws.send(Message::Text(hello.into())).await.is_ok();
    let mut check = tokio::time::interval(Duration::from_secs(2));
    let mut last = Status::default();
    while open {
        tokio::select! {
            m = ws.recv() => match m {
                Some(Ok(Message::Text(t))) => {
                    // Messton läuft los: Marke für die Station, auf demselben Weg wie sonst Titel und Stelle
                    if serde_json::from_str::<serde_json::Value>(&t).is_ok_and(|v| v["beep"] == true) {
                        room.send_json(serde_json::json!({"type": "sync", "queue_ms": PREBUFFER / 16}));
                        continue;
                    }
                    let Ok(mut st) = serde_json::from_str::<Status>(&t) else { continue };
                    st.at = Some(Instant::now());
                    st.name = name.clone();
                    if st.running && !last.running {
                        room.log(format!("Spotify: in der App als „{name}“"));
                    }
                    if !st.error.is_empty() && st.error != last.error {
                        room.log(format!("Spotify: {}", st.error));
                    }
                    let media = st.media_differs(&last);
                    last = st.clone();
                    *room.spotify.lock().unwrap() = st;
                    if media {
                        room.send_media();
                    }
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => open = false,
                Some(Ok(_)) => {}
            },
            c = rx.recv() => {
                let Some(c) = c else { break };
                let json = serde_json::to_string(&c).unwrap_or_default();
                open = ws.send(Message::Text(json.into())).await.is_ok();
            }
            // Umbenannt, gelöscht oder von einer neuen Player-Seite abgelöst: die Seite lädt sich dann neu
            _ = check.tick() => {
                let current = room.spotify_tx.lock().unwrap().as_ref().is_some_and(|t| t.same_channel(&tx));
                if !current || room.removed.load(Ordering::Relaxed) || device_name(&room) != name {
                    break;
                }
            }
        }
    }
    let mut cur = room.spotify_tx.lock().unwrap();
    if cur.as_ref().is_some_and(|t| t.same_channel(&tx)) {
        *cur = None;
        let mut s = room.spotify.lock().unwrap();
        s.running = false;
        s.playing = false;
        drop(s);
        room.send_media();
    }
}

/// Ton des Players: endloser Upload, 16 kHz, mono, 16 Bit little endian.
async fn audio(State(hub): State<Arc<Hub>>, Path(id): Path<String>, body: Body) -> StatusCode {
    let Some(room) = hub.room(&id) else {
        return StatusCode::NOT_FOUND;
    };
    let mut body = body.into_data_stream();
    let mut rest: Vec<u8> = Vec::new();
    while let Some(Ok(chunk)) = body.next().await {
        if room.removed.load(Ordering::Relaxed) {
            break;
        }
        rest.extend_from_slice(&chunk);
        let (pairs, odd) = rest.as_chunks::<2>();
        let pcm: Vec<i16> = pairs.iter().map(|b| i16::from_le_bytes(*b)).collect();
        let odd = odd.to_vec();
        rest = odd;
        feed(&room, &pcm);
    }
    StatusCode::NO_CONTENT
}

/// So viele ms Musik liegen im Server vor dem Board (bei laufender Wiedergabe mindestens der Vorrat).
pub fn queue_ms(queued: usize) -> u64 {
    (queued.clamp(PREBUFFER, MAX_AHEAD) / 16) as u64
}

/// Musik in die Warteschlange des Raums. Stille (Pause) geht nicht zum Board.
fn feed(room: &Room, pcm: &[i16]) {
    if pcm.iter().all(|&s| s == 0) {
        return;
    }
    let ahead = room.music_len();
    if ahead == 0 {
        room.push_music(&[0; PREBUFFER]);
    }
    if ahead < MAX_AHEAD {
        room.push_music(pcm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bibliothek_aus_spotify_antwort() {
        use serde_json::json;
        let pl = json!({"items": [{"id": "p1", "name": "Mix", "uri": "spotify:playlist:p1", "tracks": {"total": 12}}, null, {"id": "p2", "name": "Neu", "uri": "spotify:playlist:p2", "items": {"total": 3}}]});
        let r = reply_items("playlists", "", &pl);
        assert_eq!(r["items"][0]["id"], "liked", "Lieblingssongs zuerst");
        assert_eq!(r["items"][1]["sub"], "12 Titel");
        assert_eq!(r["items"][2]["sub"], "3 Titel");
        assert_eq!(
            r["items"].as_array().unwrap().len(),
            3,
            "null-Einträge fallen weg"
        );
        let tr = json!({"items": [{"track": {"name": "Lied", "uri": "spotify:track:t", "id": "t", "artists": [{"name": "A"}, {"name": "B"}]}}, {"track": null}, {"item": {"name": "Neu", "uri": "spotify:track:n", "artists": []}}]});
        let r = reply_items("tracks", "p1", &tr);
        assert_eq!(r["items"].as_array().unwrap().len(), 2);
        assert_eq!(r["items"][0]["sub"], "A, B");
        let se = json!({"playlists": {"items": [null, {"id": "p", "name": "P", "uri": "spotify:playlist:p"}]}, "tracks": {"items": [{"name": "T", "uri": "spotify:track:t", "artists": [{"name": "X"}]}]}});
        let r = reply_items("search", "", &se);
        assert_eq!(r["items"].as_array().unwrap().len(), 2);
        assert_eq!(r["items"][1]["kind"], "track");
        assert_eq!(r["items"][1]["cover"], "", "ohne Bild leer");
        let img = json!([{"url": "gross", "width": 640}, {"url": "mittel", "width": 300}, {"url": "klein", "width": 64}]);
        assert_eq!(thumb(&img), "klein");
        assert_eq!(thumb(&json!([{"url": "eigen", "width": null}])), "eigen");
        assert_eq!(thumb(&json!(null)), "");
    }

    #[test]
    fn befehle_von_ida() {
        assert_eq!(Ctrl::parse("pause", None, ""), Some(Ctrl::Pause));
        assert_eq!(
            Ctrl::parse("volume", Some(140), ""),
            Some(Ctrl::Volume(100))
        );
        assert_eq!(Ctrl::parse("volume", None, ""), None);
        assert_eq!(Ctrl::parse("quieter", None, ""), Some(Ctrl::VolumeBy(-10)));
        assert_eq!(
            Ctrl::parse("load", None, "spotify:track:abc"),
            Some(Ctrl::Load("spotify:track:abc".into()))
        );
        assert_eq!(Ctrl::parse("load", None, "https://evil"), None);
        assert_eq!(Ctrl::parse("tanzen", None, ""), None);
    }

    #[test]
    fn befehle_an_die_player_seite() {
        let json = |c: Ctrl| serde_json::to_string(&c).unwrap();
        assert_eq!(json(Ctrl::Play), r#"{"action":"play"}"#);
        assert_eq!(
            json(Ctrl::VolumeBy(-10)),
            r#"{"action":"volume_by","value":-10}"#
        );
        assert_eq!(
            json(Ctrl::Load("spotify:track:a".into())),
            r#"{"action":"load","value":"spotify:track:a"}"#
        );
    }

    #[tokio::test]
    async fn vorrat_und_stille() {
        let dir = std::env::temp_dir().join(format!("ida-spotify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Hub::load(dir.clone());
        let room = hub.room_for("aa", "Test").unwrap();
        feed(&room, &[0; 320]);
        assert_eq!(room.music_len(), 0, "Pause schickt nichts");
        feed(&room, &[5; 320]);
        assert_eq!(room.music_len(), PREBUFFER + 320);
        for _ in 0..100 {
            feed(&room, &[5; 320]);
        }
        assert!(room.music_len() < MAX_AHEAD + 320);
        let _ = std::fs::remove_dir_all(dir);
    }
}
