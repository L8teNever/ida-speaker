//! Ein Gespräch mit IDA pro Raum: Ticket über den Geräte-Schlüssel holen, WebSocket `/live?mode=speaker` öffnen,
//! Mikrofon des Boards hochschicken (PCM 16 kHz) und Stellas Stimme (PCM 24 kHz) zum Board bringen.
//! Dasselbe Protokoll wie beim Pi-Lautsprecher.

use crate::card;
use crate::config::Settings;
use crate::dsp::Downsampler;
use crate::room::{CallPhase, Hub, RATE, Room, now_ms};
use crate::timers;
use crate::tones::{self, Beep};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

pub enum Cmd {
    /// Gespräch starten (Wake-Word vom Board oder Knopf auf der Website).
    Start {
        source: String,
        /// Meldung von IDA: sie spricht von sich aus (kein Wake-Word); das Gespräch bleibt danach für eine Antwort offen.
        announce: Option<String>,
    },
    /// Laufendes Gespräch beenden.
    Stop,
    /// Raum wurde gelöscht.
    Quit,
}

#[derive(Debug, Deserialize)]
pub struct Ticket {
    pub ticket: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub busy: bool,
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("http client")
}

/// Was beim Ticket mitgeht: Anweisungen, Smart Home und die laufenden Timer dieses Raums.
pub fn ticket_body(
    s: &Settings,
    room: &Room,
    announce: Option<&str>,
    voice_routines: Vec<serde_json::Value>,
) -> serde_json::Value {
    let prompt = [s.prompt.trim(), room.cfg().prompt.trim()]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let timers: Vec<_> = room
        .timer_list()
        .into_iter()
        .map(|t| serde_json::json!({ "label": t.label, "due": t.due, "alarm": t.alarm }))
        .collect();
    // Name in der Spotify-App (leer, solange Spotify hier nicht verbunden ist): dann steuert IDA dieses Gerät
    // oneshot: ein Wake-Word = ein Befehl. IDA begrüßt nicht, führt aus, antwortet kurz und legt auf.
    // music_playing: Spotify spielt hier gerade – „lauter/leiser“ meint dann zuerst die Musik, nicht den ganzen Raum.
    let music_playing = {
        let sp = room.spotify.lock().unwrap();
        sp.running && sp.playing
    };
    serde_json::json!({
        "prompt": prompt,
        "smart_home": s.smart_home,
        // Meldung: kein Ein-Befehl-Modus, IDA beginnt mit dem Text und hört danach auf eine Antwort
        "oneshot": announce.is_none(),
        "announce": announce.unwrap_or(""),
        "spotify": room.spotify_name(),
        "timers": timers,
        "volume": room.cfg().volume,
        "music_playing": music_playing,
        // Station mit Display: IDA bietet dann das Werkzeug „Bildschirm anzeigen“ an
        "display": room.has_screen.load(Ordering::Relaxed),
        // Routinen mit Sprachbefehl: IDA erkennt die Sätze, prüft die Bedingung und startet sie mit dem Werkzeug „routine_starten“
        "voice_routines": voice_routines,
    })
}

/// Anfrage an IDAs Voice-Dienst als dieser Raum (`/device/<path>` mit Gerätename und Schlüssel).
pub fn device_request(
    s: &Settings,
    room: &Room,
    path: &str,
) -> anyhow::Result<reqwest::RequestBuilder> {
    let cfg = room.cfg();
    let key = if cfg.device_key.is_empty() {
        &s.ida.device_key
    } else {
        &cfg.device_key
    };
    if s.ida.url.is_empty() || cfg.device_name.is_empty() || key.is_empty() {
        anyhow::bail!("IDA ist noch nicht eingerichtet (Adresse, Gerätename, Schlüssel)");
    }
    Ok(http()
        .post(format!("{}/device/{path}", s.ida.url))
        .header("x-device-name", &cfg.device_name)
        .header("x-device-key", key)
        .headers(access_headers(s)))
}

