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
    /// PCM, 24 kHz, mono, 16 Bit, little endian.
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
}

#[derive(Default)]
pub struct Info {
    pub logs: VecDeque<String>,
    pub texts: VecDeque<(String, String)>,
    pub last_result: String,
    pub last_call_at: u64,
    /// Letzte Pegel-Meldung des Boards (Mikrofon-Kanäle, Wake-Word), zur Fehlersuche.
    pub stats: serde_json::Value,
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
    pub cmd: mpsc::UnboundedSender<Cmd>,
    pub info: Mutex<Info>,
    pub timers: Mutex<Vec<Timer>>,
    pub ringing: AtomicBool,
    /// Raum wurde gelöscht: seine Aufgaben enden.
    pub removed: AtomicBool,
}

pub struct Hub {
    pub dir: PathBuf,
    pub settings: Mutex<Settings>,
    rooms: Mutex<BTreeMap<String, Arc<Room>>>,
    next_timer_id: AtomicU64,
    /// Optionaler Schlüssel für Boards (`BOARD_TOKEN`). Leer = kein Schlüssel (Heimnetz).
    /// Nötig, wenn der Server übers Internet erreichbar ist.
    pub board_token: Mutex<String>,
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
            cmd,
            info: Mutex::new(Info::default()),
            timers: Mutex::new(Vec::new()),
            ringing: AtomicBool::new(false),
            removed: AtomicBool::new(false),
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
        *self.settings.lock().unwrap() = next;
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

    /// Mikrofon-Block vom Board; ohne laufendes Gespräch wird er verworfen.
    pub fn push_mic(&self, pcm: Vec<u8>) {
        if let Some(tx) = self.mic.lock().unwrap().as_ref() {
            let _ = tx.try_send(pcm);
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

    /// Schickt den nächsten Block (höchstens 20 ms) zum Board, falls etwas in der Warteschlange liegt.
    pub fn pump(&self) {
        let mut v = self.voice.lock().unwrap();
        let n = v.queue.len().min(BLOCK);
        if n == 0 {
            return;
        }
        let bytes: Vec<u8> = v.queue.drain(..n).flat_map(|s| s.to_le_bytes()).collect();
        self.send(Out::Pcm(bytes));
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
