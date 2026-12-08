//! Einstellungen direkt am Display: Antippen links unten öffnet das Menü (rechts oben/unten: lauter/leiser, main.rs). Zeigt dasselbe wie die Übersicht der
//! Verwaltungsseite und kann WLAN wählen (mit Bildschirmtastatur), den Raum ändern, Station und Board aktualisieren
//! und den Pi neu starten. Das Menü selbst rechnet nur (Seiten, Knöpfe, Tastatur); was ein Knopf auslöst,
//! erledigt main.rs (`Action`).

use crate::screen::{Cover, Renderer};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// Helligkeit des Displays in Prozent (10..100), vom Nutzer im Menü gestellt (main.rs liest und speichert sie)
pub static BRIGHT: AtomicU32 = AtomicU32::new(100);

/// Fotorahmen an? (im Menü gestellt, main.rs liest und speichert)
pub static FRAME: AtomicBool = AtomicBool::new(false);

pub fn frame_on() -> bool {
    FRAME.load(Ordering::Relaxed)
}

/// Licht am Board (LED-Ring) aus: den Zustand zeigt nur noch der Rand des Displays (main.rs schickt es ans Board)
pub static LED_OFF: AtomicBool = AtomicBool::new(false);

pub fn leds_off() -> bool {
    LED_OFF.load(Ordering::Relaxed)
}

/// Display um 180 Grad gedreht (Bild und Touch)
pub static FLIP: AtomicBool = AtomicBool::new(false);

pub fn flipped() -> bool {
    FLIP.load(Ordering::Relaxed)
}

/// Songtext-Abgleich: so viele ms braucht der Ton zusätzlich zum Vorrat im Server bis aus dem Lautsprecher
/// (USB, Puffer des Boards, Aufnahme im Player). Der Standard ist geschätzt, „Abgleichen“ misst ihn.
pub const SYNC_DEFAULT: i32 = 250;
pub const SYNC_MIN: i32 = -500;
pub const SYNC_MAX: i32 = 2000;
pub static SYNC: AtomicI32 = AtomicI32::new(SYNC_DEFAULT);

pub fn sync_ms() -> i32 {
    SYNC.load(Ordering::Relaxed).clamp(SYNC_MIN, SYNC_MAX)
}

/// Zustand des Handys fürs Neuzeichnen (Sekunden beim Koppeln, damit der Countdown läuft)
fn phone_key() -> String {
    let p = crate::phone::state();
    format!("{:?}{:?}{:?}{}{:?}", p.saved, p.present, p.rssi, p.answers, p.pairing.map(|u| u.saturating_duration_since(Instant::now()).as_secs()))
}

pub fn bright() -> u32 {
    BRIGHT.load(Ordering::Relaxed).clamp(10, 100)
}

/// Ohne Antippen schließt sich das Menü nach dieser Zeit wieder
pub const IDLE_CLOSE: Duration = Duration::from_secs(120);
/// Ecke links unten, die das Menü öffnet (Pixel)
pub const CORNER: f32 = 120.0;

/// Liegt das Antippen in der Ecke links unten?
pub fn in_corner(h: usize, x: f32, y: f32) -> bool {
    x < CORNER && y > h as f32 - CORNER
}

/// Ecken rechts oben (lauter) und rechts unten (leiser), Pixel. Kleiner als die Menü-Ecke, damit der
/// Weiter-Knopf auf dem Spotify-Screen frei bleibt.
pub const VOL_CORNER: f32 = 100.0;