/// Holt ein Ticket (gilt eine Minute).
pub async fn ticket(
    s: &Settings,
    room: &Room,
    announce: Option<&str>,
    voice_routines: Vec<serde_json::Value>,
) -> anyhow::Result<Ticket> {
    let cfg = room.cfg();
    let res = device_request(s, room, "ticket")?
        .json(&ticket_body(s, room, announce, voice_routines))
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("IDA nicht erreichbar: {e}"))?;
    let json = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("json"));
    let to_access = res
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("cloudflareaccess.com"));
    match res.status().as_u16() {
        200 if json => Ok(res.json().await?),
        _ if to_access => anyhow::bail!(
            "Cloudflare Access verlangt eine Anmeldung – Service-Token eintragen oder in Access freigeben"
        ),
        401 | 403 if !json => anyhow::bail!(
            "Cloudflare Access blockt – der Service-Token ist falsch oder an der Voice-App nicht freigegeben"
        ),
        403 => anyhow::bail!(
            "IDA lehnt den Raum ab – Gerätename „{}“ oder Schlüssel falsch, oder nicht in VOICE_DEVICES",
            cfg.device_name
        ),
        404 => anyhow::bail!(
            "Unter dieser Adresse läuft kein IDA-Voice-Dienst mit Lautsprecher-Unterstützung"
        ),
        200 => {
            anyhow::bail!("Unter dieser Adresse antwortet etwas anderes als der IDA-Voice-Dienst")
        }
        s => anyhow::bail!("IDA antwortet mit HTTP {s}"),
    }
}

/// Cloudflare Access vor der Voice-Domain: Service-Token als Header (bei Ticket und WebSocket).
pub fn access_headers(s: &Settings) -> reqwest::header::HeaderMap {
    let mut h = reqwest::header::HeaderMap::new();
    let (id, secret) = (&s.ida.access_client_id, &s.ida.access_client_secret);
    if !id.is_empty()
        && !secret.is_empty()
        && let (Ok(i), Ok(s)) = (id.parse(), secret.parse())
    {
        h.insert("cf-access-client-id", i);
        h.insert("cf-access-client-secret", s);
    }
    h
}

pub fn ws_url(base: &str, ticket: &str) -> String {
    let base = base.trim_end_matches('/');
    let ws = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_string()
    };
    format!("{ws}/live?ticket={ticket}&mode=speaker")
}

fn ws_request(
    s: &Settings,
    ticket: &str,
) -> anyhow::Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut req = ws_url(&s.ida.url, ticket).into_client_request()?;
    for (k, v) in access_headers(s).iter() {
        req.headers_mut().insert(k.clone(), v.clone());
    }
    Ok(req)
}

#[derive(Debug, Deserialize)]
struct ServerMsg {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    who: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    running: bool,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    rate: Option<u32>,
    // "timer": Timer/Wecker stellen oder löschen (action = set/cancel, due = Unix-Zeit, label, alarm)
    #[serde(default)]
    action: String,
    #[serde(default)]
    due: u64,
    #[serde(default)]
    label: String,
    #[serde(default)]
    alarm: bool,
    // "music": Spotify steuern (action = play, pause, next, volume, load …)
    #[serde(default)]
    value: Option<i64>,
    #[serde(default)]
    uri: String,
    // "display": Display der Station an bis `until` (Unix-Zeit, Sekunden; 0 = wieder normal)
    #[serde(default)]
    until: u64,
    // "display": bestimmte Seite zeigen (clock, timer, media), geht nach etwa 90 s von selbst zurück
    #[serde(default)]
    page: String,
    // "routine": Routine mit Sprachbefehl starten (Kennung)
    #[serde(default)]
    id: String,
}

/// So lange darf IDA still an einem Auftrag arbeiten, bevor die Stille-Regel wieder gilt.
const WORK_MAX: Duration = Duration::from_secs(180);

/// So schickt IDA Stellas Stimme (PCM 24 kHz).
const IDA_VOICE_RATE: u32 = 24_000;

/// Bytes von IDA (16 Bit, little endian) in Samples; ein halbes Sample am Ende wartet auf das nächste Paket.
pub fn pcm_from_bytes(carry: &mut Option<u8>, bytes: &[u8]) -> Vec<i16> {
    let mut all = Vec::with_capacity(bytes.len() + 1);
    all.extend(carry.take());
    all.extend_from_slice(bytes);
    if all.len() % 2 == 1 {
        *carry = all.pop();
    }
    all.as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect()
}

pub fn rms_bytes(b: &[u8]) -> u32 {
    let n = b.len() / 2;
    if n == 0 {
        return 0;
    }
    let sum: f64 = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| {
            let s = i16::from_le_bytes(*c) as f64;
            s * s
        })
        .sum();
    (sum / n as f64).sqrt() as u32
}

