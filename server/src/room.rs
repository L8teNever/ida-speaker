//! Ein Raum pro Board: Verbindung zum Board, Wiedergabe-Warteschlange, Zustand, Timer.
//! `Hub` hält alle Räume und die Einstellungen.

use crate::call::Cmd;
use crate::config::{self, RoomCfg, Settings};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

/// Was zum Board geht.
pub enum Out {
    Text(String),
    /// PCM, 16 kHz, mono, 16 Bit, little endian.
    Pcm(Vec<u8>),
}

struct Link {
    serial: u64,
    tx: mpsc::UnboundedSender<Out>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPhase {
    Idle,
    /// Ticket holen, mit IDA verbinden.
    Connecting,
    /// Gespräch läuft.
    Active,
}

/// Abspielen: Stimme und Töne, in 20-ms-Blöcken zum Board.
#[derive(Default)]
struct Voice {
    queue: VecDeque<i16>,
    busy_until_ms: u64,
}

/// Musik (Spotify), wird beim Abschicken unter die Stimme gemischt.
struct Music {
    queue: VecDeque<i16>,
    /// Aktuelle Lautstärke der Musik (0–1), läuft weich auf das Ziel zu.
    gain: f32,
}

/// So laut bleibt die Musik während eines Gesprächs oder beim Klingeln.
const MUSIC_DUCK: f32 = 0.15;
/// Pro Sample so viel näher ans Ziel (ca. 30 ms Übergang, damit nichts knackt).
const MUSIC_RAMP: f32 = 0.002;

/// Sprechen ist so viel lauter als das Grundrauschen im Raum …
const SPEECH_OVER_NOISE: u32 = 3;
/// … aber nie leiser als das (RMS).
const SPEECH_MIN: u32 = 200;
/// So lange ohne lauten Block gilt noch als Sprechen (Pausen zwischen Wörtern).
const SPEECH_HOLD_MS: u64 = 400;
/// So viele Pegel-Meldungen (alle 5 s) zählen fürs Grundrauschen.
const NOISE_SAMPLES: usize = 6;

/// So viel Ton liegt nach dem letzten Block noch im Puffer des Boards.
const BOARD_BUFFER_MS: u64 = 300;
/// Abtastrate zum Board (Mikrofon und Lautsprecher des Boards teilen sich einen 16-kHz-Takt).
pub const RATE: u32 = 16_000;
/// Samples pro Block (20 ms).
pub const BLOCK: usize = 320;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Timer {
    pub id: u64,
    pub label: String,
    /// Fällig (Unix-Zeit, Sekunden).
    pub due: u64,
    /// Wecker (Uhrzeit) statt Timer (Dauer).
    #[serde(default)]
    pub alarm: bool,
    /// Gestellt (Unix-Zeit, Sekunden); 0 bei Timern aus älteren Versionen. Für den Countdown am Ring.
    #[serde(default)]
    pub set: u64,
}

/// Restzeit und Gesamtdauer eines Timers in Sekunden. Ohne gültige Startzeit (alte Timer) gilt die Restzeit als
/// Gesamtdauer, der Ring startet dann voll.
pub fn countdown(t: &Timer, now: u64) -> (u64, u64) {
    let left = t.due.saturating_sub(now);
    let total = if t.set == 0 || t.set > t.due {
        left
    } else {
        t.due - t.set
    };
    (left, total.max(left))
}

#[derive(Default)]
pub struct Info {
    pub logs: VecDeque<String>,
    pub texts: VecDeque<(String, String)>,
    pub last_result: String,
    pub last_call_at: u64,
    /// Letzte Pegel-Meldung des Boards (Mikrofon-Kanäle, Wake-Word), zur Fehlersuche.
    pub stats: serde_json::Value,
    /// Firmware-Version des Boards (aus dem hello), für „Update verfügbar“ in IDA.
    pub firmware: String,
}

/// Handy an der Station (gemeldet von der IDA Station mit gekoppeltem Handy)
#[derive(Default, Clone)]
pub struct Phone {
    /// None = unbekannt (keine Station, kein Handy gekoppelt oder getrennt)
    pub present: Option<bool>,
    pub name: String,
    /// seit wann so (Unix-Zeit)
    pub since: u64,
}

pub struct Room {
    pub cfg: Mutex<RoomCfg>,
    link: Mutex<Option<Link>>,
    next_serial: AtomicU64,
    voice: Mutex<Voice>,
    pub call: Mutex<CallPhase>,
    /// Zuletzt ans Board gemeldeter Zustand (nur bei Änderung senden).
    sent_state: Mutex<Option<&'static str>>,
    pub muted: AtomicBool,
    /// Mikrofon-Blöcke des Boards für das laufende Gespräch.
    mic: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    /// Pegel im Raum, während niemand mit IDA spricht (letzte Meldungen des Boards).
    noise: Mutex<VecDeque<u32>>,
    /// Sprach-Anzeige: gerade an / wann zuletzt ein lauter Block kam.
    speech_on: AtomicBool,
    speech_ms: AtomicU64,
    pub cmd: mpsc::UnboundedSender<Cmd>,
    pub info: Mutex<Info>,
    pub timers: Mutex<Vec<Timer>>,
    pub ringing: AtomicBool,
    /// Was gerade klingelt: `true` = Wecker, `false` = Timer (für die Ansage beim Ausschalten).
    pub ring_alarm: AtomicBool,
    /// Raum wurde gelöscht: seine Aufgaben enden.
    pub removed: AtomicBool,
    music: Mutex<Music>,
    /// Spotify-Gerät des Raums (Zustand für Website und Ticket).
    pub spotify: Mutex<crate::spotify::Status>,
    /// Befehle an das Spotify-Gerät, solange es verbunden ist.
    pub spotify_tx: Mutex<Option<mpsc::UnboundedSender<crate::spotify::Ctrl>>>,
    /// Am Board hängt eine IDA Station mit Display (aus dem hello): bekommt `media` und `display`.
    pub has_screen: AtomicBool,
    /// Unix-Zeit (s), wann die Verbindung der Station zum Server zuletzt kam oder ging (wackeliges WLAN erkennen)
    pub link_changed: AtomicU64,
    /// Ist das Handy hier? (für Routinen)
    pub phone: Mutex<Phone>,
}

pub struct Hub {
    pub dir: PathBuf,
    pub settings: Mutex<Settings>,
    rooms: Mutex<BTreeMap<String, Arc<Room>>>,
    next_timer_id: AtomicU64,
    /// Optionaler Schlüssel für Boards (`BOARD_TOKEN`). Leer = kein Schlüssel (Heimnetz).
    /// Nötig, wenn der Server übers Internet erreichbar ist.
    pub board_token: Mutex<String>,
    /// Ist Spotify in IDA angemeldet? (letzte Auskunft pro Raum)
    pub spotify: crate::spotify::Logins,
    /// Routinen (Handy kommt/geht) und wann jede zuletzt lief
    pub routines: Mutex<Vec<crate::routines::Routine>>,
    pub routine_last: Mutex<std::collections::HashMap<String, u64>>,
}

pub fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn clock() -> String {
    let s = now_s();
    format!("{:02}:{:02}:{:02}Z", (s / 3600) % 24, (s / 60) % 60, s % 60)
}

impl Hub {
    /// Lädt Einstellungen, Räume und Timer aus dem Datenordner und startet die Räume.
    pub fn load(dir: PathBuf) -> Arc<Self> {
        let hub = Arc::new(Self {
            settings: Mutex::new(Settings::load(&dir)),
            routines: Mutex::new(crate::routines::load(&dir)),
            routine_last: Mutex::new(Default::default()),
            spotify: Default::default(),
            dir,
            rooms: Mutex::new(BTreeMap::new()),
            next_timer_id: AtomicU64::new(1),
            board_token: Mutex::new(
                std::env::var("BOARD_TOKEN")
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            ),
        });
        let cfgs: Vec<RoomCfg> = config::read_json(&hub.dir.join("rooms.json")).unwrap_or_default();
        let mut timers: BTreeMap<String, Vec<Timer>> =
            config::read_json(&hub.dir.join("timers.json")).unwrap_or_default();
        let next = timers.values().flatten().map(|t| t.id).max().unwrap_or(0) + 1;
        hub.next_timer_id.store(next, Ordering::Relaxed);
        for mut cfg in cfgs {
            cfg.id = config::clean_id(&cfg.id);
            if cfg.id.is_empty() {
                continue;
            }
            cfg.clean();
            let list = timers.remove(&cfg.id).unwrap_or_default();
            let room = hub.start_room(cfg);
            *room.timers.lock().unwrap() = list;
        }
        hub
    }