/// Lautstärke-Ecke rechts: `Some(+1)` oben (lauter), `Some(-1)` unten (leiser)
pub fn volume_corner(w: usize, h: usize, x: f32, y: f32) -> Option<i32> {
    if x <= w as f32 - VOL_CORNER {
        None
    } else if y < VOL_CORNER {
        Some(1)
    } else if y > h as f32 - VOL_CORNER {
        Some(-1)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Net {
    pub ssid: String,
    pub signal: u32,
    pub secure: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Purpose {
    /// Passwort für dieses WLAN
    WifiPass(String),
    Room,
    /// Suche in Spotify
    Search,
    /// Geräteliste filtern
    Filter,
    /// Neue Aufgabe (von der Aufgaben-Seite)
    Task,
}

/// Eintrag in der Liste (Playlist, Lied)
#[derive(Clone, Debug, PartialEq)]
pub struct LibItem {
    pub name: String,
    pub sub: String,
    pub uri: String,
    pub id: String,
    /// playlist oder track
    pub kind: String,
    /// Adresse des Vorschaubilds (leer = keins)
    pub cover: String,
}

/// Geladene Vorschaubilder der Listen, nach Adresse
pub type Thumbs = std::collections::HashMap<String, std::sync::Arc<Cover>>;

#[derive(Clone, Debug, PartialEq)]
pub enum LibView {
    Playlists,
    /// Lieder dieser Playlist
    Tracks(LibItem),
    Search,
    /// Termine eines Tages (Überschrift), aus dem Kalender
    Day(String),
    /// alle Smart-Home-Geräte, mit Suche und Stern
    Devices,
    /// Favoriten ordnen
    Order,
}

/// Prozent-Einstellung (Rollladen, Helligkeit)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Percent {
    pub id: String,
    pub name: String,
    pub value: i64,
    /// aus der Geräteliste geöffnet (Zurück führt dorthin)
    pub from_list: bool,
}

/// Playlist-Bildschirm (von der Spotify-Seite aus): Playlists, ihre Lieder, Suche
#[derive(Clone, Debug)]
pub struct Lib {
    pub view: LibView,
    pub items: Vec<LibItem>,
    /// gemerkte Playlists (zum Zurückgehen ohne neu zu laden)
    pub root: Vec<LibItem>,
    pub loading: bool,
    pub error: String,
    /// Verschiebung der Liste in Pixeln (0 = ganz oben)
    pub scroll: f32,
    drag_base: f32,
    /// alle Geräte (ungefiltert) und der Suchtext dazu
    pub all: Vec<LibItem>,
    pub filter: String,
}

impl Default for Lib {
    fn default() -> Lib {
        Lib { view: LibView::Playlists, items: Vec::new(), root: Vec::new(), loading: false, error: String::new(), scroll: 0.0, drag_base: 0.0, all: Vec::new(), filter: String::new() }
    }
}

/// Höhe einer Zeile in der Liste
pub const ROW: f32 = 64.0;

impl Lib {
    fn max_scroll(&self, h: usize) -> f32 {
        (self.items.len() as f32 * ROW - (h as f32 - TOP - 12.0)).max(0.0)
    }

    fn set_items(&mut self, items: Vec<LibItem>) {
        self.items = items;
        self.scroll = 0.0;
        self.drag_base = 0.0;
        self.loading = false;
    }

    /// Geräteliste neu (Stelle in der Liste bleibt), gefiltert nach dem Suchtext
    pub fn set_devices(&mut self, all: Vec<LibItem>, error: &str, loaded: bool) {
        self.all = all;
        self.error = error.to_string();
        self.loading = !loaded && error.is_empty();
        let f = self.filter.to_lowercase();
        self.items = self.all.iter().filter(|i| i.name.to_lowercase().contains(&f)).cloned().collect();
    }

    /// Antwort des Servers (`library`) übernehmen, wenn sie zur offenen Ansicht passt
    pub fn apply(&mut self, v: &serde_json::Value) {
        let kind = v["kind"].as_str().unwrap_or("");
        let fits = match (&self.view, kind) {
            (LibView::Playlists, "playlists") | (LibView::Search, "search") => true,
            (LibView::Tracks(p), "tracks") => v["id"].as_str() == Some(p.id.as_str()),
            _ => false,
        };
        if !fits {
            return;
        }
        let err = v["error"].as_str().unwrap_or("");
        if !err.is_empty() {
            self.loading = false;
            self.error = err.to_string();
            return;
        }
        self.error.clear();
        let s = |i: &serde_json::Value, k: &str| i[k].as_str().unwrap_or("").to_string();
        let items: Vec<LibItem> = v["items"]
            .as_array()
            .map(|a| a.iter().map(|i| LibItem { name: s(i, "name"), sub: s(i, "sub"), uri: s(i, "uri"), id: s(i, "id"), kind: s(i, "kind"), cover: s(i, "cover") }).collect())
            .unwrap_or_default();
        if kind == "playlists" {
            self.root = items.clone();
        }
        self.set_items(items);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Page {
    Main,
    Wifi,
    Keyboard(Purpose),
    Update,
    Brightness,
    Library,
    Percent,
    Sync,
    /// Handy koppeln und Reichweite
    Phone,
    /// Smart Home: Geräte (Stern = Favorit) und Reihenfolge der Favoriten
    Smart,
}

/// Was main.rs tun soll
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    Close,
    Scan,
    Connect { ssid: String, pass: String },
    SetRoom(String),
    UpdateStation,
    FlashBoard,
    SaveBrightness,
    SaveFrame,
    SaveFlip,
    /// Board-Licht an/aus speichern und ans Board schicken
    SaveLed,
    /// Songtext mit Messton und Mikrofon abgleichen
    SyncMeasure,
    SaveSync,
    /// Station zum Koppeln sichtbar machen
    PhonePair,
    PhoneRemove,
    /// Grenze = wo das Handy gerade ist
    PhoneHere,
    /// Grenze verschieben (+ = näher)
    PhoneStep(i32),
    /// keine Grenze: so weit Bluetooth reicht
    PhoneAll,
    /// Liste vom Server holen: playlists, tracks (id), search (q)
    LibRequest { action: String, id: String, q: String },
    /// Lied oder Playlist abspielen (Spotify-URI); das Menü schließt sich
    LibPlay(String),
    /// Gerät umschalten
    HomeToggle(String),
    /// Gerät auf Prozent stellen
    HomeSet { id: String, value: i64 },
    FavToggle(String),
    FavMove(usize, i32),
    FavDel(usize),
    /// Neue Aufgabe anlegen (Titel); das Menü schließt sich
    TaskAdd(String),
    /// Geräteliste oder Favoriten-Reihenfolge geöffnet: main.rs füllt die Einträge
    SmartList,
    Reboot,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Btn {
    Close,
    Back,
    /// Board-Licht (LED-Ring) an/aus
    BoardLight,
    /// Playlist direkt abspielen (Knopf rechts in ihrer Zeile)
    RowPlay(usize),
    Wifi,
    Room,
    Updates,
    Reboot,
    Rescan,
    Net(usize),
    Key(char),
    Shift,
    Symbols,
    Backspace,
    Space,
    Ok,
    UpdateStation,
    FlashBoard,
    Bright,
    BrightDown,
    BrightUp,
    Frame,
    Flip,
    Sync,
    SyncStart,
    /// Text früher (+) oder später (−)
    SyncStep(i32),
    Phone,
    PhonePair,
    PhoneRemove,
    PhoneHere,
    /// + = Handy muss näher sein
    PhoneStep(i32),
    PhoneAll,
    /// Kachel „Smart Home“ und ihre zwei Zeilen
    Smart,
    SmartDevices,
    SmartOrder,
    LibItem(usize),
    LibSearch,
    LibPlayAll,
    Star(usize),
    Up(usize),
    Down(usize),
    Del(usize),
    Pct(i64),
    PctStep(i64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Clone, Debug)]
pub struct Menu {
    pub page: Page,
    /// Eingabe der Tastatur
    pub text: String,
    pub shift: bool,
    pub symbols: bool,
    /// gefundene WLANs; None = sucht gerade
    pub nets: Option<Vec<Net>>,
    /// Meldung unten (Ergebnis der letzten Aktion)
    pub msg: String,
    /// Neustart: erster Tipp fragt nach, zweiter startet neu
    pub confirm_reboot: bool,
    /// letztes Antippen (schließt sich nach IDLE_CLOSE)
    pub last: Instant,
    pub lib: Lib,
    pub pct: Percent,
}

impl Menu {
    pub fn new(now: Instant) -> Menu {
        Menu { page: Page::Main, text: String::new(), shift: false, symbols: false, nets: None, msg: String::new(), confirm_reboot: false, last: now, lib: Lib::default(), pct: Percent::default() }
    }

    /// Playlist-Bildschirm (die Liste kommt vom Server, `loading` bis dahin)
    pub fn library(now: Instant) -> Menu {
        let mut m = Menu::new(now);
        m.page = Page::Library;
        m.lib.loading = true;
        m
    }

    /// Tastatur für eine neue Aufgabe (von der Aufgaben-Seite)
    pub fn task(now: Instant) -> Menu {
        let mut m = Menu::new(now);
        m.keyboard(Purpose::Task, "");
        m.shift = true; // erster Buchstabe groß
        m
    }

    /// Tagesansicht des Kalenders
    pub fn day(title: String, items: Vec<LibItem>, now: Instant) -> Menu {
        let mut m = Menu::library(now);
        m.lib.view = LibView::Day(title);
        m.lib.set_items(items);
        m
    }

    /// Prozent-Einstellung direkt (von der Favoriten-Seite)
    pub fn percent(id: String, name: String, value: i64, now: Instant) -> Menu {
        let mut m = Menu::new(now);
        m.page = Page::Percent;
        m.pct = Percent { id, name, value, from_list: false };
        m
    }

    /// Langes Drücken: in der Geräteliste öffnet es bei Rollladen und Licht die Prozent-Einstellung
    pub fn hold(&mut self, w: usize, h: usize, x: f32, y: f32, now: Instant) -> bool {
        self.last = now;
        if self.page != Page::Library || self.lib.view != LibView::Devices || y < TOP {
            return false;
        }
        let Some(Btn::LibItem(i)) = buttons(self, w, h).into_iter().find(|(r, _)| r.contains(x, y)).map(|(_, b)| b) else { return false };
        let Some(it) = self.lib.items.get(i).filter(|i| i.kind == "dim") else { return false };
        self.pct = Percent { id: it.id.clone(), name: it.name.clone(), value: it.sub.rsplit_once("· ").and_then(|(_, p)| p.trim_end_matches(" %").parse().ok()).unwrap_or(0), from_list: true };
        self.page = Page::Percent;
        true
    }

    /// Liste scrollen: Finger ist `dy` Pixel nach unten gewandert (die Liste folgt)
    pub fn scroll(&mut self, dy: f32, h: usize, now: Instant) {
        self.last = now;
        if self.page == Page::Library {
            self.lib.scroll = (self.lib.drag_base - dy).clamp(0.0, self.lib.max_scroll(h));
        }
    }

    /// Finger hebt ab: die Stelle bleibt
    pub fn scroll_end(&mut self) {
        self.lib.drag_base = self.lib.scroll;
    }

    /// Alles, was das Bild bestimmt (zum Neuzeichnen nur bei Änderung)
    pub fn key(&self) -> String {
        format!("{}|{:?}|{}|{}|{}|{:?}|{:?}|{:?}|{}|{}|{}|{:?}|{}|{}|{}|{:?}|{}|{}|{}|{}", leds_off(), phone_key(), sync_ms(), flipped(), frame_on(), self.lib.items, self.pct, self.page, self.text, self.shift, self.symbols, self.nets, self.msg, self.confirm_reboot, bright(), self.lib.view, self.lib.scroll.round(), self.lib.items.len(), self.lib.loading, self.lib.error)
    }

    /// Antippen an (x, y); `room` = aktueller Raum (zum Vorbelegen der Tastatur)
    pub fn tap(&mut self, w: usize, h: usize, x: f32, y: f32, room: &str, now: Instant) -> Action {
        self.last = now;
        let Some(b) = buttons(self, w, h).into_iter().find(|(r, _)| r.contains(x, y)).map(|(_, b)| b) else {
            return Action::None;
        };
        if matches!(b, Btn::LibItem(_) | Btn::RowPlay(_) | Btn::Star(_) | Btn::Up(_) | Btn::Down(_) | Btn::Del(_)) && y < TOP {
            return Action::None; // Kopfzeile, die Liste läuft dahinter
        }
        if b != Btn::Reboot {
            self.confirm_reboot = false;
        }
        match b {
            Btn::Close => return Action::Close,
            Btn::Back => {
                if self.page == Page::Percent {
                    if !self.pct.from_list {
                        return Action::Close;
                    }
                    self.page = Page::Library;
                    return Action::None;
                }
                if self.page == Page::Keyboard(Purpose::Filter) {
                    self.page = Page::Library;
                    return Action::None;
                }
                if self.page == Page::Keyboard(Purpose::Task) {
                    return Action::Close;
                }
                if self.page == Page::Library {
                    if matches!(self.lib.view, LibView::Devices | LibView::Order) {
                        self.page = Page::Smart;
                        return Action::None;
                    }
                    if matches!(self.lib.view, LibView::Playlists | LibView::Day(_)) {
                        return Action::Close;
                    }
                    // aus Liedern oder Suche zurück zu den Playlists (ohne neu zu laden)
                    self.lib.view = LibView::Playlists;
                    self.lib.error.clear();
                    let root = self.lib.root.clone();
                    self.lib.set_items(root);
                    return Action::None;
                }
                self.page = match self.page {
                    Page::Keyboard(Purpose::WifiPass(_)) => Page::Wifi,
                    Page::Keyboard(Purpose::Search) => Page::Library,
                    _ => Page::Main,
                };
                self.msg.clear();
            }
            Btn::LibSearch => {
                if self.lib.view == LibView::Devices {
                    let f = self.lib.filter.clone();
                    self.keyboard(Purpose::Filter, &f);
                } else {
                    self.keyboard(Purpose::Search, "");
                }
            }
            Btn::Star(i) => {
                if let Some(it) = self.lib.items.get(i) {
                    return Action::FavToggle(it.id.clone());
                }
            }
            Btn::Up(i) => return Action::FavMove(i, -1),
            Btn::Down(i) => return Action::FavMove(i, 1),
            Btn::Del(i) => return Action::FavDel(i),
            Btn::Pct(_) | Btn::PctStep(_) => {
                self.pct.value = match b {
                    Btn::Pct(v) => v,
                    Btn::PctStep(d) => (self.pct.value + d).clamp(0, 100),
                    _ => self.pct.value,
                };
                return Action::HomeSet { id: self.pct.id.clone(), value: self.pct.value };
            }
            Btn::LibPlayAll => {
                if let LibView::Tracks(p) = &self.lib.view {
                    return Action::LibPlay(p.uri.clone());
                }
            }
            Btn::LibItem(i) => {
                let Some(it) = self.lib.items.get(i).cloned() else { return Action::None };
                if it.kind == "event" || self.lib.view == LibView::Order {
                    return Action::None;
                }
                if self.lib.view == LibView::Devices {
                    return Action::HomeToggle(it.id);
                }
                if it.kind == "playlist" {
                    self.lib.view = LibView::Tracks(it.clone());
                    self.lib.items.clear();
                    self.lib.scroll = 0.0;
                    self.lib.drag_base = 0.0;
                    self.lib.loading = true;
                    self.lib.error.clear();
                    return Action::LibRequest { action: "tracks".into(), id: it.id, q: String::new() };
                }
                return Action::LibPlay(it.uri);
            }
            Btn::RowPlay(i) => {
                if let Some(it) = self.lib.items.get(i).filter(|it| !it.uri.is_empty()) {
                    return Action::LibPlay(it.uri.clone());
                }
            }
            Btn::BoardLight => {
                LED_OFF.store(!leds_off(), Ordering::Relaxed);
                self.msg = if leds_off() { "Board-Licht aus: den Zustand zeigt der Rand (ab Board-Firmware 0.6.3)".into() } else { String::new() };
                return Action::SaveLed;
            }
            Btn::Wifi => {
                self.page = Page::Wifi;
                self.msg.clear();
                self.nets = None;
                return Action::Scan;
            }
            Btn::Rescan => {
                self.nets = None;
                return Action::Scan;
            }
            Btn::Room => self.keyboard(Purpose::Room, room),
            Btn::Updates => {
                self.page = Page::Update;
                self.msg.clear();
            }
            Btn::Sync => {
                self.page = Page::Sync;
                self.msg.clear();
            }
            Btn::SyncStart => {
                self.msg = "Messe … bitte kurz leise sein".into();
                return Action::SyncMeasure;
            }
            Btn::SyncStep(d) => {
                // Text früher heißt: weniger Verzögerung abziehen
                SYNC.store((sync_ms() - d).clamp(SYNC_MIN, SYNC_MAX), Ordering::Relaxed);
                self.msg.clear();
                return Action::SaveSync;
            }
            Btn::Phone => {
                self.page = Page::Phone;
                self.msg.clear();
            }
            Btn::Smart => {
                self.page = Page::Smart;
                self.msg.clear();
            }
            Btn::SmartDevices | Btn::SmartOrder => {
                self.page = Page::Library;
                self.lib = Lib { view: if b == Btn::SmartDevices { LibView::Devices } else { LibView::Order }, loading: true, ..Lib::default() };
                return Action::SmartList;
            }
            Btn::PhonePair => {
                self.msg = "Station ist jetzt sichtbar …".into();
                return Action::PhonePair;
            }
            Btn::PhoneRemove => {
                self.msg = "Handy entfernt".into();
                return Action::PhoneRemove;
            }
            Btn::PhoneHere => {
                self.msg.clear();
                return Action::PhoneHere;
            }
            Btn::PhoneStep(d) => {
                self.msg.clear();
                return Action::PhoneStep(d);
            }
            Btn::PhoneAll => {
                self.msg = "Zählt, so weit Bluetooth reicht".into();
                return Action::PhoneAll;
            }
            Btn::Flip => {
                FLIP.store(!flipped(), Ordering::Relaxed);
                return Action::SaveFlip;
            }
            Btn::Frame => {
                FRAME.store(!frame_on(), Ordering::Relaxed);
                self.msg = if frame_on() { "Fotos kommen nach 2 Minuten ohne Antippen".into() } else { String::new() };
                return Action::SaveFrame;
            }
            Btn::Bright => {
                self.page = Page::Brightness;
                self.msg.clear();
            }
            Btn::BrightDown | Btn::BrightUp => {
                let step = if b == Btn::BrightUp { 10 } else { -10 };
                BRIGHT.store((bright() as i32 + step).clamp(10, 100) as u32, Ordering::Relaxed);
                return Action::SaveBrightness;
            }
            Btn::Reboot => {
                if self.confirm_reboot {
                    self.msg = "Pi startet neu …".into();
                    return Action::Reboot;
                }
                self.confirm_reboot = true;
            }
            Btn::Net(i) => {
                let Some(n) = self.nets.as_ref().and_then(|n| n.get(i)).cloned() else { return Action::None };
                if !n.secure {
                    self.msg = format!("Verbinde mit {} …", n.ssid);
                    return Action::Connect { ssid: n.ssid, pass: String::new() };
                }
                self.keyboard(Purpose::WifiPass(n.ssid), "");
            }
            Btn::Key(c) => {
                if self.text.chars().count() < 64 {
                    self.text.push(c);
                }
                self.shift = false; // wie am Handy: Großschreibung gilt für einen Buchstaben
            }
            Btn::Shift => self.shift = !self.shift,
            Btn::Symbols => {
                self.symbols = !self.symbols;
                self.shift = false;
            }
            Btn::Backspace => {
                self.text.pop();
            }
            Btn::Space => self.text.push(' '),
            Btn::Ok => {
                let text = std::mem::take(&mut self.text);
                match self.page.clone() {
                    Page::Keyboard(Purpose::WifiPass(ssid)) => {
                        self.page = Page::Wifi;
                        self.msg = format!("Verbinde mit {ssid} …");
                        return Action::Connect { ssid, pass: text };
                    }
                    Page::Keyboard(Purpose::Search) => {
                        let q = text.trim().to_string();
                        self.page = Page::Library;
                        if q.is_empty() {
                            return Action::None;
                        }
                        self.lib.view = LibView::Search;
                        self.lib.items.clear();
                        self.lib.scroll = 0.0;
                        self.lib.drag_base = 0.0;
                        self.lib.loading = true;
                        self.lib.error.clear();
                        return Action::LibRequest { action: "search".into(), id: String::new(), q };
                    }
                    Page::Keyboard(Purpose::Filter) => {
                        self.page = Page::Library;
                        self.lib.filter = text.trim().to_string();
                        self.lib.scroll = 0.0;
                        self.lib.drag_base = 0.0;
                        let (all, err) = (self.lib.all.clone(), self.lib.error.clone());
                        let loaded = !self.lib.loading;
                        self.lib.set_devices(all, &err, loaded);
                    }
                    Page::Keyboard(Purpose::Task) => {
                        let t = text.trim().to_string();
                        if t.is_empty() {
                            return Action::Close;
                        }
                        return Action::TaskAdd(t);
                    }
                    Page::Keyboard(Purpose::Room) => {
                        let room = text.trim().to_string();
                        self.page = Page::Main;
                        if room.is_empty() {
                            self.msg = "Raum darf nicht leer sein".into();
                            return Action::None;
                        }
                        self.msg = format!("Raum: {room}");
                        return Action::SetRoom(room);
                    }
                    _ => {}
                }
            }
            Btn::UpdateStation => {
                self.msg = "Lade neue Station …".into();
                return Action::UpdateStation;
            }
            Btn::FlashBoard => {
                self.msg = "Suche neueste Firmware …".into();
                return Action::FlashBoard;
            }
        }
        Action::None
    }

    fn keyboard(&mut self, p: Purpose, prefill: &str) {
        self.page = Page::Keyboard(p);
        self.text = prefill.to_string();
        self.shift = false;
        self.symbols = false;
        self.msg.clear();
    }
}

const KEYS: [&str; 4] = ["1234567890ß", "qwertzuiopü", "asdfghjklöä", "yxcvbnm-"];
const SYMS: [&str; 4] = ["1234567890?", "!@#$%&*()+=", "/\\:;'\",.<>~", "_[]{}|^`"];

/// Zeichen einer Taste (mit Umschalten)
fn key_char(c: char, shift: bool) -> char {
    if shift { c.to_uppercase().next().filter(|u| *u != 'S' || c == 's').unwrap_or(c) } else { c }
}

const M: f32 = 18.0;
const TOP: f32 = 76.0;

/// So weit (Pixel) nach rechts wischen, damit es im Menü zurückgeht
pub const SWIPE_BACK: f32 = 120.0;

/// Wo „Zurück“ (oder auf der Übersicht „Schließen“) liegt: dort tippt Wischen nach rechts
pub fn back_point(m: &Menu, w: usize, h: usize) -> Option<crate::touch::Tap> {
    buttons(m, w, h)
        .into_iter()
        .find(|(_, b)| matches!(b, Btn::Back | Btn::Close))
        .map(|(r, _)| crate::touch::Tap { x: r.x + r.w / 2.0, y: r.y + r.h / 2.0 })
}

/// Kacheln der Einstellungen (6 × 2), in dieser Reihenfolge
// unten links (Index 6) liegt die Ecke, die das Menü öffnet: dort kein Schalter, sondern eine Unterseite;
// unten rechts bleibt frei (Ecke für leiser)
const TILES: [Btn; 11] = [Btn::Wifi, Btn::Room, Btn::Smart, Btn::Bright, Btn::Frame, Btn::Flip, Btn::Sync, Btn::Phone, Btn::BoardLight, Btn::Updates, Btn::Reboot];
const COLS: usize = 6;
/// Platz unten für die Infos (IP, Board, Server …)
const FOOTER: f32 = 64.0;

fn tile_rect(w: f32, h: f32, i: usize) -> Rect {
    let (cols, gap) = (COLS as f32, 10.0);
    let tw = (w - 2.0 * M - (cols - 1.0) * gap) / cols;
    let th = (h - TOP - FOOTER - 8.0 - gap) / 2.0;
    Rect { x: M + (i % COLS) as f32 * (tw + gap), y: TOP + 4.0 + (i / COLS) as f32 * (th + gap), w: tw, h: th }
}

/// Alle Knöpfe der aktuellen Seite mit ihrer Fläche (für Zeichnen und Antippen)
pub fn buttons(m: &Menu, w: usize, h: usize) -> Vec<(Rect, Btn)> {
    let (w, h) = (w as f32, h as f32);
    let mut v = Vec::new();
    let top_btn = |x: f32| Rect { x, y: 12.0, w: 150.0, h: 52.0 };
    // Zurück: runder Knopf links oben (auf jeder Unterseite gleich); Schließen rund rechts oben
    let back = Rect { x: M - 6.0, y: 6.0, w: 64.0, h: 64.0 };
    match &m.page {
        Page::Main => {
            v.push((Rect { x: w - M - 58.0, y: 6.0, w: 64.0, h: 64.0 }, Btn::Close));
            for (i, b) in TILES.into_iter().enumerate() {
                v.push((tile_rect(w, h, i), b));
            }
        }
        Page::Wifi => {
            v.push((back, Btn::Back));
            v.push((top_btn(w - M - 150.0), Btn::Rescan));
            let row = 56.0;
            let n = m.nets.as_ref().map(|n| n.len()).unwrap_or(0);
            let fit = ((h - TOP - 50.0) / row).floor().max(1.0) as usize;
            for i in 0..n.min(fit) {
                v.push((Rect { x: M, y: TOP + 4.0 + i as f32 * row, w: w - 2.0 * M, h: row - 6.0 }, Btn::Net(i)));
            }
        }
        Page::Keyboard(_) => {
            v.push((back, Btn::Back));
            let rows = 5.0;
            let gap = 6.0;
            let kh = ((h - 150.0) / rows - gap).min(58.0);
            let y0 = h - M - rows * (kh + gap) + gap;
            let kw = (w - 2.0 * M) / 11.0;
            let set = if m.symbols { SYMS } else { KEYS };
            for (r, line) in set.iter().enumerate() {
                let y = y0 + r as f32 * (kh + gap);
                let mut x = M;
                if r == 3 {
                    v.push((Rect { x, y, w: kw * 1.5 - gap, h: kh }, Btn::Shift));
                    x += kw * 1.5;
                }
                for c in line.chars() {
                    v.push((Rect { x, y, w: kw - gap, h: kh }, Btn::Key(key_char(c, m.shift))));
                    x += kw;
                }
                if r == 3 {
                    v.push((Rect { x, y, w: w - M - x, h: kh }, Btn::Backspace));
                }
            }
            let y = y0 + 4.0 * (kh + gap);
            v.push((Rect { x: M, y, w: kw * 2.0 - gap, h: kh }, Btn::Symbols));
            v.push((Rect { x: M + kw * 2.0, y, w: kw * 6.0 - gap, h: kh }, Btn::Space));
            v.push((Rect { x: M + kw * 8.0, y, w: kw * 3.0, h: kh }, Btn::Ok));
        }
        Page::Library => {
            v.push((back, Btn::Back));
            match &m.lib.view {
                LibView::Tracks(p) if !p.uri.is_empty() => v.push((Rect { x: w - M - 190.0, y: 12.0, w: 190.0, h: 52.0 }, Btn::LibPlayAll)),
                LibView::Tracks(_) | LibView::Day(_) | LibView::Order => {}
                _ => v.push((top_btn(w - M - 150.0), Btn::LibSearch)),
            }
            for i in 0..m.lib.items.len() {
                let y = TOP + 4.0 + i as f32 * ROW - m.lib.scroll;
                if y + ROW > TOP && y < h {
                    let (full, rh) = (w - 2.0 * M, ROW - 6.0);
                    match m.lib.view {
                        LibView::Devices => {
                            v.push((Rect { x: M, y, w: full - 80.0, h: rh }, Btn::LibItem(i)));
                            v.push((Rect { x: M + full - 72.0, y, w: 72.0, h: rh }, Btn::Star(i)));
                        }
                        LibView::Order => {
                            v.push((Rect { x: M, y, w: full - 240.0, h: rh }, Btn::LibItem(i)));
                            for (k, b) in [Btn::Up(i), Btn::Down(i), Btn::Del(i)].into_iter().enumerate() {
                                v.push((Rect { x: M + full - 232.0 + k as f32 * 80.0, y, w: 72.0, h: rh }, b));
                            }
                        }
                        LibView::Playlists | LibView::Search if m.lib.items[i].kind == "playlist" && !m.lib.items[i].uri.is_empty() => {
                            v.push((Rect { x: M, y, w: full - 80.0, h: rh }, Btn::LibItem(i)));
                            v.push((Rect { x: M + full - 72.0, y, w: 72.0, h: rh }, Btn::RowPlay(i)));
                        }
                        _ => v.push((Rect { x: M, y, w: full, h: rh }, Btn::LibItem(i))),
                    }
                }
            }
        }
        Page::Percent => {
            v.push((back, Btn::Back));
            v.push((Rect { x: M, y: TOP + 40.0, w: 120.0, h: 100.0 }, Btn::PctStep(-10)));
            v.push((Rect { x: w - M - 120.0, y: TOP + 40.0, w: 120.0, h: 100.0 }, Btn::PctStep(10)));
            let bw = (w - 2.0 * M) / 5.0;
            for (k, p) in [0, 25, 50, 75, 100].into_iter().enumerate() {
                v.push((Rect { x: M + k as f32 * bw + 4.0, y: TOP + 220.0, w: bw - 8.0, h: 84.0 }, Btn::Pct(p)));
            }
        }
        Page::Brightness => {
            v.push((back, Btn::Back));
            let bw = 120.0;
            let y = TOP + 70.0;
            v.push((Rect { x: M, y, w: bw, h: 110.0 }, Btn::BrightDown));
            v.push((Rect { x: w - M - bw, y, w: bw, h: 110.0 }, Btn::BrightUp));
        }
        Page::Sync => {
            v.push((back, Btn::Back));
            v.push((Rect { x: M, y: TOP + 60.0, w: w - 2.0 * M, h: 76.0 }, Btn::SyncStart));
            let bw = (w - 2.0 * M - 16.0) / 2.0;
            v.push((Rect { x: M, y: TOP + 220.0, w: bw, h: 66.0 }, Btn::SyncStep(-100)));
            v.push((Rect { x: M + bw + 16.0, y: TOP + 220.0, w: bw, h: 66.0 }, Btn::SyncStep(100)));
        }
        Page::Phone => {
            v.push((back, Btn::Back));
            let p = crate::phone::state();
            let pairing = p.pairing.is_some();
            if p.saved.is_some() && !pairing {
                let bw = (w - 2.0 * M - 3.0 * 12.0) / 4.0;
                for (k, b) in [Btn::PhoneStep(crate::phone::STEP), Btn::PhoneHere, Btn::PhoneStep(-crate::phone::STEP), Btn::PhoneAll].into_iter().enumerate() {
                    v.push((Rect { x: M + k as f32 * (bw + 12.0), y: TOP + 170.0, w: bw, h: 66.0 }, b));
                }
            }
            if !pairing {
                let bw = (w - 2.0 * M - 16.0) / 2.0;
                v.push((Rect { x: M, y: TOP + 260.0, w: bw, h: 66.0 }, Btn::PhonePair));
                if p.saved.is_some() {
                    v.push((Rect { x: M + bw + 16.0, y: TOP + 260.0, w: bw, h: 66.0 }, Btn::PhoneRemove));
                }
            }
        }
        Page::Smart => {
            v.push((back, Btn::Back));
            v.push((Rect { x: M, y: TOP + 20.0, w: w - 2.0 * M, h: 96.0 }, Btn::SmartDevices));
            v.push((Rect { x: M, y: TOP + 132.0, w: w - 2.0 * M, h: 96.0 }, Btn::SmartOrder));
        }
        Page::Update => {
            v.push((back, Btn::Back));
            let bw = w - 2.0 * M;
            v.push((Rect { x: M, y: TOP + 50.0, w: bw, h: 66.0 }, Btn::UpdateStation));
            v.push((Rect { x: M, y: TOP + 130.0, w: bw, h: 66.0 }, Btn::FlashBoard));
        }
    }
    v
}

fn label(m: &Menu, b: Btn) -> String {
    match b {
        Btn::Close => "Schließen".into(),
        Btn::Back => "Zurück".into(),
        Btn::BoardLight => "Board-Licht".into(),
        Btn::RowPlay(_) => String::new(),
        Btn::Wifi => "WLAN".into(),
        Btn::Room => "Raum".into(),
        Btn::Updates => "Updates".into(),
        Btn::Bright => "Helligkeit".into(),
        Btn::Sync => "Songtext".into(),
        Btn::SyncStart => "Abgleichen (Messton + Mikrofon)".into(),
        Btn::SyncStep(d) => if d > 0 { "Text früher".into() } else { "Text später".into() },
        Btn::Phone => "Handy".into(),
        Btn::Smart => "Smart Home".into(),
        Btn::SmartDevices => "Geräte & Favoriten".into(),
        Btn::SmartOrder => "Favoriten ordnen".into(),
        Btn::PhonePair => if crate::phone::state().saved.is_some() { "Neu koppeln".into() } else { "Handy koppeln".into() },
        Btn::PhoneRemove => "Handy entfernen".into(),
        Btn::PhoneHere => "Grenze hier".into(),
        Btn::PhoneStep(d) => if d > 0 { "Näher".into() } else { "Weiter".into() },
        Btn::PhoneAll => "Überall".into(),
        Btn::Flip => "Drehen".into(),
        Btn::Frame => "Fotorahmen".into(),
        Btn::LibSearch => "Suche".into(),
        Btn::LibPlayAll => "Abspielen".into(),
        Btn::Star(i) => if m.lib.items.get(i).is_some_and(|x| x.uri == "fav") { "★".into() } else { "☆".into() },
        Btn::Up(_) => "↑".into(),
        Btn::Down(_) => "↓".into(),
        Btn::Del(_) => "✕".into(),
        Btn::Pct(p) => format!("{p} %"),
        Btn::PctStep(d) => if d < 0 { "−".into() } else { "+".into() },
        Btn::LibItem(i) => m.lib.items.get(i).map(|x| x.name.clone()).unwrap_or_default(),
        Btn::BrightDown => "−".into(),
        Btn::BrightUp => "+".into(),
        Btn::Reboot => if m.confirm_reboot { "Wirklich?".into() } else { "Neustart".into() },
        Btn::Rescan => "Neu suchen".into(),
        Btn::Net(i) => m.nets.as_ref().and_then(|n| n.get(i)).map(|n| n.ssid.clone()).unwrap_or_default(),
        Btn::Key(c) => c.to_string(),
        Btn::Shift => if m.shift { "ABC".into() } else { "abc".into() },
        Btn::Symbols => if m.symbols { "ABC".into() } else { "?123".into() },
        Btn::Backspace => "⌫".into(),
        Btn::Space => "Leerzeichen".into(),
        Btn::Ok => match m.page {
            Page::Keyboard(Purpose::WifiPass(_)) => "Verbinden".into(),
            Page::Keyboard(Purpose::Search | Purpose::Filter) => "Suchen".into(),
            Page::Keyboard(Purpose::Task) => "Hinzufügen".into(),
            _ => "Speichern".into(),
        },
        Btn::UpdateStation => "Station aktualisieren".into(),
        Btn::FlashBoard => "Board: neueste Firmware flashen".into(),
    }
}

/// Was das Menü an Infos braucht (aus dem Status, wie auf der Verwaltungsseite)
pub struct Info<'a> {
    pub thumbs: &'a Thumbs,
    /// Zeilen „Bezeichnung – Wert“ für die Übersicht
    pub lines: &'a [(String, String)],
    /// letzte Zeilen des laufenden Vorgangs (Flashen)
    pub job: &'a [String],
    /// verbundenes WLAN
    pub ssid: &'a str,
    /// woraus Spotify gerade spielt (Kontext-URI), leer = nichts
    pub playing: &'a str,
}

/// Läuft diese Playlist gerade? Lieblingssongs haben bei Spotify den Kontext `spotify:user:…:collection`.
pub fn is_playing(it: &LibItem, playing: &str) -> bool {
    if it.kind != "playlist" || playing.is_empty() {
        return false;
    }
    if it.id == "liked" {
        return playing.ends_with(":collection");
    }
    !it.uri.is_empty() && it.uri == playing
}

const BG_BTN: u32 = 0x262626;
const BG_TILE: u32 = 0x1c1c1e;
const SPOTIFY_GREEN: u32 = 0x1ed760;
const BG_ACCENT: u32 = 0x1f6feb;
const BG_WARN: u32 = 0xb3261e;
const GRAY: u32 = 0x9a9a9a;

/// Farbe a mit Anteil t über b gemischt
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| (((a >> s) & 0xff) as f32 * t + ((b >> s) & 0xff) as f32 * (1.0 - t)).round() as u32;
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

/// Farbe des Icons einer Kachel
fn tile_color(b: Btn) -> u32 {
    match b {
        Btn::Wifi => 0x0a84ff,
        Btn::Room => 0xff9f0a,
        Btn::Bright => 0xffd60a,
        Btn::Frame => 0xbf5af2,
        Btn::Flip => 0x64d2ff,
        Btn::BoardLight => 0x30d158,
        Btn::Sync => 0xff375f,
        Btn::Phone => 0x5e5ce6,
        Btn::Smart | Btn::SmartDevices => 0xff9f0a,
        Btn::SmartOrder => 0x64d2ff,
        Btn::Updates => 0x30d158,
        _ => 0x98989d,
    }
}

/// Grüner runder Play-Knopf (Playlist-Zeilen)
fn play_circle(r: &mut Renderer, cx: f32, cy: f32, rad: f32) {
    r.fill_circle(cx, cy, rad, SPOTIFY_GREEN);
    let u = rad / 22.0;
    r.fill_tri([(cx - 6.0 * u, cy - 10.0 * u), (cx - 6.0 * u, cy + 10.0 * u), (cx + 11.0 * u, cy)], 0x000000);
}

/// Icon einer Kachel aus Formen (die Schrift hat keine Symbole), Mitte (cx, cy), etwa 34 px groß; `bg` = Grund darunter
fn icon(r: &mut Renderer, b: Btn, cx: f32, cy: f32, c: u32, bg: u32) {
    match b {
        Btn::Wifi => {
            // Signal: drei Balken
            for k in 0..3 {
                let bh = 8.0 + 7.0 * k as f32;
                r.fill_rrect(cx - 13.0 + k as f32 * 10.0, cy + 10.0 - bh, 7.0, bh, 2.5, c);
            }
        }
        Btn::Room => {
            r.fill_tri([(cx - 15.0, cy - 1.0), (cx + 15.0, cy - 1.0), (cx, cy - 15.0)], c);
            r.fill_rrect(cx - 11.0, cy - 3.0, 22.0, 17.0, 2.0, c);
            r.fill_rrect(cx - 3.5, cy + 4.0, 7.0, 10.0, 1.5, bg);
        }
        Btn::Bright => {
            r.fill_circle(cx, cy, 7.0, c);
            for k in 0..8 {
                let a = k as f32 * std::f32::consts::FRAC_PI_4;
                let (s, co) = a.sin_cos();
                r.thick_line((cx + co * 11.5, cy + s * 11.5), (cx + co * 15.0, cy + s * 15.0), 3.0, c);
            }
        }
        Btn::Frame => {
            r.fill_rrect(cx - 15.0, cy - 12.0, 30.0, 24.0, 4.0, c);
            r.fill_rrect(cx - 12.0, cy - 9.0, 24.0, 18.0, 2.0, bg);
            r.fill_tri([(cx - 10.0, cy + 7.0), (cx - 2.0, cy - 3.0), (cx + 5.0, cy + 7.0)], c);
            r.fill_tri([(cx + 1.0, cy + 7.0), (cx + 5.0, cy + 1.0), (cx + 10.0, cy + 7.0)], c);
            r.fill_circle(cx + 6.0, cy - 4.0, 2.5, c);
        }
        Btn::Flip => {
            r.ring(cx, cy, 11.0, 3.2, c);
            r.fill_rrect(cx + 2.0, cy - 16.0, 12.0, 10.0, 0.0, bg); // Lücke oben rechts
            r.fill_tri([(cx + 1.0, cy - 17.0), (cx + 1.0, cy - 5.0), (cx + 10.0, cy - 11.0)], c);
        }
        Btn::BoardLight => {
            // LED-Ring: acht Punkte im Kreis
            for k in 0..8 {
                let (s, co) = (k as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                r.fill_circle(cx + co * 12.0, cy + s * 12.0, 3.6, c);
            }
        }
        Btn::Sync => {
            r.fill_circle(cx - 6.0, cy + 8.0, 6.0, c);
            r.fill_rrect(cx - 1.5, cy - 14.0, 3.5, 22.0, 1.5, c);
            r.fill_tri([(cx + 1.0, cy - 14.0), (cx + 12.0, cy - 8.0), (cx + 1.0, cy - 4.0)], c);
        }
        Btn::Phone => {
            r.fill_rrect(cx - 10.0, cy - 16.0, 20.0, 32.0, 5.0, c);
            r.fill_rrect(cx - 7.0, cy - 12.0, 14.0, 22.0, 2.0, bg);
            r.fill_circle(cx, cy + 13.0, 1.8, bg);
        }
        Btn::Updates => {
            r.thick_line((cx, cy - 14.0), (cx, cy + 4.0), 3.5, c);
            r.fill_tri([(cx - 9.0, cy), (cx + 9.0, cy), (cx, cy + 10.0)], c);
            r.thick_line((cx - 13.0, cy + 14.0), (cx + 13.0, cy + 14.0), 3.5, c);
        }
        Btn::Smart => {
            // Glühbirne
            r.fill_circle(cx, cy - 4.0, 11.0, c);
            r.fill_rrect(cx - 5.5, cy + 4.0, 11.0, 7.0, 1.5, c);
            r.fill_rrect(cx - 4.5, cy + 12.0, 9.0, 3.0, 1.5, c);
        }
        Btn::SmartDevices => {
            for (dx, dy) in [(-7.0, -7.0), (7.0, -7.0), (-7.0, 7.0), (7.0, 7.0)] {
                r.fill_rrect(cx + dx - 5.5, cy + dy - 5.5, 11.0, 11.0, 3.0, c);
            }
        }
        Btn::SmartOrder => {
            for (k, len) in [24.0, 18.0, 12.0].into_iter().enumerate() {
                let yy = cy - 9.0 + k as f32 * 9.0;
                r.thick_line((cx - 12.0, yy), (cx - 12.0 + len, yy), 4.0, c);
            }
        }
        Btn::Reboot => {
            r.ring(cx, cy + 1.0, 12.0, 3.4, c);
            r.fill_rrect(cx - 6.0, cy - 15.0, 12.0, 12.0, 0.0, bg);
            r.thick_line((cx, cy - 15.0), (cx, cy - 1.0), 3.4, c);
        }
        _ => {}
    }
}

/// Vorschaubild einer Zeile; ohne Bild eine Note, bei den Lieblingssongs ein Herz
fn draw_thumb(r: &mut Renderer, it: &LibItem, cover: Option<&std::sync::Arc<Cover>>, x: f32, y: f32, size: f32) {
    if let Some(c) = cover {
        r.draw_cover(c, x, y, size, 8.0);
        return;
    }
    let (cx, cy, u) = (x + size / 2.0, y + size / 2.0, size / 10.0);
    if it.id == "liked" {
        r.fill_rrect(x, y, size, size, 8.0, 0x4b2fa8);
        for side in [-1.0, 1.0] {
            r.fill_rrect(cx + side * 1.2 * u - 1.45 * u, cy - 2.4 * u, 2.9 * u, 2.9 * u, 1.45 * u, 0xffffff);
        }
        r.fill_tri([(cx - 2.5 * u, cy - 0.4 * u), (cx + 2.5 * u, cy - 0.4 * u), (cx, cy + 2.6 * u)], 0xffffff);
    } else {
        r.fill_rrect(x, y, size, size, 8.0, 0x2a2a2a);
        r.fill_rrect(cx - 2.2 * u, cy + 0.8 * u, 2.6 * u, 2.0 * u, u, 0x777777);
        r.fill_rrect(cx - 0.1 * u, cy - 2.8 * u, 0.7 * u, 4.6 * u, 0.3 * u, 0x777777);
        r.fill_rrect(cx - 0.1 * u, cy - 2.8 * u, 2.4 * u, 1.1 * u, 0.4 * u, 0x777777);
    }
}

/// Menü bildschirmfüllend zeichnen. Liefert true, wenn sich etwas geändert hat.
pub fn draw(r: &mut Renderer, m: &Menu, info: &Info) -> bool {
    // neu zeichnen, sobald weitere Vorschaubilder der Liste da sind
    let loaded = m.lib.items.iter().filter(|i| info.thumbs.contains_key(&i.cover)).count();
    let key = format!("menu|{}|{:?}|{:?}|{}|{}|{loaded}", m.key(), info.lines, info.job, info.ssid, info.playing);
    if r.key == key {
        return false;
    }
    r.key = key;
    r.from_menu = true;
    r.buf.fill(0);
    let (w, h) = (r.w as f32, r.h as f32);
    if m.page == Page::Library {
        // Liste zuerst, dann die Kopfzeile darüber (die Liste läuft dahinter durch)
        for (rc, b) in buttons(m, r.w, r.h) {
            if let Btn::RowPlay(_) = b {
                r.fill_rrect(rc.x, rc.y, rc.w, rc.h, 12.0, BG_BTN);
                play_circle(r, rc.x + rc.w / 2.0, rc.y + rc.h / 2.0, 22.0);
                continue;
            }
            if matches!(b, Btn::Star(_) | Btn::Up(_) | Btn::Down(_) | Btn::Del(_)) {
                let fav = matches!(b, Btn::Star(i) if m.lib.items[i].uri == "fav");
                r.fill_rrect(rc.x, rc.y, rc.w, rc.h, 12.0, if fav { 0x5c4a12 } else { BG_BTN });
                // Zeichen selbst zeichnen: die Schrift hat nicht jedes Symbol
                let (cx, cy) = (rc.x + rc.w / 2.0, rc.y + rc.h / 2.0);
                match b {
                    Btn::Up(_) => r.fill_tri([(cx, cy - 11.0), (cx - 13.0, cy + 9.0), (cx + 13.0, cy + 9.0)], 0xffffff),
                    Btn::Down(_) => r.fill_tri([(cx, cy + 11.0), (cx - 13.0, cy - 9.0), (cx + 13.0, cy - 9.0)], 0xffffff),
                    Btn::Del(_) => r.text("x", 28.0, cx, cy + 9.0, 0xffffff, 1, rc.w),
                    _ => {
                        let c = if fav { 0xffd166 } else { 0x777777 };
                        let p = |k: usize| {
                            let a = std::f32::consts::PI * (k as f32 / 5.0) - std::f32::consts::FRAC_PI_2;
                            let rad = if k % 2 == 0 { 16.0 } else { 7.0 };
                            (cx + a.cos() * rad, cy + a.sin() * rad)
                        };
                        for k in 0..10 {
                            r.fill_tri([(cx, cy), p(k), p(k + 1)], c);
                        }
                    }
                }
                continue;
            }
            let Btn::LibItem(i) = b else { continue };
            let it = &m.lib.items[i];
            let now = is_playing(it, info.playing);
            // läuft gerade: grün umrandet, Name grün, rechts kleine Pegel-Balken und „Läuft gerade“
            if now {
                r.fill_rrect(rc.x - 2.0, rc.y - 2.0, rc.w + 4.0, rc.h + 4.0, 14.0, SPOTIFY_GREEN);
            }
            r.fill_rrect(rc.x, rc.y, rc.w, rc.h, 12.0, if now { mix(SPOTIFY_GREEN, BG_BTN, 0.14) } else { BG_BTN });
            let mut x = rc.x + 18.0;
            if matches!(it.kind.as_str(), "playlist" | "track") {
                let size = rc.h - 8.0;
                draw_thumb(r, it, info.thumbs.get(&it.cover), rc.x + 4.0, rc.y + 4.0, size);
                x = rc.x + size + 18.0;
            }
            let mut tw = rc.x + rc.w - 18.0 - x;
            if now {
                let bx = rc.x + rc.w - 44.0;
                for (k, bh) in [14.0, 24.0, 18.0].into_iter().enumerate() {
                    r.fill_rrect(bx + k as f32 * 9.0, rc.y + rc.h / 2.0 + 12.0 - bh, 5.0, bh, 2.0, SPOTIFY_GREEN);
                }
                tw -= 40.0;
            }
            r.text(&it.name, 22.0, x, rc.y + 28.0, if now { SPOTIFY_GREEN } else { 0xffffff }, 0, tw);
            let sub = if now { if it.sub.is_empty() { "Läuft gerade".to_string() } else { format!("Läuft gerade · {}", it.sub) } } else { it.sub.clone() };
            r.text(&sub, 17.0, x, rc.y + 50.0, GRAY, 0, tw);
        }
        for y in 0..TOP as usize {
            let row = y * r.w;
            r.buf[row..row + r.w].fill(0);
        }
        let msg = if !m.lib.error.is_empty() {
            Some((m.lib.error.as_str(), 0xffd166))
        } else if m.lib.loading {
            Some(("Lade …", GRAY))
        } else if m.lib.items.is_empty() {
            Some((if matches!(m.lib.view, LibView::Day(_)) { "Keine Termine" } else { "Nichts gefunden" }, GRAY))
        } else {
            None
        };
        if let Some((t, c)) = msg {
            r.text(t, 24.0, w / 2.0, h / 2.0, c, 1, w - 2.0 * M);
        }
    }
    let title = match &m.page {
        Page::Main => "Einstellungen".to_string(),
        Page::Wifi => "WLAN".into(),
        Page::Keyboard(Purpose::WifiPass(s)) => format!("Passwort für {s}"),
        Page::Keyboard(Purpose::Room) => "Raum".into(),
        Page::Update => "Updates".into(),
        Page::Brightness => "Helligkeit".into(),
        Page::Sync => "Songtext-Sync".into(),
        Page::Phone => "Handy in der Nähe".into(),
        Page::Smart => "Smart Home".into(),
        Page::Library => match &m.lib.view {
            LibView::Playlists => "Playlists".into(),
            LibView::Tracks(p) => p.name.clone(),
            LibView::Search => "Suche".into(),
            LibView::Day(t) => t.clone(),
            LibView::Devices => if m.lib.filter.is_empty() { "Alle Geräte".into() } else { format!("Suche: {}", m.lib.filter) },
            LibView::Order => "Favoriten ordnen".into(),
        },
        Page::Keyboard(Purpose::Search) => "Suche in Spotify".into(),
        Page::Keyboard(Purpose::Filter) => "Gerät suchen".into(),
        Page::Keyboard(Purpose::Task) => "Neue Aufgabe".into(),
        Page::Percent => m.pct.name.clone(),
    };
    let title_x = if m.page == Page::Main { M } else { M + 70.0 };
    r.text(&title, 30.0, title_x, 50.0, 0xffffff, 0, w - title_x - 180.0);

    match &m.page {
        Page::Main => {
            let line = |k: &str| info.lines.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone()).unwrap_or_default();
            for (i, b) in TILES.into_iter().enumerate() {
                let rc = tile_rect(w, h, i);
                let warn = b == Btn::Reboot && m.confirm_reboot;
                let on = match b {
                    Btn::Frame => Some(frame_on()),
                    Btn::Flip => Some(flipped()),
                    Btn::BoardLight => Some(!leds_off()),
                    _ => None,
                };
                let bg = if warn { BG_WARN } else { BG_TILE };
                r.fill_rrect(rc.x, rc.y, rc.w, rc.h, 18.0, bg);
                let (cx, cy) = (rc.x + rc.w / 2.0, rc.y + rc.h * 0.36);
                let tint = if warn { 0xffffff } else { tile_color(b) };
                r.fill_circle(cx, cy, 27.0, if warn { 0xd0453c } else { mix(tint, bg, 0.22) });
                icon(r, b, cx, cy, tint, mix(tint, bg, 0.22));
                r.text(&label(m, b), 19.0, cx, rc.y + rc.h * 0.72, 0xffffff, 1, rc.w - 14.0);
                let sub = match b {
                    Btn::Wifi => {
                        let n = info.ssid.to_string();
                        if n.is_empty() { "nicht verbunden".into() } else { n }
                    }
                    Btn::Room => line("Raum"),
                    Btn::Bright => format!("{} %", bright()),
                    Btn::Frame | Btn::Flip | Btn::BoardLight => {
                        let on = on.unwrap_or(false);
                        match b {
                            Btn::Flip => if on { "180°".into() } else { "normal".into() },
                            Btn::BoardLight if !on => "nur Display".into(),
                            _ => if on { "An".into() } else { "Aus".into() },
                        }
                    }
                    Btn::Sync => format!("{} ms", sync_ms()),
                    Btn::Phone => crate::phone::state().saved.map(|s| s.name).unwrap_or_else(|| "nicht gekoppelt".into()),
                    Btn::Smart => "Favoriten".into(),
                    Btn::Updates => format!("Station {}", line("Station")),
                    Btn::Reboot => if warn { "nochmal tippen".into() } else { "Pi".into() },
                    _ => String::new(),
                };
                r.text(&sub, 15.0, cx, rc.y + rc.h * 0.72 + 22.0, if warn { 0xffffff } else { GRAY }, 1, rc.w - 14.0);
                if let Some(on) = on {
                    // kleiner Schalter oben rechts in der Kachel
                    let (sx, sy) = (rc.x + rc.w - 46.0, rc.y + 12.0);
                    r.fill_rrect(sx, sy, 34.0, 20.0, 10.0, if on { 0x30d158 } else { 0x48484a });
                    r.fill_circle(if on { sx + 24.0 } else { sx + 10.0 }, sy + 10.0, 7.5, 0xffffff);
                }
            }
            // Infos unten, zwei Zeilen (was nicht schon auf den Kacheln steht)
            let rest: Vec<String> = info.lines.iter().filter(|(k, _)| !matches!(k.as_str(), "Station" | "Raum" | "WLAN")).map(|(k, v)| format!("{k} {v}")).collect();
            let half = rest.len().div_ceil(2);
            let (a, b) = rest.split_at(half.min(rest.len()));
            r.text(&a.join("  ·  "), 16.0, M, h - FOOTER + 24.0, GRAY, 0, w - 2.0 * M);
            r.text(&b.join("  ·  "), 16.0, M, h - FOOTER + 48.0, GRAY, 0, w - 2.0 * M);
        }
        Page::Library => {}
        Page::Percent => {
            let (bx, bw) = (M + 144.0, w - 2.0 * (M + 144.0));
            r.fill_rrect(bx, TOP + 80.0, bw, 20.0, 10.0, 0x262626);
            if m.pct.value > 0 {
                r.fill_rrect(bx, TOP + 80.0, (bw * m.pct.value as f32 / 100.0).max(20.0), 20.0, 10.0, 0xffd166);
            }
            r.text(&format!("{} %", m.pct.value), 36.0, w / 2.0, TOP + 160.0, 0xffffff, 1, w);
        }
        Page::Wifi => match &m.nets {
            None => r.text("Suche WLANs …", 24.0, w / 2.0, h / 2.0, GRAY, 1, w),
            Some(n) if n.is_empty() => r.text("Kein WLAN gefunden", 24.0, w / 2.0, h / 2.0, GRAY, 1, w),
            Some(_) => {}
        },
        Page::Keyboard(_) => {
            let fy = TOP + 4.0;
            r.fill_rrect(M, fy, w - 2.0 * M, 52.0, 12.0, 0x161616);
            let shown = format!("{}|", m.text);
            r.text(&shown, 26.0, M + 16.0, fy + 35.0, 0xffffff, 0, w - 2.0 * M - 32.0);
        }
        Page::Brightness => {
            // Balken zwischen den beiden Knöpfen
            let (bx, bw) = (M + 120.0 + 24.0, w - 2.0 * (M + 120.0 + 24.0));
            let y = TOP + 70.0 + 45.0;
            r.fill_rrect(bx, y, bw, 20.0, 10.0, 0x262626);
            let fill = bw * bright() as f32 / 100.0;
            r.fill_rrect(bx, y, fill.max(20.0), 20.0, 10.0, 0xffffff);
            r.text(&format!("{} %", bright()), 36.0, w / 2.0, y + 90.0, 0xffffff, 1, w);
        }
        Page::Sync => {
            r.text("Spielt drei Töne und misst, wann sie zu hören sind.", 20.0, M, TOP + 30.0, GRAY, 0, w - 2.0 * M);
            r.text(&format!("Verzögerung: {} ms", sync_ms()), 30.0, w / 2.0, TOP + 190.0, 0xffffff, 1, w);
        }
        Page::Phone => {
            let p = crate::phone::state();
            let now = Instant::now();
            let mut y = TOP + 34.0;
            let mut line = |t: &str, size: f32, c: u32| {
                r.text(t, size, M, y, c, 0, w - 2.0 * M);
                y += size + 14.0;
            };
            if let Some(until) = p.pairing {
                line(&format!("Station ist sichtbar (noch {} s)", until.saturating_duration_since(now).as_secs()), 26.0, 0xffffff);
                line("Am Handy: Einstellungen > Bluetooth > Neues Gerät koppeln", 20.0, GRAY);
                line("dann „IDA Station“ antippen und bestätigen", 20.0, GRAY);
            } else if let Some(s) = &p.saved {
                let (state, c) = match p.present {
                    Some(true) => ("ist da", 0x7bd88f),
                    Some(false) => ("ist weg", 0xffd166),
                    None => ("wird geprüft …", GRAY),
                };
                line(&format!("{} {state}", s.name), 28.0, c);
                let sig = match (p.answers, p.rssi) {
                    (true, Some(r)) => format!("Signal jetzt: {r}"),
                    (true, None) => "antwortet (ohne Signalwert)".into(),
                    (false, _) => "antwortet gerade nicht".into(),
                };
                let lim = match s.limit {
                    Some(l) => format!("Grenze: {l} (stärker = näher)"),
                    None => "Grenze: keine, so weit Bluetooth reicht".into(),
                };
                line(&format!("{sig} · {lim}"), 20.0, 0xffffff);
                line("Stell dich an den Rand, bis wohin es zählen soll, und tippe „Grenze hier“.", 18.0, GRAY);
            } else {
                line("Noch kein Handy gekoppelt", 28.0, 0xffffff);
                line("Einmal koppeln, dann weiß die Station, ob dein Handy in der Nähe ist –", 20.0, GRAY);
                line("auch wenn es seine Bluetooth-Adresse wechselt.", 20.0, GRAY);
            }
        }
        Page::Smart => {
            r.text("Die Favoriten liegen als Kacheln auf der Smart-Home-Seite (auf jeder Seite von unten nach oben wischen).", 17.0, M, TOP + 270.0, GRAY, 0, w - 2.0 * M);
        }
        Page::Update => {
            let ver = info.lines.iter().find(|(k, _)| k == "Station").map(|(_, v)| v.as_str()).unwrap_or("");
            r.text(&format!("Station {ver} · Board-Updates laufen über das USB-Kabel"), 20.0, M, TOP + 26.0, GRAY, 0, w - 2.0 * M);
            let mut y = TOP + 240.0;
            for l in info.job.iter().rev().take(4).collect::<Vec<_>>().into_iter().rev() {
                r.text(l, 18.0, M, y, GRAY, 0, w - 2.0 * M);
                y += 26.0;
            }
        }
    }

    for (rc, b) in buttons(m, r.w, r.h) {
        if matches!(b, Btn::LibItem(_) | Btn::RowPlay(_) | Btn::Star(_) | Btn::Up(_) | Btn::Down(_) | Btn::Del(_)) {
            continue; // schon gezeichnet (unter der Kopfzeile)
        }
        if m.page == Page::Main && TILES.contains(&b) {
            continue; // Kacheln, oben gezeichnet
        }
        let (cx, cy) = (rc.x + rc.w / 2.0, rc.y + rc.h / 2.0);
        match b {
            Btn::Back => {
                // runder Knopf mit Pfeil nach links
                r.fill_circle(cx, cy, 26.0, BG_BTN);
                r.thick_line((cx + 4.0, cy - 11.0), (cx - 7.0, cy), 4.0, 0xffffff);
                r.thick_line((cx - 7.0, cy), (cx + 4.0, cy + 11.0), 4.0, 0xffffff);
                continue;
            }
            Btn::Close => {
                r.fill_circle(cx, cy, 26.0, BG_BTN);
                r.thick_line((cx - 9.0, cy - 9.0), (cx + 9.0, cy + 9.0), 4.0, 0xffffff);
                r.thick_line((cx - 9.0, cy + 9.0), (cx + 9.0, cy - 9.0), 4.0, 0xffffff);
                continue;
            }
            Btn::LibPlayAll => {
                // grüner Knopf wie in Spotify: Dreieck und „Abspielen“
                r.fill_rrect(rc.x, rc.y, rc.w, rc.h, rc.h / 2.0, SPOTIFY_GREEN);
                let px = rc.x + 30.0;
                r.fill_tri([(px - 7.0, cy - 11.0), (px - 7.0, cy + 11.0), (px + 12.0, cy)], 0x000000);
                r.text("Abspielen", 21.0, rc.x + 50.0, cy + 8.0, 0x000000, 0, rc.w - 58.0);
                continue;
            }
            Btn::SmartDevices | Btn::SmartOrder => {
                // Zeile wie in den Einstellungen am Handy: Icon links, Titel und kurze Erklärung, Pfeil rechts
                r.fill_rrect(rc.x, rc.y, rc.w, rc.h, 18.0, BG_TILE);
                let (ix, tint) = (rc.x + 52.0, tile_color(b));
                r.fill_circle(ix, cy, 28.0, mix(tint, BG_TILE, 0.22));
                icon(r, b, ix, cy, tint, mix(tint, BG_TILE, 0.22));
                let sub = if b == Btn::SmartDevices { "Antippen schaltet, Stern macht zum Favoriten, lang drücken dimmt" } else { "Reihenfolge der Kacheln ändern oder Favoriten entfernen" };
                r.text(&label(m, b), 24.0, rc.x + 100.0, cy - 4.0, 0xffffff, 0, rc.w - 160.0);
                r.text(sub, 17.0, rc.x + 100.0, cy + 22.0, GRAY, 0, rc.w - 160.0);
                let ax = rc.x + rc.w - 32.0;
                r.thick_line((ax - 5.0, cy - 9.0), (ax + 4.0, cy), 3.5, 0x6a6a6a);
                r.thick_line((ax + 4.0, cy), (ax - 5.0, cy + 9.0), 3.5, 0x6a6a6a);
                continue;
            }
            Btn::LibSearch => {
                r.fill_rrect(rc.x, rc.y, rc.w, rc.h, rc.h / 2.0, BG_BTN);
                let (gx, gy) = (rc.x + 30.0, cy - 3.0);
                r.ring(gx, gy, 8.0, 3.0, 0xffffff);
                r.thick_line((gx + 6.0, gy + 6.0), (gx + 13.0, gy + 13.0), 3.5, 0xffffff);
                r.text("Suche", 21.0, rc.x + 54.0, cy + 8.0, 0xffffff, 0, rc.w - 60.0);
                continue;
            }
            _ => {}
        }
        let bg = match b {
            // Hauptaktion einer Seite blau, Entfernen rot, sonst grau
            Btn::Ok | Btn::SyncStart | Btn::UpdateStation | Btn::PhonePair => BG_ACCENT,
            Btn::PhoneRemove => 0x3a1d1b,
            Btn::Reboot if m.confirm_reboot => BG_WARN,
            Btn::Shift if m.shift => 0x4a4a4a,
            Btn::Net(i) if m.nets.as_ref().and_then(|n| n.get(i)).is_some_and(|n| n.ssid == info.ssid) => 0x1d3557,
            _ => BG_BTN,
        };
        // Kopfzeile: Pillen wie Zurück/Suche; sonst überall derselbe Radius
        let radius = if rc.y < TOP - 10.0 { rc.h / 2.0 } else if matches!(b, Btn::Key(_) | Btn::Shift | Btn::Symbols | Btn::Backspace | Btn::Space) { 10.0 } else { 16.0 };
        r.fill_rrect(rc.x, rc.y, rc.w, rc.h, radius, bg);
        let size = if matches!(b, Btn::Key(_)) { 26.0 } else { 22.0 };
        let base = rc.y + rc.h / 2.0 + size * 0.36;
        match b {
            Btn::Net(i) => {
                let n = &m.nets.as_ref().unwrap()[i];
                r.text(&n.ssid, 22.0, rc.x + 18.0, base, 0xffffff, 0, rc.w - 200.0);
                let side = format!("{}{} %", if n.secure { "gesichert · " } else { "" }, n.signal);
                r.text(&side, 18.0, rc.x + rc.w - 18.0, base, GRAY, 2, 180.0);
            }
            Btn::Backspace => {
                // Pfeil nach links mit Kasten
                let (cx, cy) = (rc.x + rc.w / 2.0, rc.y + rc.h / 2.0);
                r.fill_tri([(cx - 22.0, cy), (cx - 8.0, cy - 12.0), (cx - 8.0, cy + 12.0)], 0xffffff);
                r.fill_rrect(cx - 8.0, cy - 12.0, 30.0, 24.0, 4.0, 0xffffff);
            }
            _ => {
                let t = label(m, b);
                r.text(&t, size, rc.x + rc.w / 2.0, base, 0xffffff, 1, rc.w - 12.0);
            }
        }
    }

    if !m.msg.is_empty() && !matches!(m.page, Page::Keyboard(_)) {
        r.text(&m.msg, 20.0, M, h - M - 6.0, 0xffd166, 0, w - 2.0 * M);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neue_knoepfe() {
        let now = Instant::now();
        // Playlist-Zeile: links öffnen, rechts direkt abspielen; Lieblingssongs (ohne URI) ohne Play-Knopf
        let mut m = Menu::library(now);
        m.lib.apply(&serde_json::json!({"kind": "playlists", "items": [
            {"name": "Lieblingssongs", "sub": "", "uri": "", "id": "liked", "kind": "playlist"},
            {"name": "Chill", "sub": "", "uri": "spotify:playlist:1", "id": "1", "kind": "playlist"}], "error": ""}));
        let ids: Vec<Btn> = buttons(&m, 800, 480).into_iter().map(|(_, b)| b).collect();
        assert!(!ids.contains(&Btn::RowPlay(0)) && ids.contains(&Btn::RowPlay(1)));
        assert_eq!(press(&mut m, Btn::RowPlay(1)), Action::LibPlay("spotify:playlist:1".into()));
        assert_eq!(m.lib.view, LibView::Playlists, "Play öffnet die Playlist nicht");
        // Board-Licht umschalten (global: am Ende zurückstellen)
        let mut main = Menu::new(now);
        let before = leds_off();
        assert_eq!(press(&mut main, Btn::BoardLight), Action::SaveLed);
        assert_eq!(leds_off(), !before);
        press(&mut main, Btn::BoardLight);
        assert_eq!(leds_off(), before);
        // Zurück-Wischen trifft den Zurück-Knopf bzw. auf der Übersicht Schließen
        let p = back_point(&m, 800, 480).unwrap();
        assert_eq!(m.tap(800, 480, p.x, p.y, "", now), Action::Close);
        let p = back_point(&main, 800, 480).unwrap();
        assert_eq!(main.tap(800, 480, p.x, p.y, "", now), Action::Close);
        main.page = Page::Sync;
        let p = back_point(&main, 800, 480).unwrap();
        main.tap(800, 480, p.x, p.y, "", now);
        assert_eq!(main.page, Page::Main);
    }

    /// Vorschaubilder aller Menü-Seiten nach $PI_PREVIEW_DIR (sonst nur: zeichnet ohne Absturz)
    #[test]
    fn menu_vorschau() {
        let now = Instant::now();
        let thumbs = Thumbs::new();
        let lines: Vec<(String, String)> = [("Station", "0.6.27"), ("Raum", "Zimmer"), ("WLAN", "FRITZ!Box 7590"), ("IP", "192.168.178.40"), ("Board", "0.6.3 · verbunden"), ("Server", "verbunden")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let info = Info { thumbs: &thumbs, lines: &lines, job: &[], ssid: "FRITZ!Box 7590", playing: "" };
        let item = |n: &str, s: &str, kind: &str, id: &str| LibItem { name: n.into(), sub: s.into(), uri: format!("spotify:{kind}:{id}"), id: id.into(), kind: kind.into(), cover: String::new() };
        let mut pages: Vec<(&str, Menu)> = vec![("main", Menu::new(now))];
        let mut wifi = Menu::new(now);
        wifi.page = Page::Wifi;
        wifi.nets = Some(vec![Net { ssid: "FRITZ!Box 7590".into(), signal: 82, secure: true }, Net { ssid: "Simons iPhone".into(), signal: 54, secure: true }]);
        pages.push(("wifi", wifi));
        let mut lib = Menu::library(now);
        lib.lib.loading = false;
        lib.lib.set_items((0..6).map(|i| item(&format!("Playlist {i}"), "32 Lieder", "playlist", &i.to_string())).collect());
        pages.push(("playlists", lib.clone()));
        lib.lib.view = LibView::Tracks(item("Chill", "", "playlist", "1"));
        lib.lib.set_items((0..6).map(|i| item(&format!("Lied {i}"), "Band", "track", &i.to_string())).collect());
        pages.push(("tracks", lib));
        pages.push(("task", Menu::task(now)));
        let mut sync = Menu::new(now);
        sync.page = Page::Sync;
        pages.push(("sync", sync));
        let mut upd = Menu::new(now);
        upd.page = Page::Update;
        pages.push(("update", upd));
        let mut smart = Menu::new(now);
        smart.page = Page::Smart;
        pages.push(("smart", smart));
        let mut r = Renderer::new(800, 480);
        for (name, m) in &pages {
            r.key.clear();
            assert!(draw(&mut r, m, &info));
            if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
                crate::screen::tests::dump(&r, &format!("{dir}/menu-{name}.ppm"));
            }
        }
    }

    fn center(m: &Menu, b: Btn) -> (f32, f32) {
        let (r, _) = buttons(m, 800, 480).into_iter().find(|(_, x)| *x == b).expect("Knopf fehlt");
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    fn press(m: &mut Menu, b: Btn) -> Action {
        let (x, y) = center(m, b);
        m.tap(800, 480, x, y, "simon", Instant::now())
    }

    #[test]
    fn ecke_links_unten() {
        assert!(in_corner(480, 20.0, 460.0));
        assert!(!in_corner(480, 400.0, 460.0));
        assert!(!in_corner(480, 20.0, 100.0));
        assert_eq!(volume_corner(800, 480, 780.0, 20.0), Some(1));
        assert_eq!(volume_corner(800, 480, 780.0, 460.0), Some(-1));
        assert_eq!(volume_corner(800, 480, 780.0, 240.0), None);
        assert_eq!(volume_corner(800, 480, 20.0, 20.0), None);
        assert_eq!(volume_corner(800, 480, 20.0, 460.0), None, "links unten bleibt das Menü");
    }

    #[test]
    fn playlists_lieder_suche() {
        use serde_json::json;
        let mut m = Menu::library(Instant::now());
        assert!(m.lib.loading);
        // ohne Antwort passt eine Liste fremder Art nicht
        m.lib.apply(&json!({"kind": "tracks", "id": "x", "items": [], "error": ""}));
        assert!(m.lib.loading);
        let pl: Vec<_> = (0..12).map(|i| json!({"name": format!("Liste {i}"), "sub": "3 Titel", "uri": format!("spotify:playlist:{i}"), "id": format!("{i}"), "kind": "playlist"})).collect();
        m.lib.apply(&json!({"kind": "playlists", "items": pl, "error": ""}));
        assert!(!m.lib.loading && m.lib.items.len() == 12 && m.lib.root.len() == 12);
        // scrollen: Finger nach oben schiebt die Liste hoch, nicht über das Ende hinaus
        m.scroll(-200.0, 480, Instant::now());
        assert_eq!(m.lib.scroll, 200.0);
        m.scroll_end();
        m.scroll(-5000.0, 480, Instant::now());
        assert_eq!(m.lib.scroll, 12.0 * ROW - (480.0 - TOP - 12.0), "nur bis zum Ende");
        m.scroll_end();
        m.scroll(5000.0, 480, Instant::now());
        assert_eq!(m.lib.scroll, 0.0);
        m.scroll_end();
        // eine Playlist öffnen: Anfrage nach ihren Liedern
        let act = press(&mut m, Btn::LibItem(1));
        assert_eq!(act, Action::LibRequest { action: "tracks".into(), id: "1".into(), q: String::new() });
        assert!(m.lib.loading && m.lib.items.is_empty());
        let tr = json!([{"name": "Lied A", "sub": "Band", "uri": "spotify:track:a", "id": "a", "kind": "track"}]);
        m.lib.apply(&json!({"kind": "tracks", "id": "1", "items": tr, "error": ""}));
        assert_eq!(press(&mut m, Btn::LibItem(0)), Action::LibPlay("spotify:track:a".into()));
        assert_eq!(press(&mut m, Btn::LibPlayAll), Action::LibPlay("spotify:playlist:1".into()));
        // Fehler vom Server wird angezeigt, Liste bleibt leer
        m.lib.apply(&json!({"kind": "tracks", "id": "1", "items": [], "error": "Spotify HTTP 403"}));
        assert_eq!(m.lib.error, "Spotify HTTP 403");
        // zurück: wieder die gemerkten Playlists ohne neue Anfrage
        assert_eq!(press(&mut m, Btn::Back), Action::None);
        assert_eq!(m.lib.view, LibView::Playlists);
        assert_eq!(m.lib.items.len(), 12);
        assert!(m.lib.error.is_empty() && !m.lib.loading);
        // Suche: Tastatur, Eingabe, Anfrage
        press(&mut m, Btn::LibSearch);
        assert_eq!(m.page, Page::Keyboard(Purpose::Search));
        for c in "abba".chars() {
            press(&mut m, Btn::Key(c));
        }
        let act = press(&mut m, Btn::Ok);
        assert_eq!(act, Action::LibRequest { action: "search".into(), id: String::new(), q: "abba".into() });
        assert_eq!((m.page.clone(), m.lib.view.clone()), (Page::Library, LibView::Search));
        // Treffer: ein Lied spielt direkt, eine Playlist öffnet sich
        let hits = json!([{"name": "Playlist X", "sub": "", "uri": "spotify:playlist:x", "id": "x", "kind": "playlist"}, {"name": "Song", "sub": "ABBA", "uri": "spotify:track:s", "id": "s", "kind": "track"}]);
        m.lib.apply(&json!({"kind": "search", "items": hits, "error": ""}));
        assert_eq!(press(&mut m, Btn::LibItem(1)), Action::LibPlay("spotify:track:s".into()));
        // Playlists ganz oben: Zurück schließt
        let mut m2 = Menu::library(Instant::now());
        assert_eq!(press(&mut m2, Btn::Back), Action::Close);
        // Kopfzeile: Antippen dort löst keinen Eintrag aus
        let mut m3 = Menu::library(Instant::now());
        m3.lib.apply(&json!({"kind": "playlists", "items": [{"name": "A", "sub": "", "uri": "u", "id": "a", "kind": "playlist"}], "error": ""}));
        m3.scroll(-30.0, 480, Instant::now());
        assert_eq!(m3.tap(800, 480, 400.0, 20.0, "simon", Instant::now()), Action::None);
    }

    #[test]
    fn laufende_playlist_markiert() {
        let pl = |id: &str, uri: &str| LibItem { name: id.into(), sub: String::new(), uri: uri.into(), id: id.into(), kind: "playlist".into(), cover: String::new() };
        let (a, liked) = (pl("a", "spotify:playlist:a"), pl("liked", ""));
        assert!(is_playing(&a, "spotify:playlist:a"));
        assert!(!is_playing(&a, "spotify:playlist:b") && !is_playing(&a, ""));
        assert!(is_playing(&liked, "spotify:user:simon:collection"));
        assert!(!is_playing(&liked, "spotify:playlist:a"));
        // gezeichnet: grüner Rand nur in der Zeile der laufenden Playlist
        let mut m = Menu::library(Instant::now());
        m.lib.set_items(vec![liked, a, pl("c", "spotify:playlist:c")]);
        let (thumbs, lines) = (Thumbs::new(), Vec::new());
        let mut r = Renderer::new(800, 480);
        draw(&mut r, &m, &Info { thumbs: &thumbs, lines: &lines, job: &[], ssid: "", playing: "spotify:playlist:a" });
        let rows: Vec<Rect> = buttons(&m, 800, 480).into_iter().filter(|(_, b)| matches!(b, Btn::LibItem(_))).map(|(r, _)| r).collect();
        let green = |rc: &Rect| (rc.x as usize..(rc.x + rc.w) as usize).any(|x| r.buf[(rc.y as usize - 1) * 800 + x] == SPOTIFY_GREEN);
        assert!(!green(&rows[0]) && green(&rows[1]) && !green(&rows[2]));
    }

    #[test]
    fn geraete_stern_prozent_ordnen() {
        let now = Instant::now();
        let item = |name: &str, id: &str, kind: &str, sub: &str| LibItem { name: name.into(), sub: sub.into(), uri: String::new(), id: id.into(), kind: kind.into(), cover: String::new() };
        // Einstellungen > Smart Home > Geräte & Favoriten
        let mut m = Menu::new(now);
        assert_eq!(press(&mut m, Btn::Smart), Action::None);
        assert_eq!(m.page, Page::Smart);
        assert_eq!(press(&mut m, Btn::SmartDevices), Action::SmartList);
        assert_eq!((m.page.clone(), m.lib.view.clone()), (Page::Library, LibView::Devices));
        m.lib.set_devices(vec![item("Bett", "light.bett", "dim", "An · 40 %"), item("PC", "switch.pc", "device", "Aus")], "", true);
        assert_eq!(press(&mut m, Btn::LibItem(0)), Action::HomeToggle("light.bett".into()));
        assert_eq!(press(&mut m, Btn::Star(1)), Action::FavToggle("switch.pc".into()));
        // langes Drücken: nur wo es Prozent gibt
        let (x, y) = center(&m, Btn::LibItem(1));
        assert!(!m.hold(800, 480, x, y, now));
        let (x, y) = center(&m, Btn::LibItem(0));
        assert!(m.hold(800, 480, x, y, now));
        assert_eq!((m.page.clone(), m.pct.value), (Page::Percent, 40));
        assert_eq!(press(&mut m, Btn::PctStep(10)), Action::HomeSet { id: "light.bett".into(), value: 50 });
        assert_eq!(press(&mut m, Btn::Pct(100)), Action::HomeSet { id: "light.bett".into(), value: 100 });
        assert_eq!(press(&mut m, Btn::Back), Action::None);
        assert_eq!(m.page, Page::Library);
        // suchen filtert die Liste
        press(&mut m, Btn::LibSearch);
        for c in "pc".chars() {
            press(&mut m, Btn::Key(c));
        }
        press(&mut m, Btn::Ok);
        assert_eq!(m.lib.items.len(), 1);
        assert_eq!(m.lib.items[0].id, "switch.pc");
        // Zurück führt auf die Smart-Home-Seite der Einstellungen, von dort zur Übersicht
        assert_eq!(press(&mut m, Btn::Back), Action::None);
        assert_eq!(m.page, Page::Smart);
        assert_eq!(press(&mut m, Btn::Back), Action::None);
        assert_eq!(m.page, Page::Main);
        // ordnen
        let mut o = Menu::new(now);
        press(&mut o, Btn::Smart);
        assert_eq!(press(&mut o, Btn::SmartOrder), Action::SmartList);
        assert_eq!(o.lib.view, LibView::Order);
        o.lib.set_devices(vec![item("A", "light.a", "dim", ""), item("B", "light.b", "dim", "")], "", true);
        assert_eq!(press(&mut o, Btn::Up(1)), Action::FavMove(1, -1));
        assert_eq!(press(&mut o, Btn::Down(0)), Action::FavMove(0, 1));
        assert_eq!(press(&mut o, Btn::Del(0)), Action::FavDel(0));
        assert_eq!(press(&mut o, Btn::LibItem(0)), Action::None, "beim Ordnen wird nichts geschaltet");
        // Prozent direkt von der Kachel: Zurück schließt
        let mut p = Menu::percent("cover.a".into(), "Rollladen".into(), 20, now);
        assert_eq!(press(&mut p, Btn::Back), Action::Close);
    }

    #[test]
    fn fotorahmen_schalten() {
        let mut m = Menu::new(Instant::now());
        FRAME.store(false, Ordering::Relaxed);
        assert_eq!(press(&mut m, Btn::Frame), Action::SaveFrame);
        assert!(frame_on());
        assert_eq!(press(&mut m, Btn::Frame), Action::SaveFrame);
        assert!(!frame_on());
    }

    #[test]
    fn display_drehen() {
        let mut m = Menu::new(Instant::now());
        assert_eq!(press(&mut m, Btn::Flip), Action::SaveFlip);
        assert!(flipped());
        assert_eq!(press(&mut m, Btn::Flip), Action::SaveFlip);
        assert!(!flipped());
    }

    #[test]
    fn helligkeit_stellen() {
        let mut m = Menu::new(Instant::now());
        BRIGHT.store(100, Ordering::Relaxed);
        SYNC.store(SYNC_DEFAULT, Ordering::Relaxed);
        press(&mut m, Btn::Sync);
        assert_eq!(m.page, Page::Sync);
        assert_eq!(press(&mut m, Btn::SyncStart), Action::SyncMeasure);
        assert_eq!(press(&mut m, Btn::SyncStep(100)), Action::SaveSync);
        assert_eq!(sync_ms(), SYNC_DEFAULT - 100, "Text früher = weniger abziehen");
        press(&mut m, Btn::SyncStep(-100));
        assert_eq!(sync_ms(), SYNC_DEFAULT);
        press(&mut m, Btn::Back);
        assert_eq!(press(&mut m, Btn::Bright), Action::None);
        assert_eq!(m.page, Page::Brightness);
        assert_eq!(press(&mut m, Btn::BrightDown), Action::SaveBrightness);
        assert_eq!(bright(), 90);
        for _ in 0..20 {
            press(&mut m, Btn::BrightDown);
        }
        assert_eq!(bright(), 10, "nie ganz dunkel");
        press(&mut m, Btn::BrightUp);
        assert_eq!(bright(), 20);
        press(&mut m, Btn::Back);
        assert_eq!(m.page, Page::Main);
        BRIGHT.store(100, Ordering::Relaxed);
    }

    #[test]
    fn wlan_mit_passwort() {
        let mut m = Menu::new(Instant::now());
        assert_eq!(press(&mut m, Btn::Wifi), Action::Scan);
        assert_eq!(m.page, Page::Wifi);
        m.nets = Some(vec![Net { ssid: "Zuhause".into(), signal: 80, secure: true }, Net { ssid: "Offen".into(), signal: 40, secure: false }]);
        press(&mut m, Btn::Net(0));
        assert_eq!(m.page, Page::Keyboard(Purpose::WifiPass("Zuhause".into())));
        press(&mut m, Btn::Shift);
        press(&mut m, Btn::Key('A'));
        press(&mut m, Btn::Key('b'));
        press(&mut m, Btn::Symbols);
        press(&mut m, Btn::Key('!'));
        press(&mut m, Btn::Key('1'));
        press(&mut m, Btn::Backspace);
        assert_eq!(m.text, "Ab!");
        assert_eq!(press(&mut m, Btn::Ok), Action::Connect { ssid: "Zuhause".into(), pass: "Ab!".into() });
        assert_eq!(m.page, Page::Wifi);
        // offenes WLAN: sofort verbinden
        assert_eq!(press(&mut m, Btn::Net(1)), Action::Connect { ssid: "Offen".into(), pass: String::new() });
    }

    #[test]
    fn raum_und_neustart() {
        let mut m = Menu::new(Instant::now());
        press(&mut m, Btn::Room);
        assert_eq!(m.text, "simon", "Tastatur mit aktuellem Raum");
        press(&mut m, Btn::Key('2'));
        assert_eq!(press(&mut m, Btn::Ok), Action::SetRoom("simon2".into()));
        assert_eq!(press(&mut m, Btn::Reboot), Action::None, "erst nachfragen");
        assert!(m.confirm_reboot);
        assert_eq!(press(&mut m, Btn::Reboot), Action::Reboot);
        assert_eq!(press(&mut m, Btn::Close), Action::Close);
    }

    #[test]
    fn tastatur_passt_aufs_display() {
        let mut m = Menu::new(Instant::now());
        m.page = Page::Keyboard(Purpose::Room);
        for (w, h) in [(800, 480), (1024, 600), (720, 720)] {
            for (r, b) in buttons(&m, w, h) {
                assert!(r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= w as f32 + 0.5 && r.y + r.h <= h as f32 + 0.5, "{b:?} ragt raus ({w}×{h})");
            }
        }
        assert_eq!(key_char('ß', true), 'ß');
        assert_eq!(key_char('ü', true), 'Ü');
    }

    #[test]
    fn handy_seite() {
        let mut m = Menu::new(Instant::now());
        assert_eq!(press(&mut m, Btn::Phone), Action::None);
        assert_eq!(m.page, Page::Phone);
        // ohne gekoppeltes Handy nur Koppeln (der Zustand ist global, darum nur lesen, was gerade gilt)
        if crate::phone::state().saved.is_none() && crate::phone::state().pairing.is_none() {
            let ids: Vec<Btn> = buttons(&m, 800, 480).into_iter().map(|(_, b)| b).collect();
            assert!(ids.contains(&Btn::PhonePair));
            assert!(!ids.contains(&Btn::PhoneHere));
            assert_eq!(press(&mut m, Btn::PhonePair), Action::PhonePair);
        }
        press(&mut m, Btn::Back);
        assert_eq!(m.page, Page::Main);
        // elf Kacheln und Schließen passen aufs Display, über den Infos unten und ohne Überlappung
        let main = buttons(&m, 800, 480);
        assert_eq!(main.len(), 12);
        let corner = main.iter().find(|(r, _)| r.contains(40.0, 440.0) || r.contains(100.0, 400.0)).map(|(_, b)| *b);
        assert!(!matches!(corner, Some(Btn::BoardLight | Btn::Frame | Btn::Flip | Btn::Reboot)), "kein Schalter in der Menü-Ecke");
        assert!(main.iter().all(|(r, _)| r.y + r.h <= 480.0 - FOOTER && r.x + r.w <= 800.0));
        for (i, (a, _)) in main.iter().enumerate() {
            for (b, _) in &main[i + 1..] {
                assert!(a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y, "Knöpfe überlappen");
            }
        }
    }

    #[test]
    fn zeichnet() {
        let mut r = Renderer::new(800, 480);
        let mut m = Menu::new(Instant::now());
        let lines = vec![("Station".to_string(), "0.5.0".to_string())];
        let info = Info { thumbs: &Thumbs::new(), lines: &lines, job: &[], ssid: "", playing: "" };
        assert!(draw(&mut r, &m, &info));
        assert!(!draw(&mut r, &m, &info), "ohne Änderung nicht neu zeichnen");
        m.page = Page::Keyboard(Purpose::Room);
        assert!(draw(&mut r, &m, &info));
        assert!(r.buf.iter().any(|p| *p != 0));
    }

    /// Nach dem Schließen keine Menü-Reste um die Uhr (die Uhr löscht sonst nur die Mitte)
    #[test]
    fn schliessen_ohne_reste() {
        let mut r = Renderer::new(800, 480);
        let m = Menu::new(Instant::now());
        let lines = vec![("Station".to_string(), "0.6.1".to_string()), ("Raum".to_string(), "simon".to_string())];
        draw(&mut r, &m, &Info { thumbs: &Thumbs::new(), lines: &lines, job: &[], ssid: "", playing: "" });
        r.set_clock("19:32", "", 255);
        let mut clean = Renderer::new(800, 480);
        clean.set_clock("19:32", "", 255);
        assert!(r.buf == clean.buf, "Bild nach dem Menü wie ohne Menü");
    }
}

#[cfg(test)]
mod bilder {
    use super::*;
    /// Nur von Hand: MENU_PPM=/tmp/x cargo test bilder -- --ignored
    #[test]
    #[ignore]
    fn bilder_schreiben() {
        let dir = std::env::var("MENU_PPM").unwrap();
        let lines: Vec<(String, String)> = [("Station", "0.6.0"), ("Raum", "simon"), ("WLAN", "FRITZ!Box WLAN 7170 (72 %)"), ("IP", "192.168.178.53"), ("Board", "am USB"), ("Server", "verbunden"), ("ida-connect", "läuft"), ("Laufzeit", "2 h 14 min · 48 °C")]
            .iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let job = vec!["Lade ida-board-full.bin …".to_string(), "1830 KB geladen".to_string(), "Schreibe …".to_string()];
        let nets = vec![Net { ssid: "FRITZ!Box WLAN 7170".into(), signal: 72, secure: true }, Net { ssid: "PP-DSL".into(), signal: 55, secure: true }, Net { ssid: "Gast".into(), signal: 30, secure: false }];
        let mut pages: Vec<(&str, Menu)> = Vec::new();
        let mut m = Menu::new(Instant::now());
        m.msg = "Raum ist jetzt „simon“".into();
        pages.push(("main", m.clone()));
        m.msg.clear();
        m.page = Page::Wifi; m.nets = Some(nets);
        pages.push(("wifi", m.clone()));
        m.page = Page::Keyboard(Purpose::WifiPass("PP-DSL".into())); m.text = "Geheim12".into();
        pages.push(("kbd", m.clone()));
        m.symbols = true;
        pages.push(("sym", m.clone()));
        m.symbols = false; m.page = Page::Update; m.msg = "Flashe fw-v0.6.0 …".into();
        pages.push(("update", m.clone()));
        m.msg.clear();
        m.page = Page::Smart;
        pages.push(("smart", m.clone()));
        m.page = Page::Phone;
        let mut shots: Vec<(String, Menu)> = pages.into_iter().map(|(n, m)| (n.to_string(), m)).collect();
        let phone_pages = [("handy-leer", None, None), ("handy-koppeln", None, Some(Instant::now() + Duration::from_secs(97))), ("handy-da", Some(true), None), ("handy-weg", Some(false), None)];
        for (name, present, pairing) in phone_pages {
            {
                let mut st = crate::phone::STATE.lock().unwrap();
                *st = crate::phone::Status::default();
                st.pairing = pairing;
                if present.is_some() {
                    st.saved = Some(crate::phone::Saved { mac: "AA:BB:CC:DD:EE:FF".into(), name: "Nothing Phone (3a)".into(), limit: Some(-6) });
                    st.present = present;
                    st.answers = present == Some(true);
                    st.rssi = Some(-3);
                }
            }
            let mut r = Renderer::new(800, 480);
            draw(&mut r, &m, &Info { thumbs: &Thumbs::new(), lines: &lines, job: &job, ssid: "", playing: "" });
            let mut out = format!("P6 800 480 255\n").into_bytes();
            for p in &r.buf { out.extend([(p >> 16) as u8, (p >> 8) as u8, *p as u8]); }
            std::fs::write(format!("{dir}/{name}.ppm"), out).unwrap();
        }
        *crate::phone::STATE.lock().unwrap() = crate::phone::Status::default();
        for (name, m) in shots.drain(..) {
            let mut r = Renderer::new(800, 480);
            draw(&mut r, &m, &Info { thumbs: &Thumbs::new(), lines: &lines, job: &job, ssid: "FRITZ!Box WLAN 7170", playing: "" });
            let mut out = format!("P6 800 480 255\n").into_bytes();
            for p in &r.buf { out.extend([(p >> 16) as u8, (p >> 8) as u8, *p as u8]); }
            std::fs::write(format!("{dir}/{name}.ppm"), out).unwrap();
        }
    }
}