/// Nimmt Befehle (Wake-Word, Knopf) entgegen und führt pro Raum immer höchstens ein Gespräch.
pub async fn run(hub: Arc<Hub>, room: Arc<Room>, mut cmds: mpsc::UnboundedReceiver<Cmd>) {
    while let Some(cmd) = cmds.recv().await {
        let (source, announce) = match cmd {
            Cmd::Start { source, announce } => (source, announce),
            Cmd::Stop => {
                timers::stop_ring(&room);
                continue;
            }
            Cmd::Quit => return,
        };
        // Klingelt ein Timer/Wecker, beendet der Name nur das Klingeln
        if timers::stop_ring(&room) {
            if drain(&mut cmds) {
                return;
            }
            continue;
        }
        if !room.connected() {
            room.log(format!("Gespräch ({source}): kein Board verbunden"));
            continue;
        }
        let result = match talk(&hub, &room, &mut cmds, announce.as_deref()).await {
            Ok(r) => r,
            Err(e) => {
                room.log(format!("Gespräch: {e:#}"));
                if hub.settings().tones {
                    room.play(&tones::tone(Beep::Error));
                }
                format!("Fehler: {e:#}")
            }
        };
        room.set_mic(None);
        room.set_call_phase(CallPhase::Idle);
        if room.has_screen.load(Ordering::Relaxed) {
            room.send_json(card::end());
        }
        {
            let mut i = room.info.lock().unwrap();
            i.last_result = format!("{source}: {result}");
            i.last_call_at = crate::room::now_s();
        }
        // Befehle, die während des Gesprächs auflaufen (z. B. doppelt erkanntes Wake-Word), verwerfen
        if drain(&mut cmds) {
            return;
        }
    }
}

/// Verwirft wartende Befehle. `true` = der Raum wurde gelöscht.
fn drain(cmds: &mut mpsc::UnboundedReceiver<Cmd>) -> bool {
    while let Ok(c) = cmds.try_recv() {
        if matches!(c, Cmd::Quit) {
            return true;
        }
    }
    false
}