    fn start_room(self: &Arc<Self>, cfg: RoomCfg) -> Arc<Room> {
        let (cmd, cmd_rx) = mpsc::unbounded_channel();
        let room = Arc::new(Room {
            cfg: Mutex::new(cfg.clone()),
            link: Mutex::new(None),
            next_serial: AtomicU64::new(1),
            voice: Mutex::new(Voice::default()),
            call: Mutex::new(CallPhase::Idle),
            sent_state: Mutex::new(None),
            muted: AtomicBool::new(false),
            mic: Mutex::new(None),
            noise: Mutex::new(VecDeque::new()),
            speech_on: AtomicBool::new(false),
            speech_ms: AtomicU64::new(0),
            cmd,
            info: Mutex::new(Info::default()),
            timers: Mutex::new(Vec::new()),
            ringing: AtomicBool::new(false),
            ring_alarm: AtomicBool::new(false),
            removed: AtomicBool::new(false),
            music: Mutex::new(Music {
                queue: VecDeque::new(),
                gain: 1.0,
            }),
            spotify: Mutex::new(Default::default()),
            spotify_tx: Mutex::new(None),
            has_screen: AtomicBool::new(false),
            link_changed: AtomicU64::new(0),
            phone: Mutex::new(Phone::default()),
        });
        self.rooms.lock().unwrap().insert(cfg.id, room.clone());
        tokio::spawn(crate::call::run(self.clone(), room.clone(), cmd_rx));
        tokio::spawn(crate::mixer::run(room.clone()));
        room
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn save_settings(&self, mut next: Settings) -> anyhow::Result<()> {
        next.clean();
        next.save(&self.dir)?;
        let wake_level = next.wake_level;
        let led_level = crate::night::level_now(&next);
        *self.settings.lock().unwrap() = next;
        // Wake-Word-Empfindlichkeit wirkt sofort an allen verbundenen Boards
        for room in self.rooms() {
            room.send_json(serde_json::json!({ "type": "wake", "level": wake_level }));
            room.send_json(serde_json::json!({ "type": "led", "level": led_level }));
        }
        Ok(())
    }

    pub fn rooms(&self) -> Vec<Arc<Room>> {
        self.rooms.lock().unwrap().values().cloned().collect()
    }

    pub fn room(&self, id: &str) -> Option<Arc<Room>> {
        self.rooms.lock().unwrap().get(id).cloned()
    }

    /// Raum zur Kennung des Boards; ein neues Board bekommt automatisch einen Raum.
    pub fn room_for(self: &Arc<Self>, raw_id: &str, name: &str) -> Option<Arc<Room>> {
        let id = config::clean_id(raw_id);
        if id.is_empty() {
            return None;
        }
        if let Some(r) = self.room(&id) {
            return Some(r);
        }
        let room = self.start_room(RoomCfg::new(&id, name));
        room.log(format!("Neuer Raum „{}“ (Board {id})", room.name()));
        self.save_rooms();
        Some(room)
    }

    pub fn remove_room(&self, id: &str) -> bool {
        let gone = self.rooms.lock().unwrap().remove(id);
        if let Some(r) = &gone {
            r.removed.store(true, Ordering::Relaxed);
            r.ringing.store(false, Ordering::Relaxed);
            *r.spotify_tx.lock().unwrap() = None;
            let _ = r.cmd.send(Cmd::Quit);
            r.detach_all();
        }
        self.save_rooms();
        self.save_timers();
        gone.is_some()
    }

    pub fn save_rooms(&self) {
        let list: Vec<RoomCfg> = self.rooms().iter().map(|r| r.cfg()).collect();
        if let Err(e) = config::write_json(&self.dir.join("rooms.json"), &list) {
            tracing::warn!("rooms.json nicht gespeichert: {e}");
        }
    }

    pub fn save_timers(&self) {
        let map: BTreeMap<String, Vec<Timer>> = self
            .rooms()
            .iter()
            .map(|r| (r.id(), r.timers.lock().unwrap().clone()))
            .filter(|(_, l)| !l.is_empty())
            .collect();
        if let Err(e) = config::write_json(&self.dir.join("timers.json"), &map) {
            tracing::warn!("timers.json nicht gespeichert: {e}");
        }
    }

    pub fn new_timer_id(&self) -> u64 {
        self.next_timer_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl Room {
    pub fn cfg(&self) -> RoomCfg {
        self.cfg.lock().unwrap().clone()
    }

    pub fn id(&self) -> String {
        self.cfg.lock().unwrap().id.clone()
    }

    pub fn name(&self) -> String {
        self.cfg.lock().unwrap().name.clone()
    }

    pub fn log(&self, msg: impl Into<String>) {
        let msg = msg.into();
        tracing::info!("[{}] {msg}", self.name());
        let mut i = self.info.lock().unwrap();
        i.logs.push_back(format!("{} {msg}", clock()));
        while i.logs.len() > 100 {
            i.logs.pop_front();
        }
    }

    pub fn said(&self, who: &str, text: &str) {
        let mut i = self.info.lock().unwrap();
        match i.texts.back_mut() {
            Some((w, t)) if w == who => t.push_str(text),
            _ => i.texts.push_back((who.into(), text.into())),
        }
        while i.texts.len() > 30 {
            i.texts.pop_front();
        }
    }

    // ---- Board-Verbindung ----

    /// Neues Board-Socket anmelden; ein altes mit derselben Kennung wird ersetzt (sein Kanal schließt sich).
    pub fn attach(&self, tx: mpsc::UnboundedSender<Out>) -> u64 {
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        *self.link.lock().unwrap() = Some(Link { serial, tx });
        *self.sent_state.lock().unwrap() = None; // Zustand neu melden
        serial
    }

    /// Abmelden, aber nur wenn das Board nicht inzwischen ersetzt wurde.
    pub fn detach(&self, serial: u64) {
        let mut l = self.link.lock().unwrap();
        if l.as_ref().is_some_and(|l| l.serial == serial) {
            *l = None;
        }
    }

    fn detach_all(&self) {
        *self.link.lock().unwrap() = None;
    }

    pub fn connected(&self) -> bool {
        self.link
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|l| !l.tx.is_closed())
    }

    fn send(&self, out: Out) {
        if let Some(l) = self.link.lock().unwrap().as_ref() {
            let _ = l.tx.send(out);
        }
    }

    pub fn send_json(&self, v: serde_json::Value) {
        self.send(Out::Text(v.to_string()));
    }

    /// Meldet dem Board den nächsten Timer (Wecker nicht), damit der Ring herunterzählt. `left` = 0: keiner läuft.
    pub fn send_timer(&self) {
        let next = self
            .timers
            .lock()
            .unwrap()
            .iter()
            .filter(|t| !t.alarm)
            .min_by_key(|t| t.due)
            .cloned();
        let (left, total) = next.map_or((0, 0), |t| countdown(&t, now_s()));
        self.send_json(serde_json::json!({ "type": "timer", "left": left, "total": total }));
    }

    pub fn send_volume(&self) {
        self.send_json(serde_json::json!({ "type": "volume", "value": self.cfg().volume }));
    }

    /// Meldet den Zustand ans Board (nur wenn er sich geändert hat).
    pub fn announce(&self, state: &'static str) {
        let mut s = self.sent_state.lock().unwrap();
        if *s != Some(state) {
            *s = Some(state);
            drop(s);
            self.send_json(serde_json::json!({ "type": "state", "state": state }));
        }
    }

    /// Zustand, wie ihn das Board gerade zeigen soll.
    pub fn state_name(&self) -> &'static str {
        let call = *self.call.lock().unwrap();
        if call == CallPhase::Connecting {
            "connecting"
        } else if call == CallPhase::Idle
            && self.ringing.load(Ordering::Relaxed)
            && !self.muted.load(Ordering::Relaxed)
        {
            // Nicht "talking": dabei schaltet das Board das Wake-Word ab, und „Computer“ soll das Klingeln beenden.
            // Ältere Firmware kennt "ringing" nicht und behandelt es wie "idle" (Wake-Word an, Mikrofon zu).
            "ringing"
        } else if self.playing() {
            "talking"
        } else if call == CallPhase::Active {
            "listening"
        } else if self.muted.load(Ordering::Relaxed) {
            "muted"
        } else {
            "idle"
        }
    }

    // ---- Mikrofon ----

    pub fn set_mic(&self, tx: Option<mpsc::Sender<Vec<u8>>>) {
        *self.mic.lock().unwrap() = tx;
    }

    /// Mikrofon-Block vom Board; ohne laufendes Gespräch wird er verworfen. Hier und nicht erst im Gespräch wird
    /// Sprechen erkannt: der Befehl kommt direkt nach dem Wake-Word, oft bevor IDA verbunden ist.
    pub fn push_mic(&self, pcm: Vec<u8>, speech_rms: u32) {
        if let Some(tx) = self.mic.lock().unwrap().as_ref() {
            if crate::call::rms_bytes(&pcm) >= self.speech_threshold(speech_rms) {
                self.speech_ms.store(now_ms(), Ordering::Relaxed);
                self.show_speech(true);
            }
            let _ = tx.try_send(pcm);
        }
    }

    /// Pegel-Meldung des Boards außerhalb eines Gesprächs: Grundrauschen lernen.
    pub fn learn_noise(&self, rms: u32) {
        let mut n = self.noise.lock().unwrap();
        n.push_back(rms);
        while n.len() > NOISE_SAMPLES {
            n.pop_front();
        }
    }

    /// Ab diesem Pegel spricht jemand: deutlich über dem Grundrauschen (leiseste der letzten Meldungen, damit
    /// Gerede dazwischen nicht zählt), höchstens der eingestellte Sprach-Pegel.
    fn speech_threshold(&self, speech_rms: u32) -> u32 {
        match self.noise.lock().unwrap().iter().min() {
            Some(n) => (n * SPEECH_OVER_NOISE).max(SPEECH_MIN).min(speech_rms),
            None => speech_rms,
        }
    }

    pub fn speaking(&self) -> bool {
        self.speech_on.load(Ordering::Relaxed)
    }

    fn show_speech(&self, on: bool) {
        if self.speech_on.swap(on, Ordering::Relaxed) != on {
            self.send_json(serde_json::json!({ "type": "speech", "on": on }));
        }
    }

    /// Anzeige wieder aus, sobald es still ist (vom Taktgeber alle 20 ms).
    pub fn speech_tick(&self) {
        if self.speaking() && now_ms() > self.speech_ms.load(Ordering::Relaxed) + SPEECH_HOLD_MS {
            self.show_speech(false);
        }
    }

    // ---- Wiedergabe ----

    pub fn play(&self, samples: &[i16]) {
        let mut v = self.voice.lock().unwrap();
        v.queue.extend(samples.iter().copied());
        v.busy_until_ms = now_ms() + v.queue.len() as u64 * 1000 / RATE as u64 + BOARD_BUFFER_MS;
    }

    /// Warteschlange leeren, ohne dem Board etwas zu schicken (es ist nicht da).
    pub fn clear_queue_quiet(&self) {
        let mut v = self.voice.lock().unwrap();
        v.queue.clear();
        v.busy_until_ms = 0;
    }

    /// Wiedergabe abbrechen: Warteschlange leeren und dem Board `stop` melden. Beides unter derselben Sperre wie
    /// `pump`, damit nach dem `stop` kein alter Block mehr hinterherkommt.
    pub fn clear_playback(&self) {
        let mut v = self.voice.lock().unwrap();
        v.queue.clear();
        v.busy_until_ms = now_ms();
        self.send_json(serde_json::json!({ "type": "stop" }));
    }

    pub fn playing(&self) -> bool {
        let v = self.voice.lock().unwrap();
        !v.queue.is_empty() || v.busy_until_ms > now_ms()
    }

    /// Schickt den nächsten Block (höchstens 20 ms) zum Board: Stimme und Musik gemischt. Während eines
    /// Gesprächs oder beim Klingeln wird die Musik leiser.
    pub fn pump(&self) {
        let target = if *self.call.lock().unwrap() != CallPhase::Idle
            || self.ringing.load(Ordering::Relaxed)
        {
            MUSIC_DUCK
        } else {
            1.0
        };
        let mut v = self.voice.lock().unwrap();
        let mut m = self.music.lock().unwrap();
        let nv = v.queue.len().min(BLOCK);
        let nm = m.queue.len().min(BLOCK);
        let n = nv.max(nm);
        if n == 0 {
            m.gain = target;
            return;
        }
        let mut bytes = Vec::with_capacity(n * 2);
        for i in 0..n {
            let voice = if i < nv {
                v.queue.pop_front().unwrap_or(0)
            } else {
                0
            } as f32;
            let music = if i < nm {
                m.queue.pop_front().unwrap_or(0)
            } else {
                0
            } as f32;
            m.gain += (target - m.gain) * MUSIC_RAMP;
            let s = (voice + music * m.gain).clamp(-32768.0, 32767.0) as i16;
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        self.send(Out::Pcm(bytes));
    }

    // ---- Musik ----

    /// Musik-Samples, die noch auf das Abschicken warten.
    pub fn music_len(&self) -> usize {
        self.music.lock().unwrap().queue.len()
    }

    pub fn push_music(&self, samples: &[i16]) {
        self.music
            .lock()
            .unwrap()
            .queue
            .extend(samples.iter().copied());
    }

    /// Ohne Board: einen Block Musik verwerfen. So läuft das Lied im Echtzeit-Takt weiter, statt zu rasen.
    pub fn drop_music_block(&self) {
        let mut m = self.music.lock().unwrap();
        let n = m.queue.len().min(BLOCK);
        m.queue.drain(..n);
    }

    /// Befehl an das Spotify-Gerät. `false` = es ist gerade nicht verbunden.
    pub fn music(&self, c: crate::spotify::Ctrl) -> bool {
        self.spotify_tx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|tx| tx.send(c).is_ok())
    }

    /// Was Spotify hier gerade spielt, fürs Display der Station (nur mit Display).
    pub fn send_media(&self) {
        if !self.has_screen.load(Ordering::Relaxed) {
            return;
        }
        let s = self.spotify.lock().unwrap().clone();
        let lag = crate::spotify::queue_ms(self.music_len());
        self.send_json(serde_json::json!({
            "type": "media",
            "running": s.running,
            "playing": s.playing,
            "track": s.track,
            "artist": s.artist,
            "cover": s.cover,
            "context": s.context,
            "duration_ms": s.duration_ms,
            "position_ms": s.position_now(),
            "lag_ms": lag,
        }));
    }

    /// Name in der Spotify-App, wenn das Gerät verbunden ist (geht mit dem Ticket an IDA).
    pub fn spotify_name(&self) -> String {
        let s = self.spotify.lock().unwrap();
        if s.running {
            s.name.clone()
        } else {
            String::new()
        }
    }

    // ---- Timer ----

    pub fn timer_list(&self) -> Vec<Timer> {
        let mut l = self.timers.lock().unwrap().clone();
        l.sort_by_key(|t| t.due);
        l
    }

    pub fn set_call_phase(&self, p: CallPhase) {
        *self.call.lock().unwrap() = p;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(o: Out) -> Vec<i16> {
        match o {
            Out::Pcm(b) => b
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes(*c))
                .collect(),
            Out::Text(t) => panic!("Text statt Ton: {t}"),
        }
    }

    #[tokio::test]
    async fn sprechen_hebt_sich_vom_rauschen_ab() {
        let dir = std::env::temp_dir().join(format!("ida-speech-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Hub::load(dir.clone());
        let room = hub.room_for("aa", "Test").unwrap();
        let block =
            |v: i16| -> Vec<u8> { [v; BLOCK].iter().flat_map(|s| s.to_le_bytes()).collect() };
        assert_eq!(room.speech_threshold(1500), 1500); // noch nichts gelernt
        for n in [900, 100, 120] {
            room.learn_noise(n); // 900: da hat jemand geredet
        }
        assert_eq!(room.speech_threshold(1500), 300);
        room.push_mic(block(500), 1500);
        assert!(!room.speaking(), "ohne Gespräch keine Anzeige");
        let (tx, _rx) = mpsc::channel(10);
        room.set_mic(Some(tx));
        room.push_mic(block(200), 1500);
        assert!(!room.speaking());
        room.push_mic(block(500), 1500);
        assert!(room.speaking());
        tokio::time::sleep(std::time::Duration::from_millis(SPEECH_HOLD_MS + 100)).await;
        room.speech_tick();
        assert!(!room.speaking());
        // Laute Lüfter: Schwelle steigt mit, aber nie über die Einstellung
        for _ in 0..NOISE_SAMPLES {
            room.learn_noise(700);
        }
        assert_eq!(room.speech_threshold(1500), 1500);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn musik_unter_der_stimme_und_leiser_im_gespraech() {
        let dir = std::env::temp_dir().join(format!("ida-mix-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Hub::load(dir.clone());
        let room = hub.room_for("aa", "Test").unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        room.attach(tx);

        // Nur Musik: kommt unverändert an, höchstens 20 ms pro Block
        room.push_music(&[1000; 500]);
        room.pump();
        let b = pcm(rx.try_recv().unwrap());
        assert_eq!(b.len(), BLOCK);
        assert!(b.iter().all(|&s| s == 1000));
        assert_eq!(room.music_len(), 500 - BLOCK);

        // Stimme und Musik zusammen
        room.play(&[2000; BLOCK]);
        room.pump();
        let b = pcm(rx.try_recv().unwrap());
        assert_eq!(b.len(), BLOCK);
        assert_eq!(b[0], 3000);
        assert_eq!(b[179], 3000);
        assert_eq!(b[180], 2000); // Musik zu Ende, Stimme läuft weiter

        // Im Gespräch wird die Musik weich leiser
        room.set_call_phase(CallPhase::Active);
        room.push_music(&[10_000; BLOCK * 10]);
        let mut last = Vec::new();
        for _ in 0..10 {
            room.pump();
            last = pcm(rx.try_recv().unwrap());
        }
        let end = *last.last().unwrap() as f32;
        assert!((end - 10_000.0 * MUSIC_DUCK).abs() < 100.0, "{end}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