async fn talk(
    hub: &Arc<Hub>,
    room: &Arc<Room>,
    cmds: &mut mpsc::UnboundedReceiver<Cmd>,
    announce: Option<&str>,
) -> anyhow::Result<String> {
    let s = hub.settings();
    room.set_call_phase(CallPhase::Connecting);
    if s.tones {
        room.play(&tones::tone(Beep::Listen));
    }
    // Mikrofon schon beim Verbinden mitschneiden (bis 16 s): beim Wake-Word zählt jedes Wort
    let (mic_tx, mut mic_rx) = mpsc::channel::<Vec<u8>>(800);
    room.set_mic(Some(mic_tx));
    let voice_routines = {
        let (hour, _) = crate::night::berlin_hm(crate::room::now_s());
        crate::routines::voice_list(&hub.routines.lock().unwrap(), &room.id(), hour)
    };
    let t = ticket(&s, room, announce, voice_routines).await?;
    if t.busy {
        anyhow::bail!(
            "{} ist gerade in zwei Gesprächen",
            if t.name.is_empty() { "IDA" } else { &t.name }
        );
    }
    let (ws, _) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(ws_request(&s, &t.ticket)?),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Verbindung zu IDA dauert zu lange"))??;
    let (mut tx, mut rx) = ws.split();
    room.set_call_phase(CallPhase::Active);
    room.info.lock().unwrap().texts.clear();
    // Antwort-Karte auf dem Display der Station
    let screen = room.has_screen.load(Ordering::Relaxed);
    let mut shown = card::Talk::default();
    if screen {
        room.send_json(card::start());
    }
    room.log("Gespräch verbunden");

    let started = Instant::now();
    let max = Duration::from_secs(s.max_minutes as u64 * 60);
    let silence = Duration::from_secs(s.silence_end_s as u64);
    let mut last_activity = Instant::now();
    let mut ending: Option<Instant> = None;
    let mut outcome = String::from("beendet");
    let mut carry: Option<u8> = None;
    // Stellas Stimme kommt mit 24 kHz, das Board spielt mit 16 kHz
    let mut voice_rate = IDA_VOICE_RATE;
    let mut down = Downsampler::new(voice_rate, RATE);
    let mut pcm16: Vec<i16> = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut batch: Vec<u8> = Vec::with_capacity(1600);
    let mut board_gone = false;
    // Ein Werkzeug läuft bzw. Ida arbeitet im Hintergrund: dann nicht wegen Stille auflegen
    let mut tool_since: Option<Instant> = None;
    let mut ida_since: Option<Instant> = None;

    loop {
        tokio::select! {
            Some(pcm) = mic_rx.recv() => {
                if ending.is_none() {
                    batch.extend_from_slice(&pcm);
                    if batch.len() >= 1280 { // 40 ms
                        tx.send(Message::binary(std::mem::take(&mut batch))).await?;
                    }
                }
            }
            msg = rx.next() => {
                let Some(msg) = msg else { break };
                match msg? {
                    Message::Binary(b) => {
                        pcm16.clear();
                        down.process(&pcm_from_bytes(&mut carry, &b), &mut pcm16);
                        room.play(&pcm16);
                        last_activity = Instant::now();
                    }
                    Message::Text(t) => {
                        let Ok(m) = serde_json::from_str::<ServerMsg>(&t) else { continue };
                        match m.kind.as_str() {
                            "ready" => {
                                // Andere Rate als 24 kHz: Umrechnung anpassen (nur nach unten möglich)
                                if let Some(r) = m.rate.filter(|r| *r != voice_rate && *r > RATE) {
                                    voice_rate = r;
                                    down = Downsampler::new(r, RATE);
                                } else if m.rate.is_some_and(|r| r <= RATE) {
                                    room.log(format!("IDA sendet {} Hz – das wird nicht umgerechnet", m.rate.unwrap_or(0)));
                                }
                            }
                            "text" => {
                                match m.who.as_str() {
                                    "ida_frage" => ida_since = Some(Instant::now()),
                                    "ida" => ida_since = None,
                                    _ => {}
                                }
                                room.said(&m.who, &m.text);
                                shown.add(&m.who, &m.text, Instant::now());
                                last_activity = Instant::now();
                            }
                            "tool" => {
                                if m.running { room.log(format!("Werkzeug: {}", m.name)); }
                                tool_since = m.running.then(Instant::now);
                                last_activity = Instant::now();
                            }
                            "interrupted" => { carry = None; down.reset(); room.clear_playback(); shown.interrupted(); }
                            "timer" => match m.action.as_str() {
                                "set" if m.due > 0 => timers::set(hub, room, &m.label, m.due, m.alarm),
                                "cancel" => {
                                    let n = timers::cancel(hub, room, &m.label);
                                    room.log(format!("Timer: {n} gelöscht"));
                                }
                                _ => room.log(format!("Timer: unbekannter Befehl {}", m.action)),
                            },
                            // "volume": Lautstärke des ganzen Raums (Stimme und Musik), action = set (value 0–100) oder step (value ±)
                            "volume" => {
                                let v = m.value.unwrap_or(0);
                                match m.action.as_str() {
                                    "set" => crate::board::set_volume(hub, room, v.clamp(0, 100) as u32),
                                    "step" => crate::board::change_volume(hub, room, v.clamp(-100, 100) as i32),
                                    _ => {}
                                }
                                room.log(format!("Lautstärke: {} %", room.cfg().volume));
                            }
                            "music" => {
                                let msg = match crate::spotify::Ctrl::parse(&m.action, m.value, &m.uri).map(|c| room.music(c)) {
                                    Some(true) => format!("Musik: {}", m.action),
                                    Some(false) => "Musik: Spotify ist in diesem Raum nicht verbunden".into(),
                                    None => format!("Musik: unbekannter Befehl {}", m.action),
                                };
                                room.log(msg);
                            }
                            "routine" => {
                                let found = hub.routines.lock().unwrap().iter().find(|r| r.id == m.id && r.when == "said" && r.enabled).cloned();
                                match found {
                                    Some(r) => {
                                        room.log(format!("Sprachbefehl: Routine „{}“", r.name));
                                        let (hub, room) = (hub.clone(), room.clone());
                                        tokio::spawn(async move { crate::routines::run(&hub, &room, &r).await });
                                    }
                                    None => room.log("Sprachbefehl: Routine nicht gefunden"),
                                }
                            }
                            "card" => {
                                if let Some(c) = card::card(&t).filter(|_| screen) {
                                    // erst die Mitschrift: sonst räumt der neue Zug die Karte gleich wieder weg
                                    if let Some(v) = shown.take() {
                                        room.send_json(v);
                                    }
                                    room.send_json(c);
                                    room.log("Display: Karte (von IDA)");
                                }
                            }
                            "display" => {
                                if !room.has_screen.load(Ordering::Relaxed) {
                                    room.log("Display: an diesem Lautsprecher gibt es keins");
                                } else if !m.page.is_empty() {
                                    room.send_json(serde_json::json!({ "type": "display", "page": m.page }));
                                    room.log(format!("Display: Seite {} (von IDA)", m.page));
                                } else {
                                    room.send_json(serde_json::json!({ "type": "display", "until": m.until }));
                                    room.log(if m.until > 0 { "Display: an (von IDA)".to_string() } else { "Display: wieder normal".to_string() });
                                }
                            }
                            "end" => {
                                outcome = if m.reason.is_empty() { "aufgelegt".into() } else { m.reason };
                                ending.get_or_insert_with(Instant::now);
                            }
                            "error" => {
                                outcome = format!("Fehler: {}", m.message);
                                room.log(format!("IDA: {}", m.message));
                                ending.get_or_insert_with(Instant::now);
                            }
                            _ => {}
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            Some(cmd) = cmds.recv() => {
                match cmd {
                    Cmd::Stop => {
                        outcome = "beendet".into();
                        let _ = tx.send(Message::text(r#"{"type":"end"}"#)).await;
                        room.clear_playback();
                        break;
                    }
                    Cmd::Quit => {
                        outcome = "Raum gelöscht".into();
                        board_gone = true;
                        break;
                    }
                    Cmd::Start { .. } => {}
                }
            }
            _ = tick.tick() => {
                // gesammelt alle 250 ms: die Mitschrift kommt in vielen kleinen Stücken
                if let Some(v) = shown.take().filter(|_| screen) {
                    room.send_json(v);
                }
                if !room.connected() {
                    outcome = "Board getrennt".into();
                    board_gone = true;
                    break;
                }
                let working = [tool_since, ida_since].into_iter().flatten().any(|t| t.elapsed() < WORK_MAX);
                if room.playing() || working || room.speaking() {
                    last_activity = Instant::now();
                }
                if let Some(at) = ending {
                    // Erst ausspielen, was noch in der Warteschlange liegt, dann schließen
                    if !room.playing() || at.elapsed() > Duration::from_secs(20) {
                        break;
                    }
                } else if last_activity.elapsed() > silence {
                    outcome = "Stille".into();
                    let _ = tx.send(Message::text(r#"{"type":"end"}"#)).await;
                    ending = Some(Instant::now());
                } else if started.elapsed() > max {
                    outcome = "Zeitlimit".into();
                    let _ = tx.send(Message::text(r#"{"type":"end"}"#)).await;
                    ending = Some(Instant::now());
                }
            }
        }
    }
    room.set_mic(None);
    let _ = tx.close().await;
    if board_gone {
        room.clear_queue_quiet();
    } else {
        // Rest abspielen lassen (höchstens 15 s), dann Schlusston
        let until = now_ms() + 15_000;
        while room.playing() && room.connected() && now_ms() < until {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if s.tones {
            room.play(&tones::tone(Beep::End));
        }
    }
    room.log(format!("Gespräch zu Ende ({outcome})"));
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_urls() {
        assert_eq!(
            ws_url("http://10.0.0.5:8086", "a.b.c"),
            "ws://10.0.0.5:8086/live?ticket=a.b.c&mode=speaker"
        );
        assert_eq!(
            ws_url("https://voice.example.com/", "t"),
            "wss://voice.example.com/live?ticket=t&mode=speaker"
        );
    }

    #[test]
    fn halbe_samples_warten() {
        let mut carry = None;
        assert_eq!(pcm_from_bytes(&mut carry, &[1, 0, 2]), vec![1]);
        assert_eq!(carry, Some(2));
        assert_eq!(pcm_from_bytes(&mut carry, &[0, 3, 0]), vec![2, 3]);
        assert_eq!(carry, None);
    }

    #[test]
    fn pegel() {
        assert_eq!(rms_bytes(&[]), 0);
        let loud: Vec<u8> = std::iter::repeat_n(1000i16, 10)
            .flat_map(|s| s.to_le_bytes())
            .collect();
        assert_eq!(rms_bytes(&loud), 1000);
    }

    #[test]
    fn parses_server_messages() {
        let m: ServerMsg = serde_json::from_str(r#"{"type":"end","reason":"done"}"#).unwrap();
        assert_eq!((m.kind.as_str(), m.reason.as_str()), ("end", "done"));
        let m: ServerMsg =
            serde_json::from_str(r#"{"type":"ready","rate":24000,"agent":"Stella"}"#).unwrap();
        assert_eq!(m.rate, Some(24000));
    }
}
