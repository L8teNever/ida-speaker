//! pi-station: Verwaltungsseite (Port 8081, ohne PIN) und Display (direkt in den Framebuffer, ohne Browser).
//! Status, WLAN (mit Wächter), ida-connect koppeln, Board lesen/einstellen/flashen/automatisch einrichten,
//! Display mit dem echten Zustand des LED-Rings (kommt ab Firmware 0.5 per USB vom Board).

mod board;
mod cal;
mod card;
mod gateway;
mod lyrics;
mod menu;
mod pages;
mod phone;
mod photos;
mod screen;
mod smart;
mod sys;
mod tasks;
mod touch;
mod usb;
mod weather;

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
    /// Was Spotify im Raum spielt (vom Server, Nachricht `media`)
    media: Option<Media>,
    /// Songtext zum aktuellen Lied (wird nachgeladen)
    lyrics: lyrics::Lookup,
    /// Songtext-Abgleich: wann der Messton losging (mit Vorrat im Server) und wann das Board ihn hörte
    sync_sent: Option<(Instant, u64)>,
    sync_heard: Option<Instant>,
    /// Fotorahmen
    photos: photos::Photos,
    /// Antwort-Karte: Frage und Antwort des laufenden Gesprächs
    card: card::Card,
    /// Wetter für Uhr-mit-Wetter und Wetter-Seite
    weather: weather::Weather,
    /// Smart-Home-Geräte und Favoriten
    smart: smart::Smart,
    /// Wochenübersicht aus dem Kalender
    cal: cal::Cal,
    /// Aufgaben von heute (IDA Tasks)
    tasks: tasks::Tasks,
    /// Cover zum aktuellen Lied (wird nachgeladen)
    cover: Option<Arc<screen::Cover>>,
    /// Vorschaubilder für Playlists und Lieder in den Listen
    thumbs: Arc<menu::Thumbs>,
    /// Nachts: Display an bis (nach Antippen)
    touch_until: Option<Instant>,
    /// Display an bis (von IDA: „zeig das bis …“), Unix-Zeit in Sekunden
    ai_until: Option<u64>,
    /// Wecker: Nacht dauert bis dahin (Unix-Zeit, 0 = normal), damit das Display bis zum Aufstehen dunkel bleibt
    wake_until: u64,
    /// Display aus (Routine „Display aus“), bis jemand antippt, das Handy kommt oder IDA etwas zeigt
    screen_off: bool,
    /// IDA will eine bestimmte Seite zeigen (`display.page`), wartet auf das nächste Bild
    page_req: Option<String>,
    /// Einstellungsmenü am Display (offen = Some)
    menu: Option<menu::Menu>,
    /// letzter Status (wie auf der Verwaltungsseite), für das Menü
    status: Value,
    /// Seiten am Display (Uhr, Timer, Spotify) und Wischen dazwischen
    pager: pages::Pager,
    /// Lautstärke des Raums 0..100 (mitgelesen vom Server: `welcome`, `volume`)
    volume: Option<u32>,
    /// zuletzt geändert (Anzeige oben, solange es frisch ist)
    volume_at: Option<Instant>,
}

/// Spotify im Raum, wie der Server es meldet
#[derive(Clone, Debug)]
struct Media {
    running: bool,
    playing: bool,
    track: String,
    artist: String,
    cover: String,
    /// woraus gerade gespielt wird (Playlist-URI), für die Markierung in der Playlist-Liste
    context: String,
    duration_ms: u64,
    position_ms: u64,
    /// so viel Ton liegt noch im Server vor dem Board
    lag_ms: u64,
    /// wann `position_ms` galt (danach läuft die Zeit weiter, solange es spielt)
    at: Instant,
    /// letzte Änderung (pausiert bleibt der Screen noch eine Weile)
    changed: Instant,
}

impl Media {
    fn position(&self, now: Instant) -> u64 {
        let p = if self.playing { self.position_ms + now.saturating_duration_since(self.at).as_millis() as u64 } else { self.position_ms };
        if self.duration_ms > 0 { p.min(self.duration_ms) } else { p }
    }

    /// Stelle, die man gerade hört (für den Songtext): der Ton kommt später aus dem Lautsprecher, als Spotify zählt
    fn heard(&self, now: Instant, sync_ms: i32) -> u64 {
        let p = self.position(now);
        if !self.playing {
            return p;
        }
        (p as i64 - self.lag_ms as i64 - sync_ms as i64).max(0) as u64
    }
}

/// Nachts (22–7 Uhr) ist das Display aus
const NIGHT_FROM: u32 = 22;
const NIGHT_TO: u32 = 7;
/// So lange bleibt es nachts nach dem Antippen an
const TOUCH_ON: Duration = Duration::from_secs(5 * 60);
/// Pausiert bleibt der Spotify-Screen noch so lange stehen
const MEDIA_PAUSED_KEEP: Duration = Duration::from_secs(10 * 60);
/// Lautstärke-Anzeige oben: so lange nach der letzten Änderung sichtbar, Ein- und Ausblenden in ms
const VOLUME_SHOW: Duration = Duration::from_millis(2000);
const VOLUME_FADE_IN: f32 = 160.0;
const VOLUME_FADE_OUT: f32 = 300.0;

/// Deckkraft der Lautstärke-Anzeige `since` nach der letzten Änderung (0 = weg)
fn volume_alpha(since: Duration) -> f32 {
    let ms = since.as_secs_f32() * 1000.0;
    let end = VOLUME_SHOW.as_secs_f32() * 1000.0;
    if ms >= end {
        0.0
    } else if ms < VOLUME_FADE_IN {
        ms / VOLUME_FADE_IN
    } else if ms > end - VOLUME_FADE_OUT {
        (end - ms) / VOLUME_FADE_OUT
    } else {
        1.0
    }
}

/// Lautstärke-Anzeige (wieder) zeigen: ist sie schon zu sehen, nur die Zeit verlängern, ohne neu hereinzugleiten
/// (beim Ausblenden geht es von der aktuellen Deckkraft aus weich wieder hoch)
fn show_volume(at: Option<Instant>, now: Instant) -> Instant {
    let a = at.map(|t| volume_alpha(now.saturating_duration_since(t))).unwrap_or(0.0);
    now.checked_sub(Duration::from_secs_f32(a * VOLUME_FADE_IN / 1000.0)).unwrap_or(now)
}

fn is_night(hour: u32) -> bool {
    hour >= NIGHT_FROM || hour < NIGHT_TO
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Soll das Display gerade leuchten? Tagsüber immer; nachts nur nach Antippen, auf Wunsch von IDA oder wenn es klingelt.
/// `off` (Routine „Display aus“): dunkel, außer es klingelt oder jemand hat danach angetippt.
fn screen_on(night: bool, ringing: bool, off: bool, touch_until: Option<Instant>, ai_until: Option<u64>, now: Instant, unix: u64) -> bool {
    ringing || touch_until.is_some_and(|t| t > now) || (!off && (!night || ai_until.is_some_and(|t| t > unix)))
}

/// Was das Display gerade tut: aus, Begrüßung/Abschied oder normaler Inhalt
#[derive(Clone, Copy, PartialEq, Debug)]
enum DisplayPhase {
    Off,
    Greet(screen::Greet, f32),
    Normal,
}

/// Übergang zwischen aus und an: beim Einschalten kurzes „Hallo“, beim Ausschalten erst „Auf Wiedersehen“
/// und erst danach dunkel. Bei Dringendem (Klingeln, Gespräch) entfällt das „Hallo“.
fn step_greet(lit: &mut bool, greet: &mut Option<(screen::Greet, Instant)>, on: bool, urgent: bool, now: Instant) -> DisplayPhase {
    if on {
        if urgent {
            *greet = None;
            *lit = true;
            return DisplayPhase::Normal;
        }
        if !*lit {
            *lit = true;
            *greet = Some((screen::Greet::Hello, now));
        } else if matches!(*greet, Some((screen::Greet::Bye, _))) {
            *greet = None;
        }
        if let Some((screen::Greet::Hello, since)) = *greet {
            let p = now.saturating_duration_since(since).as_secs_f32() / screen::Greet::Hello.duration().as_secs_f32();
            if p < 1.0 {
                return DisplayPhase::Greet(screen::Greet::Hello, p);
            }
            *greet = None;
        }
        return DisplayPhase::Normal;
    }
    if *lit {
        if !matches!(*greet, Some((screen::Greet::Bye, _))) {
            *greet = Some((screen::Greet::Bye, now));
        }
        if let Some((screen::Greet::Bye, since)) = *greet {
            let p = now.saturating_duration_since(since).as_secs_f32() / screen::Greet::Bye.duration().as_secs_f32();
            if p < 1.0 {
                return DisplayPhase::Greet(screen::Greet::Bye, p);
            }
        }
        *greet = None;
        *lit = false;
    } else {
        *greet = None;
    }
    DisplayPhase::Off
}

/// Spotify-Screen zeigen? Solange es läuft, und pausiert noch ein paar Minuten.
fn media_shown(m: &Media, now: Instant) -> bool {
    m.running && !m.track.is_empty() && (m.playing || now.saturating_duration_since(m.changed) < MEDIA_PAUSED_KEEP)
}

/// Nachricht vom Server für die Station: `media` (Spotify) oder `display` (IDA: an bis …)
fn on_station_msg(app: &App, v: &Value) {
    let now = Instant::now();
    match v["type"].as_str() {
        Some("media") => {
            let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
            let m = Media {
                running: v["running"].as_bool().unwrap_or(false),
                playing: v["playing"].as_bool().unwrap_or(false),
                track: s("track"),
                artist: s("artist"),
                cover: s("cover"),
                context: s("context"),
                duration_ms: v["duration_ms"].as_u64().unwrap_or(0),
                position_ms: v["position_ms"].as_u64().unwrap_or(0),
                lag_ms: v["lag_ms"].as_u64().unwrap_or(200),
                at: now,
                changed: now,
            };
            let mut a = app.lock().unwrap();
            let new_cover = a.cover.as_ref().map(|c| c.url.as_str()) != Some(m.cover.as_str());
            if new_cover {
                a.cover = None;
                if m.cover.starts_with("https://") {
                    tokio::spawn(load_cover(app.clone(), m.cover.clone()));
                }
            }
            // Songtext: neues Lied (oder jetzt bekannte Dauer) → neu suchen
            let key = lyrics::key(&m.artist, &m.track, m.duration_ms);
            let have = match &a.lyrics {
                lyrics::Lookup::None => None,
                lyrics::Lookup::Loading(k) | lyrics::Lookup::Missing(k) => Some(k.clone()),
                lyrics::Lookup::Found(l) => Some(l.key.clone()),
            };
            if m.running && !m.track.is_empty() && have.as_deref() != Some(key.as_str()) {
                a.lyrics = lyrics::Lookup::Loading(key.clone());
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    rt.spawn(load_lyrics(app.clone(), key, m.artist.clone(), m.track.clone(), m.duration_ms));
                }
            }
            a.media = Some(m);
        }
        // Songtext-Abgleich: Messton läuft los (Server) bzw. wurde gehört (Board, vor `ago_ms`)
        Some("sync") => app.lock().unwrap().sync_sent = Some((now, v["queue_ms"].as_u64().unwrap_or(200))),
        Some("heard") => {
            let ago = Duration::from_millis(v["ago_ms"].as_u64().unwrap_or(0).min(1000));
            app.lock().unwrap().sync_heard = now.checked_sub(ago);
        }
        // Wecker gestellt: Nacht verlängert sich bis zur Weckzeit (0 = normal)
        Some("wake") => {
            let until = v["until"].as_u64().unwrap_or(0);
            app.lock().unwrap().wake_until = if until > unix_now() { until } else { 0 };
            tracing::info!("Nacht bis Wecker: {until}");
        }
        // Routine: Display aus (bis Antippen) oder wieder an
        Some("screen") => {
            let mut a = app.lock().unwrap();
            if v["on"].as_bool() == Some(true) {
                a.screen_off = false;
                a.touch_until = Some(now + TOUCH_ON); // nachts auch wecken
                tracing::info!("Display an (Routine)");
            } else {
                a.screen_off = true;
                a.touch_until = None;
                a.ai_until = None;
                tracing::info!("Display aus (Routine)");
            }
        }
        // Lautstärke: `volume` zeigt die Anzeige oben, `welcome` (beim Verbinden) merkt sich nur den Wert
        Some(t @ ("volume" | "welcome")) => {
            if t == "welcome" {
                phone::report(); // Server kennt nach dem Verbinden den Stand noch nicht
            }
            let val = if t == "volume" { v["value"].as_u64() } else { v["volume"].as_u64() };
            if let Some(val) = val {
                let mut a = app.lock().unwrap();
                let val = val.min(100) as u32;
                if t == "volume" {
                    a.volume_at = Some(show_volume(a.volume_at, now)); // kommt nur bei Änderung (Tasten, Ecken, IDA, Website)
                }
                a.volume = Some(val);
            }
        }
        // Antwort auf Playlists/Lieder/Suche: ins offene Playlist-Menü
        Some("library") => {
            let mut a = app.lock().unwrap();
            if let Some(m) = a.menu.as_mut().filter(|m| m.page == menu::Page::Library) {
                m.lib.apply(v);
                let urls = missing_thumbs(&mut a);
                if !urls.is_empty()
                    && let Ok(rt) = tokio::runtime::Handle::try_current()
                {
                    rt.spawn(load_thumbs(app.clone(), urls));
                }
            }
        }
        Some("calendar") => app.lock().unwrap().cal.apply(v, now),
        Some("tasks") => app.lock().unwrap().tasks.apply(v, now),
        Some("weather") => app.lock().unwrap().weather.apply(v, now),
        Some("photos" | "photo") => app.lock().unwrap().photos.apply(v, now),
        Some("talk" | "card") => app.lock().unwrap().card.apply(v, now),
        Some("home") => {
            let mut a = app.lock().unwrap();
            a.smart.apply(v);
            smart_menu(&mut a);
        }
        Some("display") => {
            let until = v["until"].as_u64().unwrap_or(0);
            let mut a = app.lock().unwrap();
            if let Some(page) = v["page"].as_str().filter(|p| !p.is_empty()) {
                // Seite zeigen (und nachts das Display kurz wecken); „wieder normal“ gibt es hier nicht
                if pages::PageId::from_name(page) == Some(pages::PageId::Tasks) {
                    a.tasks.stale(); // eben per Sprache geändert: gleich neu holen
                }
                a.page_req = Some(page.to_string());
                a.screen_off = false;
                a.card.dismiss(); // sonst verdeckt die Antwort-Karte die Seite
                a.touch_until = Some(now + Duration::from_secs(120));
                tracing::info!("Display: Seite {page} (IDA)");
            } else if until > unix_now() {
                a.ai_until = Some(until);
                a.screen_off = false;
                tracing::info!("Display: an bis {until} (IDA)");
            } else {
                // wieder normal: nachts aus, Antippen gilt nicht mehr
                a.ai_until = None;
                a.touch_until = None;
            }
        }
        _ => {}
    }
}

/// Songtext holen und, wenn noch dasselbe Lied läuft, merken
async fn load_lyrics(app: App, key: String, artist: String, track: String, duration_ms: u64) {
    let r = lyrics::fetch(&artist, &track, duration_ms).await;
    let mut a = app.lock().unwrap();
    if !matches!(&a.lyrics, lyrics::Lookup::Loading(k) if *k == key) {
        return; // inzwischen ein anderes Lied
    }
    a.lyrics = match r {
        Ok(Some(l)) => lyrics::Lookup::Found(l),
        Ok(None) => lyrics::Lookup::Missing(key),
        Err(e) => {
            tracing::info!("Songtext: {e}");
            lyrics::Lookup::Missing(key)
        }
    };
}

/// So viele Vorschaubilder bleiben höchstens im Speicher (je rund 40 KB)
const THUMBS_MAX: usize = 400;

/// Vorschaubilder der offenen Liste, die noch fehlen. Wird der Speicher voll, bleiben nur die der
/// offenen Liste und der gemerkten Playlists.
fn missing_thumbs(a: &mut Inner) -> Vec<String> {
    let Some(m) = a.menu.as_ref() else { return Vec::new() };
    if a.thumbs.len() > THUMBS_MAX {
        let keep: std::collections::HashSet<&str> = m.lib.items.iter().chain(&m.lib.root).map(|i| i.cover.as_str()).collect();
        Arc::make_mut(&mut a.thumbs).retain(|url, _| keep.contains(url.as_str()));
    }
    let mut seen = std::collections::HashSet::new();
    m.lib
        .items
        .iter()
        .map(|i| &i.cover)
        .filter(|u| u.starts_with("https://") && !a.thumbs.contains_key(*u) && seen.insert(*u))
        .cloned()
        .collect()
}

/// Vorschaubilder laden, vier gleichzeitig, in Reihenfolge der Liste
async fn load_thumbs(app: App, urls: Vec<String>) {
    use futures_util::StreamExt;
    let client = reqwest::Client::new();
    futures_util::stream::iter(urls)
        .map(|url| {
            let client = client.clone();
            async move { (fetch_cover(&client, &url, 104).await, url) }
        })
        .buffered(4)
        .for_each(|(got, url)| {
            match got {
                Ok(c) => {
                    Arc::make_mut(&mut app.lock().unwrap().thumbs).insert(url, Arc::new(c));
                }
                Err(e) => tracing::warn!("Vorschaubild {url}: {e}"),
            }
            std::future::ready(())
        })
        .await;
}

/// Bild holen und auf höchstens `max` Pixel dekodieren
async fn fetch_cover(client: &reqwest::Client, url: &str, max: usize) -> Result<screen::Cover, String> {
    let r = client.get(url).timeout(Duration::from_secs(15)).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status()));
    }
    let b = r.bytes().await.map_err(|e| e.to_string())?;
    if b.len() > 4 << 20 {
        return Err("Cover zu groß".into());
    }
    let u = url.to_string();
    tokio::task::spawn_blocking(move || screen::decode_cover(&u, &b, max)).await.map_err(|e| e.to_string())?
}

/// Cover laden und dekodieren; kommt es zu spät (anderes Lied), wird es verworfen
async fn load_cover(app: App, url: String) {
    let got = fetch_cover(&reqwest::Client::new(), &url, 320).await;
    match got {
        Ok(c) => {
            let mut a = app.lock().unwrap();
            if a.media.as_ref().is_some_and(|m| m.cover == url) {
                a.cover = Some(Arc::new(c));
            }
        }
        Err(e) => tracing::warn!("Cover {url}: {e}"),
    }
}

/// Antippen: nachts weckt es das Display (5 Minuten); auf dem Spotify-Screen bedienen die Knöpfe Spotify.
/// `was_on` = Display leuchtete schon (sonst weckt der Tipp nur und drückt keinen Knopf).
/// Links unten öffnet das Einstellungsmenü; ist es offen, gehen alle Tipps dorthin (Ergebnis: was zu tun ist).
/// Rechts oben lauter, rechts unten leiser (Lautstärke des Raums, auf jedem Screen, wie die Tasten am Board).
/// Die Spotify-Knöpfe gelten nur, wenn die Spotify-Seite ruhig steht (nicht beim Wischen).
fn on_tap(app: &App, tap: touch::Tap, w: usize, h: usize, was_on: bool, night: bool) -> menu::Action {
    let now = Instant::now();
    let mut a = app.lock().unwrap();
    if night {
        a.touch_until = Some(now + TOUCH_ON);
    }
    a.screen_off = false; // „Display aus“ gilt bis zum nächsten Antippen
    if !was_on {
        return menu::Action::None;
    }
    a.pager.touched(now);
    let room = a.room.clone();
    if let Some(m) = a.menu.as_mut() {
        let act = m.tap(w, h, tap.x, tap.y, &room, now);
        if act == menu::Action::Close {
            a.menu = None;
        }
        if act == menu::Action::SmartList {
            smart_menu(&mut a);
            return menu::Action::None;
        }
        return act;
    }
    if menu::in_corner(h, tap.x, tap.y) {
        tracing::info!("Display: Einstellungen");
        a.menu = Some(menu::Menu::new(now));
        return menu::Action::None;
    }
    if let Some(dir) = volume_dir(&a, tap, w, h, now) {
        volume_step(&mut a, dir, now);
        return menu::Action::None;
    }
    if a.pager.resting_on(pages::PageId::Calendar, now) {
        let today = today_days();
        match screen::week_hit(w, h, tap.x, tap.y) {
            Some(screen::WeekHit::Prev) => a.cal.week = (a.cal.week - 1).max(-52),
            Some(screen::WeekHit::Next) => a.cal.week = (a.cal.week + 1).min(52),
            Some(screen::WeekHit::Day(i)) => {
                let day = cal::monday(today, a.cal.week) + i as i64;
                let items = cal::day_events(&a.cal.events, &cal::iso(day))
                    .into_iter()
                    .map(|e| {
                        let sub = if e.location.is_empty() { cal::time_label(e) } else { format!("{} · {}", cal::time_label(e), e.location) };
                        menu::LibItem { name: e.title.clone(), sub, uri: String::new(), id: String::new(), kind: "event".into(), cover: String::new() }
                    })
                    .collect();
                a.menu = Some(menu::Menu::day(format!("{}, {}", cal::WEEKDAYS[i.min(6)], cal::short(day)), items, now));
            }
            None => {}
        }
        return menu::Action::None;
    }
    if a.pager.resting_on(pages::PageId::Tasks, now) {
        let n = a.tasks.view(now).len();
        match screen::tasks_hit(w, h, tap.x, tap.y, n) {
            Some(screen::TasksHit::Add) => {
                tracing::info!("Display: neue Aufgabe");
                a.menu = Some(menu::Menu::task(now));
            }
            Some(screen::TasksHit::Talk) => {
                tracing::info!("Display: Sprechen");
                usb::send_up(&json!({"type": "wake"}));
            }
            Some(screen::TasksHit::Row(i)) => {
                if let Some(q) = a.tasks.tap(i, now) {
                    tracing::info!("Display: Aufgabe {}", q["action"].as_str().unwrap_or(""));
                    usb::send_up(&q);
                }
            }
            Some(screen::TasksHit::More) => {
                let items = a
                    .tasks
                    .view(now)
                    .into_iter()
                    .map(|t| menu::LibItem { sub: t.sub(), name: t.title, uri: String::new(), id: String::new(), kind: "event".into(), cover: String::new() })
                    .collect();
                a.menu = Some(menu::Menu::day("Aufgaben".into(), items, now));
            }
            None => {}
        }
        return menu::Action::None;
    }
    if a.pager.resting_on(pages::PageId::Home, now) {
        if let Some(i) = screen::home_hit(w, h, tap.x, tap.y, a.smart.favorites.len()) {
            let id = a.smart.favorites[i].id.clone();
            return menu::Action::HomeToggle(id);
        }
        return menu::Action::None;
    }
    if !a.pager.resting_on(pages::PageId::Media, now) {
        return menu::Action::None;
    }
    if screen::hit_playlists(w, h, tap.x, tap.y) {
        tracing::info!("Display: Playlists");
        a.menu = Some(menu::Menu::library(now));
        usb::send_up(&json!({"type": "library", "action": "playlists"}));
        return menu::Action::None;
    }
    let Some(b) = screen::hit(w, h, tap.x, tap.y) else { return menu::Action::None };
    let Some(m) = a.media.as_mut().filter(|m| media_shown(m, now)) else {
        // nichts läuft: Play holt die letzte Wiedergabe auf diesen Raum
        if b == screen::Button::Toggle {
            tracing::info!("Display: Wiedergabe starten");
            usb::send_up(&json!({"type": "media", "action": "play"}));
        }
        return menu::Action::None;
    };
    let action = match b {
        screen::Button::Prev => "prev",
        screen::Button::Next => "next",
        screen::Button::Toggle => {
            // sofort umschalten, die Bestätigung vom Server kommt gleich hinterher
            m.position_ms = m.position(now);
            m.at = now;
            m.playing = !m.playing;
            m.changed = now;
            "toggle"
        }
    };
    tracing::info!("Display: {action}");
    usb::send_up(&json!({"type": "media", "action": action}));
    menu::Action::None
}

/// Liegt das auf einer Lautstärke-Ecke? `Some(+1)` lauter, `Some(-1)` leiser. In der Kopfzeile mit Knöpfen
/// (Kalender, Aufgaben) gehört oben rechts der Seite.
fn volume_dir(a: &Inner, tap: touch::Tap, w: usize, h: usize, now: Instant) -> Option<i32> {
    let head = screen::in_head(tap.y) && [pages::PageId::Calendar, pages::PageId::Tasks].iter().any(|&p| a.pager.resting_on(p, now));
    menu::volume_corner(w, h, tap.x, tap.y).filter(|_| !head)
}

/// Ein Schritt lauter oder leiser: sofort anzeigen (wie der Server rechnet: ±10), die Bestätigung kommt hinterher
fn volume_step(a: &mut Inner, dir: i32, now: Instant) {
    let action = if dir > 0 { "volume_up" } else { "volume_down" };
    tracing::info!("Display: {action}");
    if let Some(v) = a.volume {
        a.volume = Some((v as i32 + 10 * dir).clamp(0, 100) as u32);
        a.volume_at = Some(show_volume(a.volume_at, now));
    }
    usb::send_up(&json!({"type": "button", "action": action}));
}

/// Gedrückthalten auf einer Lautstärke-Ecke: nach `HOLD_START` alle `HOLD_REPEAT` ein Schritt, bis losgelassen
const HOLD_START: Duration = Duration::from_millis(450);
const HOLD_REPEAT: Duration = Duration::from_millis(200);
/// 0 → 100 % sind 10 Schritte; mehr braucht es nie
const HOLD_MAX: u32 = 12;

#[derive(Clone, Copy, Debug)]
struct VolPress {
    dir: i32,
    next: Instant,
    steps: u32,
}

impl VolPress {
    fn new(dir: i32, now: Instant) -> VolPress {
        VolPress { dir, next: now + HOLD_START, steps: 0 }
    }

    /// Ist ein Schritt fällig? (merkt ihn sich; nach `HOLD_MAX` Schritten ist Schluss, falls das Loslassen verloren ging)
    fn due(&mut self, now: Instant) -> bool {
        if now < self.next || self.steps >= HOLD_MAX {
            return false;
        }
        self.steps += 1;
        self.next = now + HOLD_REPEAT;
        true
    }
}

/// Gespeicherte Favoriten (nur dieses Gerät)
const FAV_FILE: &str = "/var/lib/ida/favorites.json";

fn save_favorites(text: String) {
    let _ = std::fs::create_dir_all("/var/lib/ida");
    let tmp = format!("{FAV_FILE}.tmp");
    if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, FAV_FILE)) {
        tracing::warn!("Favoriten speichern: {e}");
    }
}

/// Offene Geräteliste oder Favoriten-Reihenfolge neu füllen
fn smart_menu(a: &mut Inner) {
    let Some(m) = a.menu.as_mut() else { return };
    let item = |d: smart::Device, fav: bool| menu::LibItem {
        cover: String::new(),
        name: d.name.clone(),
        sub: d.label(),
        uri: if fav { "fav".into() } else { String::new() },
        kind: if d.dimmable() { "dim".into() } else { "device".into() },
        id: d.id,
    };
    match m.lib.view {
        menu::LibView::Devices => {
            let all = a.smart.devices.iter().map(|d| item(d.clone(), a.smart.is_fav(&d.id))).collect();
            m.lib.set_devices(all, &a.smart.error, a.smart.loaded);
        }
        menu::LibView::Order => {
            let all = a.smart.favorites.iter().map(|f| item(a.smart.device(&f.id), true)).collect();
            m.lib.set_devices(all, "", true);
        }
        _ => {}
    }
}

/// Langes Drücken: Prozent-Einstellung bei Rollladen und Licht. false = wie ein normales Antippen behandeln.
fn on_hold(a: &mut Inner, tap: touch::Tap, w: usize, h: usize, now: Instant) -> bool {
    if let Some(m) = a.menu.as_mut() {
        return m.hold(w, h, tap.x, tap.y, now);
    }
    if !a.pager.resting_on(pages::PageId::Home, now) || menu::in_corner(h, tap.x, tap.y) {
        return false;
    }
    let Some(i) = screen::home_hit(w, h, tap.x, tap.y, a.smart.favorites.len()) else { return false };
    let d = a.smart.device(&a.smart.favorites[i].id);
    if !d.dimmable() {
        return false;
    }
    a.menu = Some(menu::Menu::percent(d.id, d.name, d.percent.unwrap_or(0), now));
    true
}

/// Heute als Tageszahl (für den Kalender)
fn today_days() -> i64 {
    let (y, m, d) = screen::local_date();
    cal::days_from_civil(y, m, d)
}

fn save_sync() {
    let _ = std::fs::create_dir_all("/var/lib/ida");
    if let Err(e) = std::fs::write(SYNC_FILE, menu::sync_ms().to_string()) {
        tracing::warn!("Songtext-Abgleich speichern: {e}");
    }
}

/// Aus den Messungen den Wert machen: mindestens zwei, die dicht beieinander liegen (sonst war es Lärm)
fn sync_value(mut v: Vec<i64>) -> Option<i32> {
    v.sort_unstable();
    let best = v.windows(2).filter(|w| w[1] - w[0] <= 120).min_by_key(|w| w[1] - w[0])?;
    let mid = if v.len() == 3 && v[2] - v[0] <= 240 { v[1] } else { (best[0] + best[1]) / 2 };
    Some(mid.clamp(menu::SYNC_MIN as i64, menu::SYNC_MAX as i64) as i32)
}

/// Dreimal: Board hört zu, Player spielt den Messton, gemessen wird die Zeit von der Marke bis zum Mikrofon.
async fn measure_sync(app: App) {
    static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    use std::sync::atomic::Ordering;
    let (connected, playing) = {
        let a = app.lock().unwrap();
        a.media.as_ref().map(|m| (m.running, m.playing)).unwrap_or((false, false))
    };
    if !connected {
        return menu_msg(&app, "Spotify ist hier nicht verbunden");
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    if playing {
        usb::send_up(&json!({"type": "media", "action": "pause"}));
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (mut values, mut marks) = (Vec::new(), 0);
    for i in 1..=3 {
        menu_msg(&app, format!("Messton {i} von 3 …"));
        {
            let mut a = app.lock().unwrap();
            a.sync_sent = None;
            a.sync_heard = None;
        }
        usb::send_frame(usb::frame::JSON_DOWN, br#"{"type":"listen","ms":5000}"#, false);
        tokio::time::sleep(Duration::from_millis(200)).await;
        usb::send_up(&json!({"type": "sync"}));
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let a = app.lock().unwrap();
            if a.sync_sent.is_some() && a.sync_heard.is_some() {
                break;
            }
        }
        let (sent, heard) = {
            let a = app.lock().unwrap();
            (a.sync_sent, a.sync_heard)
        };
        if let Some((at, queue)) = sent {
            marks += 1;
            if let Some(h) = heard.filter(|h| *h > at) {
                let ms = (h - at).as_millis() as i64 - queue as i64;
                tracing::info!("Songtext-Abgleich: Messung {i}: {ms} ms");
                values.push(ms);
            }
        }
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    if playing {
        usb::send_up(&json!({"type": "media", "action": "play"}));
    }
    let msg = match sync_value(values) {
        Some(v) => {
            menu::SYNC.store(v, Ordering::Relaxed);
            save_sync();
            format!("Fertig: {v} ms gemessen")
        }
        None if marks == 0 => "Kein Messton vom Server (ist er aktuell?)".into(),
        None => "Nicht gehört: lauter stellen, Board-Firmware aktuell?".into(),
    };
    menu_msg(&app, msg);
    RUNNING.store(false, Ordering::SeqCst);
}

/// Meldung ins offene Menü schreiben
fn menu_msg(app: &App, msg: impl Into<String>) {
    if let Some(m) = app.lock().unwrap().menu.as_mut() {
        m.msg = msg.into();
    }
}

/// Knopf im Menü ausführen (im Hintergrund, das Ergebnis erscheint als Meldung im Menü)
async fn menu_action(app: App, act: menu::Action) {
    match act {
        menu::Action::None | menu::Action::Close | menu::Action::SmartList => {}
        menu::Action::HomeToggle(id) => {
            usb::send_up(&json!({"type": "home", "action": "toggle", "id": id}));
        }
        menu::Action::TaskAdd(title) => {
            let q = {
                let mut a = app.lock().unwrap();
                a.menu = None;
                a.tasks.add(&title)
            };
            if let Some(q) = q {
                tracing::info!("Display: Aufgabe anlegen");
                usb::send_up(&q);
            }
        }
        menu::Action::HomeSet { id, value } => {
            usb::send_up(&json!({"type": "home", "action": "position", "id": id, "value": value}));
        }
        act @ (menu::Action::FavToggle(_) | menu::Action::FavMove(..) | menu::Action::FavDel(_)) => {
            let text = {
                let mut a = app.lock().unwrap();
                match act {
                    menu::Action::FavToggle(id) => a.smart.toggle_fav(&id),
                    menu::Action::FavMove(i, d) => a.smart.move_fav(i, d),
                    menu::Action::FavDel(i) => a.smart.remove_fav(i),
                    _ => {}
                }
                smart_menu(&mut a);
                a.smart.favorites_json()
            };
            save_favorites(text);
        }
        menu::Action::LibRequest { action, id, q } => {
            usb::send_up(&json!({"type": "library", "action": action, "id": id, "q": q}));
        }
        menu::Action::LibPlay(uri) => {
            usb::send_up(&json!({"type": "library", "action": "play", "uri": uri}));
            app.lock().unwrap().menu = None; // zurück zur Spotify-Seite
        }
        menu::Action::SyncMeasure => measure_sync(app).await,
        menu::Action::SaveSync => save_sync(),
        menu::Action::PhonePair => {
            let a = app.clone();
            let r = phone::pair(move |m| menu_msg(&a, m)).await;
            menu_msg(&app, match r {
                Ok(p) => format!("Gekoppelt: {} ist da", p.name),
                Err(e) => e,
            });
        }
        menu::Action::PhoneRemove => phone::remove().await,
        menu::Action::PhoneHere => menu_msg(&app, match phone::limit_here() {
            Ok(l) => format!("Grenze gesetzt: {l}"),
            Err(e) => e,
        }),
        menu::Action::PhoneStep(d) => phone::step_limit(d),
        menu::Action::PhoneAll => phone::limit_off(),
        menu::Action::SaveLed => {
            send_led();
            let _ = std::fs::create_dir_all("/var/lib/ida");
            if let Err(e) = std::fs::write(LED_FILE, if menu::leds_off() { "1" } else { "0" }) {
                tracing::warn!("Board-Licht speichern: {e}");
            }
        }
        menu::Action::SaveFlip => {
            let _ = std::fs::create_dir_all("/var/lib/ida");
            if let Err(e) = std::fs::write(FLIP_FILE, if menu::flipped() { "1" } else { "0" }) {
                tracing::warn!("Drehung speichern: {e}");
            }
        }
        menu::Action::SaveFrame => {
            let _ = std::fs::create_dir_all("/var/lib/ida");
            if let Err(e) = std::fs::write(FRAME_FILE, if menu::frame_on() { "1" } else { "0" }) {
                tracing::warn!("Fotorahmen speichern: {e}");
            }
        }
        menu::Action::SaveBrightness => {
            let _ = std::fs::create_dir_all("/var/lib/ida");
            if let Err(e) = std::fs::write(BRIGHT_FILE, menu::bright().to_string()) {
                tracing::warn!("Helligkeit speichern: {e}");
            }
        }
        menu::Action::Scan => {
            let nets = sys::wifi_scan().await.map(|v| {
                v.as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|n| menu::Net {
                        ssid: n["ssid"].as_str().unwrap_or("").to_string(),
                        signal: n["signal"].as_u64().unwrap_or(0) as u32,
                        secure: n["secure"].as_bool().unwrap_or(false),
                    })
                    .collect::<Vec<_>>()
            });
            let mut a = app.lock().unwrap();
            if let Some(m) = a.menu.as_mut() {
                match nets {
                    Ok(n) => m.nets = Some(n),
                    Err(e) => {
                        m.nets = Some(Vec::new());
                        m.msg = format!("Suche fehlgeschlagen: {e}");
                    }
                }
            }
        }
        menu::Action::Connect { ssid, pass } => {
            let r = sys::wifi_connect(&ssid, &pass).await;
            menu_msg(&app, match r {
                Ok(_) => format!("Verbunden mit {ssid}"),
                Err(e) if e.contains("Secrets") || e.contains("password") => "Passwort falsch".to_string(),
                Err(e) => format!("Fehler: {e}"),
            });
            tokio::spawn(refresh_status(app.clone()));
        }
        menu::Action::SetRoom(room) => {
            let r = set_room(&app, &room);
            menu_msg(&app, match r {
                Ok(()) => format!("Raum ist jetzt „{room}“"),
                Err(e) => format!("Fehler: {e}"),
            });
            tokio::spawn(refresh_status(app.clone()));
        }
        menu::Action::UpdateStation => {
            let r = station_update().await;
            menu_msg(&app, r.unwrap_or_else(|e| format!("Update fehlgeschlagen: {e}")));
        }
        menu::Action::FlashBoard => {
            let tag = match board::releases().await {
                Ok(v) => v[0]["tag"].as_str().map(str::to_string),
                Err(e) => {
                    menu_msg(&app, format!("Keine Verbindung zu GitHub: {e}"));
                    return;
                }
            };
            let Some(tag) = tag else {
                menu_msg(&app, "Keine Firmware gefunden");
                return;
            };
            match start_flash(&app, tag.clone(), false) {
                Ok(()) => menu_msg(&app, format!("Flashe {tag} …")),
                Err(e) => menu_msg(&app, e),
            }
        }
        menu::Action::Reboot => {
            if let Err(e) = sys::run("systemctl", &["reboot"]).await {
                menu_msg(&app, format!("Fehler: {e}"));
            }
        }
    }
}

/// Status neu holen (für Menü und Hinweiszeile)
async fn refresh_status(app: App) {
    let room = app.lock().unwrap().room.clone();
    let mut st = sys::status(&room).await;
    st["board_port"] = json!(usb::port().or_else(board::find_port));
    st["gateway"] = json!(gateway::status());
    let ip = st["ip"][0].as_str().unwrap_or("").to_string();
    let mut a = app.lock().unwrap();
    a.hint = if ip.is_empty() { "Kein Netzwerk · WLAN einrichten".to_string() } else { String::new() };
    a.status = st;
}

/// Zeilen der Übersicht im Menü (wie auf der Verwaltungsseite)
fn menu_lines(st: &Value) -> Vec<(String, String)> {
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let wifi = match st["wifi"]["ssid"].as_str() {
        Some(n) if !n.is_empty() => format!("{n} ({} %)", st["wifi"]["signal"].as_u64().unwrap_or(0)),
        _ => "nicht verbunden".into(),
    };
    let ips: Vec<String> = st["ip"].as_array().cloned().unwrap_or_default().iter().filter_map(|i| i.as_str().map(str::to_string)).take(2).collect();
    let up = st["uptime_s"].as_u64().unwrap_or(0);
    let connect = &st["connect"];
    let ida_connect = if !connect["installed"].as_bool().unwrap_or(false) {
        "nicht installiert".to_string()
    } else if connect["running"].as_bool().unwrap_or(false) {
        "läuft".into()
    } else {
        "gestoppt".into()
    };
    let gw = s(&st["gateway"]);
    vec![
        ("Station".into(), env!("CARGO_PKG_VERSION").into()),
        ("Raum".into(), s(&st["room"])),
        ("WLAN".into(), wifi),
        ("IP".into(), if ips.is_empty() { "–".into() } else { ips.join(", ") }),
        ("Board".into(), if st["board_port"].is_string() { "am USB".into() } else { "nicht gefunden".into() }),
        ("Server".into(), if gw.is_empty() { "–".into() } else { gw }),
        ("ida-connect".into(), ida_connect),
        ("Laufzeit".into(), format!("{} h {} min · {}", up / 3600, up / 60 % 60, st["temp_c"].as_f64().map(|t| format!("{t:.0} °C")).unwrap_or_default())),
    ]
}
/// Gespeicherte Display-Helligkeit (Prozent)
const BRIGHT_FILE: &str = "/var/lib/ida/brightness";

/// Fotorahmen an („1“) oder aus
const FRAME_FILE: &str = "/var/lib/ida/photoframe";
/// „1“, wenn das Display um 180 Grad gedreht ist
const FLIP_FILE: &str = "/var/lib/ida/flip";
/// „1“, wenn das Licht am Board aus ist (nur der Display-Rand zeigt den Zustand)
const LED_FILE: &str = "/var/lib/ida/boardlight-off";

/// Board-Licht an das Board schicken (ältere Firmware kennt `off` nicht und ignoriert es)
fn send_led() {
    let msg = json!({"type": "led", "off": menu::leds_off()}).to_string();
    usb::send_frame(usb::frame::JSON_DOWN, msg.as_bytes(), false);
}

/// Alle 5 s wiederholen: so ist es auch nach einem Neustart des Boards gleich wieder richtig
async fn led_loop() {
    loop {
        send_led();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}
const SYNC_FILE: &str = "/var/lib/ida/lyricsync";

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
        let a = app.clone();
        let rt = tokio::runtime::Handle::current();
        gateway::on_station(move |v| {
            let _g = rt.enter(); // Cover-Laden braucht die Laufzeit
            on_station_msg(&a, v)
        });
    }
    spawn_display(app.clone(), tokio::runtime::Handle::current());
    tokio::spawn(hint_loop(app.clone()));
    {
        // Handy da/weg an den Server (Routinen); kommt es, geht ein „Display aus“ von vorher wieder weg
        let a = app.clone();
        phone::on_change(move |present, name| {
            if present == Some(true) {
                a.lock().unwrap().screen_off = false;
            }
            usb::send_up(&json!({"type": "presence", "present": present, "name": name}));
        });
    }
    tokio::spawn(phone::run());
    menu::LED_OFF.store(std::fs::read_to_string(LED_FILE).is_ok_and(|t| t.trim() == "1"), std::sync::atomic::Ordering::Relaxed);
    tokio::spawn(led_loop());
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
    let mut a = app.lock().unwrap();
    // nach einem Gespräch mit IDA die Aufgaben neu holen (vielleicht kam per Sprache eine dazu)
    let talked = a.ring.as_ref().is_some_and(|r| matches!(r.mode.as_str(), "listening" | "speech" | "thinking" | "talking"));
    if talked && mode == "idle" {
        a.tasks.stale();
    }
    a.ring = Some(Shown { mode, timer, level, until: now + Duration::from_secs(keep) });
}

/// Was jetzt gezeigt wird: Test von Hand vor Board; ohne frische Meldung vom Board nur die Uhr.
fn shown(a: &Inner, now: Instant) -> Option<Shown> {
    a.manual.clone().filter(|m| m.until > now).or_else(|| a.ring.clone().filter(|r| r.until > now && usb::port().is_some()))
}

/// Display in eigenem Thread: Uhr oder Spotify-Screen, Rand-Leuchten, Nachtmodus. Läuft ohne Framebuffer (z. B. am PC) einfach nicht.
fn spawn_display(app: App, rt: tokio::runtime::Handle) {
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
        // je Seite ein eigenes Bild, damit beim Wischen nichts neu gezeichnet werden muss
        let mut page_clock = screen::Renderer::new(fb.w, fb.h);
        let mut page_timer = screen::Renderer::new(fb.w, fb.h);
        let mut page_media = screen::Renderer::new(fb.w, fb.h);
        let mut page_lyrics = screen::Renderer::new(fb.w, fb.h);
        let mut page_week = screen::Renderer::new(fb.w, fb.h);
        let mut page_home = screen::Renderer::new(fb.w, fb.h);
        let mut page_tasks = screen::Renderer::new(fb.w, fb.h);
        menu::FLIP.store(std::fs::read_to_string(FLIP_FILE).is_ok_and(|t| t.trim() == "1"), std::sync::atomic::Ordering::Relaxed);
        menu::FRAME.store(std::fs::read_to_string(FRAME_FILE).is_ok_and(|t| t.trim() == "1"), std::sync::atomic::Ordering::Relaxed);
        if let Some(v) = std::fs::read_to_string(SYNC_FILE).ok().and_then(|t| t.trim().parse::<i32>().ok()) {
            menu::SYNC.store(v, std::sync::atomic::Ordering::Relaxed);
        }
        // Fotorahmen: letzte Berührung, ob gerade Fotos zu sehen sind, das entschlüsselte Bild
        let mut last_touch = Instant::now();
        let mut framing = false;
        let mut frame_img: Option<screen::Cover> = None;
        let mut page_card = screen::Renderer::new(fb.w, fb.h);
        // liegt gerade die Antwort-Karte über den Seiten?
        let mut carding = false;
        let mut page_weather = screen::Renderer::new(fb.w, fb.h);
        if let Ok(text) = std::fs::read_to_string(FAV_FILE) {
            app.lock().unwrap().smart.load_favorites(&text);
        }
        let mut backlight = screen::Backlight::find();
        if let Some(v) = std::fs::read_to_string(BRIGHT_FILE).ok().and_then(|t| t.trim().parse::<u32>().ok()) {
            menu::BRIGHT.store(v.clamp(10, 100), std::sync::atomic::Ordering::Relaxed);
        }
        let (fw, fh) = (fb.w, fb.h);
        let (tap_tx, tap_rx) = std::sync::mpsc::channel();
        touch::spawn(fw, fh, move |g| {
            let _ = tap_tx.send(g);
        });
        let start = Instant::now();
        let mut was_animating = true;
        let mut dirty = true;
        let mut lit = false;
        let mut greet: Option<(screen::Greet, Instant)> = None;
        let (mut hud_val, mut hud_shown) = (0.0f32, false);
        // Zuhör-Gesicht: 0 = Uhr, 1 = Gesicht ganz da; Ausdruck des letzten Gesprächszustands
        let (mut face_k, mut face_mode) = (0.0f32, screen::Mode::Listening);
        // Finger liegt auf einer Lautstärke-Ecke (Gedrückthalten = weiter lauter/leiser)
        let mut press: Option<VolPress> = None;
        loop {
            let now = Instant::now();
            let t = start.elapsed().as_millis() as u64;
            let (hhmm, hour) = screen::local_hhmm();
            let night = is_night(hour) || app.lock().unwrap().wake_until > unix_now();
            // Antippen und Wischen zuerst: es kann das Display wecken
            while let Ok(g) = tap_rx.try_recv() {
                last_touch = now;
                // der Touch dreht sich nicht mit: Stellen und Richtungen selbst umrechnen
                let g = if menu::flipped() { g.rotated(fw, fh) } else { g };
                if carding {
                    // Antippen oder Wischen schließt nur die Antwort-Karte
                    if matches!(g, touch::Gesture::Tap(_) | touch::Gesture::Hold(_) | touch::Gesture::Release { .. } | touch::Gesture::ScrollEnd { .. }) {
                        app.lock().unwrap().card.dismiss();
                        carding = false;
                    }
                    continue;
                }
                if framing {
                    // Antippen oder Wischen beendet nur den Fotorahmen
                    if matches!(g, touch::Gesture::Tap(_) | touch::Gesture::Hold(_) | touch::Gesture::Release { .. } | touch::Gesture::ScrollEnd { .. }) {
                        framing = false;
                    }
                    continue;
                }
                let awake = lit && !matches!(greet, Some((screen::Greet::Bye, _)));
                if matches!(greet, Some((screen::Greet::Hello, _))) {
                    greet = None; // Antippen oder Wischen beendet das „Hallo“ sofort
                }
                match g {
                    touch::Gesture::Down(t) => {
                        let a = app.lock().unwrap();
                        press = if awake && a.menu.is_none() { volume_dir(&a, t, fw, fh, now).map(|d| VolPress::new(d, now)) } else { None };
                    }
                    // losgelassen: wurde schon gehalten und dabei verstellt, zählt es nicht noch als Antippen
                    touch::Gesture::Tap(_) | touch::Gesture::Hold(_) => {
                        if press.take().is_some_and(|p| p.steps > 0) {
                            continue;
                        }
                    }
                    _ => press = None, // gewischt: kein Halten
                }
                if let Some(tap) = on_gesture(&app, g, fw, fh, awake, now) {
                    let act = on_tap(&app, tap, fw, fh, awake, night);
                    if act != menu::Action::None {
                        rt.spawn(menu_action(app.clone(), act));
                    }
                }
            }
            // Gedrückthalten auf lauter/leiser: Schritt für Schritt weiter
            if let Some(p) = press.as_mut()
                && p.due(now)
            {
                volume_step(&mut app.lock().unwrap(), p.dir, now);
            }
            fb.flip = menu::flipped();
            // Smart Home: neu fragen, solange die Geräte zu sehen sind (auch bei offener Liste)
            let ask = {
                let mut a = app.lock().unwrap();
                let listing = a.menu.as_ref().is_some_and(|m| m.page == menu::Page::Percent || (m.page == menu::Page::Library && matches!(m.lib.view, menu::LibView::Devices | menu::LibView::Order)));
                if lit && (listing || a.pager.favs_open()) { a.smart.request(now) } else { None }
            };
            if let Some(q) = ask {
                usb::send_up(&q);
            }
            // Einstellungsmenü: füllt das ganze Display, schließt sich ohne Antippen nach 2 Minuten
            let menu_view = {
                let mut a = app.lock().unwrap();
                if a.menu.as_ref().is_some_and(|m| now.saturating_duration_since(m.last) > menu::IDLE_CLOSE) {
                    a.menu = None;
                }
                let playing = a.media.as_ref().filter(|m| m.running).map(|m| m.context.clone()).unwrap_or_default();
                a.menu.clone().map(|m| (m, menu_lines(&a.status), a.job.clone(), a.thumbs.clone(), playing))
            };
            if let Some((m, lines, job, thumbs, playing)) = menu_view {
                if let Some(b) = backlight.as_mut() {
                    b.set(menu::bright());
                }
                let ssid = a_ssid(&lines);
                if menu::draw(&mut r, &m, &menu::Info { thumbs: &thumbs, lines: &lines, job: &job, ssid: &ssid, playing: &playing }) {
                    fb.blit(&r.buf, r.w, r.h);
                }
                lit = true;
                greet = None;
                carding = false;
                was_animating = true; // danach das Leuchtband neu zeichnen
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let (vol, vol_a) = {
                let a = app.lock().unwrap();
                (a.volume.unwrap_or(0) as f32, a.volume_at.map(|at| volume_alpha(now.saturating_duration_since(at))).unwrap_or(0.0))
            };
            let (cur, hint, media, cover, lyr, on, ringing) = {
                let mut a = app.lock().unwrap();
                if a.ai_until.is_some_and(|u| u <= unix_now()) {
                    a.ai_until = None; // abgelaufen: wieder normal
                }
                let cur = shown(&a, now);
                let ringing = cur.as_ref().is_some_and(|c| c.mode == "ringing");
                let on = screen_on(night, ringing, a.screen_off, a.touch_until, a.ai_until, now, unix_now());
                (cur, a.hint.clone(), a.media.clone().filter(|m| media_shown(m, now)), a.cover.clone(), a.lyrics.clone(), on, ringing)
            };
            let timer = timer_left(cur.as_ref(), now);
            let list = pages::list(timer.is_some(), media.is_some());
            let (pos, sliding, up) = {
                let mut a = app.lock().unwrap();
                a.pager.update(&list, fw, now);
                if let Some(req) = a.page_req.take() {
                    match pages::PageId::from_name(&req) {
                        Some(to) => {
                            if !a.pager.show(&list, to, fw, now) {
                                tracing::info!("Display: Seite {req} gibt es gerade nicht");
                            }
                        }
                        None => tracing::info!("Display: unbekannte Seite {req}"),
                    }
                }
                (a.pager.pos(&list, fw, now), a.pager.moving(now), a.pager.favs_up(now))
            };
            let mode = screen::Mode::parse(cur.as_ref().map(|c| c.mode.as_str()).unwrap_or("idle"));
            // Helligkeit: vom Server (über das Board), nachts gedimmt
            let level = cur.as_ref().and_then(|c| c.level).unwrap_or(if night { 10 } else { 100 });
            let target_bright = {
                let user = menu::bright();
                if level <= 30 || night { (user / 5).max(5) } else { user }
            };
            let card = Some(app.lock().unwrap().card.clone()).filter(|c| c.visible(now));
            let urgent = ringing || card.is_some() || mode != screen::Mode::Idle;
            match step_greet(&mut lit, &mut greet, on, urgent, now) {
                DisplayPhase::Off => {
                    if let Some(b) = backlight.as_mut() {
                        b.off();
                    }
                    if r.blank() {
                        fb.blit(&r.buf, r.w, r.h);
                    }
                    carding = false;
                    framing = false;
                    was_animating = true; // beim Aufwachen das Leuchtband neu zeichnen
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                DisplayPhase::Greet(kind, p) => {
                    if let Some(b) = backlight.as_mut() {
                        b.set(kind.backlight(p, target_bright));
                    }
                    r.draw_greet(kind, p, level);
                    fb.blit(&r.buf, r.w, r.h);
                    carding = false;
                    framing = false;
                    dirty = true;
                    was_animating = true;
                    std::thread::sleep(Duration::from_millis(33));
                    continue;
                }
                DisplayPhase::Normal => {}
            }
            if let Some(b) = backlight.as_mut() {
                b.set(target_bright);
            }
            // Fotorahmen: nur wenn sonst nichts los ist (kein Gespräch, Timer oder Musik) und lange nicht berührt
            let quiet = menu::frame_on() && card.is_none() && mode == screen::Mode::Idle && timer.is_none() && !media.as_ref().is_some_and(|m| m.playing);
            if quiet && now.saturating_duration_since(last_touch) >= photos::IDLE {
                let (ask, current) = {
                    let mut a = app.lock().unwrap();
                    (a.photos.request(now), a.photos.current.clone())
                };
                if let Some(q) = ask {
                    usb::send_up(&q);
                }
                if let Some((id, jpeg)) = current {
                    if frame_img.as_ref().is_none_or(|i| i.url != id) {
                        frame_img = screen::decode_cover(&id, &jpeg, fw.max(fh)).map_err(|e| tracing::warn!("Foto {id}: {e}")).ok();
                    }
                } else {
                    frame_img = None;
                }
                if let Some(img) = &frame_img {
                    framing = true;
                    if r.set_photo(img, &hhmm) {
                        fb.blit(&r.buf, r.w, r.h);
                    }
                    was_animating = true; // danach die Seiten neu zeichnen
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            }
            framing = false;
            // Antwort-Karte statt der Seiten; Leuchtband und Lautstärke bleiben
            if let Some(c) = &card {
                carding = true;
                page_card.set_card(c);
                let hud = if vol_a > 0.0 { vol } else { 0.0 };
                r.compose(&[&page_card], 0.0);
                r.glow(mode, t, level, timer);
                r.volume_hud(hud, vol_a);
                fb.blit(&r.buf, r.w, r.h);
                was_animating = true; // danach die Seiten neu zeichnen
                std::thread::sleep(Duration::from_millis(if mode != screen::Mode::Idle || vol_a > 0.0 { 33 } else { 100 }));
                continue;
            }
            carding = false;
            // jede Seite in ihr eigenes Bild (nur bei Änderung), dann nebeneinander ins Display
            dirty |= page_clock.set_clock(&hhmm, &hint, if level <= 30 { 150 } else { 255 });
            if let Some((left, total)) = timer {
                dirty |= page_timer.set_timer(left, total, &hhmm);
            }
            if let Some(m) = &media {
                dirty |= page_media.set_media(&screen::MediaView {
                    track: &m.track,
                    artist: &m.artist,
                    playing: m.playing,
                    position_ms: m.position(now),
                    duration_ms: m.duration_ms,
                    cover: cover.as_deref().filter(|c| c.url == m.cover),
                    clock: &hhmm,
                });
                let pos_ms = m.heard(now, menu::sync_ms());
                let (status, lines, cur_line, synced): (&str, &[(u64, String)], Option<usize>, bool) = match &lyr {
                    lyrics::Lookup::Found(l) => ("", &l.lines, if l.synced { lyrics::current(&l.lines, pos_ms) } else { None }, l.synced),
                    lyrics::Lookup::Loading(_) | lyrics::Lookup::None => ("Suche Songtext …", &[], None, false),
                    lyrics::Lookup::Missing(_) => ("Kein Songtext gefunden", &[], None, false),
                };
                dirty |= page_lyrics.set_lyrics(&screen::LyricsView { title: &m.track, artist: &m.artist, clock: &hhmm, lines, cur: cur_line, synced, status });
            }
            if media.is_none() {
                // nichts läuft: Spotify-Seite zum Starten (Play oder Playlists)
                dirty |= page_media.set_media(&screen::MediaView { track: "", artist: "Play oder Playlists", playing: false, position_ms: 0, duration_ms: 0, cover: None, clock: &hhmm });
            }
            // Kalender: neu fragen, wenn die Seite zu sehen ist
            {
                let today = today_days();
                let (ask, view) = {
                    let mut a = app.lock().unwrap();
                    let ask = if a.pager.cur == pages::PageId::Calendar { a.cal.request(today, now) } else { None };
                    (ask, a.cal.clone())
                };
                if let Some(q) = ask {
                    usb::send_up(&q);
                }
                let mon = cal::monday(today, view.week);
                let rows: Vec<(String, String, bool)> = (0..7)
                    .map(|i| {
                        let day = mon + i as i64;
                        (format!("{} {}", &cal::WEEKDAYS[i][..2], cal::civil_from_days(day).2), cal::summary(&view.events, &cal::iso(day)), day == today)
                    })
                    .collect();
                let status = if !view.error.is_empty() { view.error.as_str() } else if !view.loaded { "Lade Termine …" } else { "" };
                dirty |= page_week.set_week(&screen::WeekView { title: &format!("{} – {}", cal::short(mon), cal::short(mon + 6)), rows: &rows, status });
            }
            // Aufgaben: neu fragen, solange die Seite zu sehen ist
            {
                let (ask, view, status) = {
                    let mut a = app.lock().unwrap();
                    let ask = if a.pager.cur == pages::PageId::Tasks { a.tasks.request(now) } else { None };
                    let view = a.tasks.view(now);
                    let status = if !a.tasks.error.is_empty() { a.tasks.error.clone() } else if !a.tasks.loaded { "Lade Aufgaben …".into() } else { String::new() };
                    (ask, view, status)
                };
                if let Some(q) = ask {
                    usb::send_up(&q);
                }
                let open = view.iter().filter(|t| !t.done).count();
                let rows: Vec<(String, String, bool)> = view.into_iter().map(|t| (t.title.clone(), t.sub(), t.done)).collect();
                dirty |= page_tasks.set_tasks(&screen::TasksView { rows: &rows, open, status: &status });
            }
            // Smart Home: Favoriten-Kacheln
            {
                let smart = app.lock().unwrap().smart.clone();
                let tiles: Vec<(String, String, bool)> = smart.favorites.iter().map(|f| smart.device(&f.id)).map(|d| (d.name.clone(), d.label(), d.is_on())).collect();
                dirty |= page_home.set_home(&screen::HomeView { tiles: &tiles, status: &smart.error });
            }
            // Wetter: neu fragen, wenn die Seite zu sehen ist
            {
                let (ask, wx) = {
                    let mut a = app.lock().unwrap();
                    let seen = a.pager.cur == pages::PageId::Weather;
                    let ask = if seen { a.weather.request(now) } else { None };
                    (ask, a.weather.clone())
                };
                if let Some(q) = ask {
                    usb::send_up(&q);
                }
                let today = today_days();
                let weekday = |day: i64| cal::WEEKDAYS[(day - cal::monday(day, 0)) as usize];
                let status = if wx.error.is_empty() { "Lade Wetter …" } else { wx.error.as_str() };
                let days: Vec<(String, weather::Slot)> = wx
                    .days
                    .iter()
                    .map(|s| {
                        let mut p = s.when.split('-').filter_map(|x| x.parse::<u32>().ok());
                        let label = match (p.next(), p.next(), p.next()) {
                            (Some(y), Some(m), Some(d)) => {
                                let day = cal::days_from_civil(y as i64, m, d);
                                if day == today { "Heute".to_string() } else { weekday(day)[..2].to_string() }
                            }
                            _ => String::new(),
                        };
                        (label, s.clone())
                    })
                    .collect();
                dirty |= page_weather.set_weather(&screen::WeatherView { now: wx.now.as_ref(), hours: &wx.hours, days: &days, status, clock: &hhmm });
            }
            // Lautstärke-Anzeige: Balken gleitet zum neuen Wert
            // (ausgeblendet folgt er dem Wert, damit er beim Einblenden vom alten Stand losgleitet)
            hud_val = if vol_a > 0.0 && hud_shown { hud_val + (vol - hud_val) * 0.35 } else if vol_a > 0.0 { hud_val } else { vol };
            hud_shown = vol_a > 0.0;
            // Zuhör-Gesicht: nur wenn gerade die Uhr zu sehen ist; gleitet weich hinein und wieder hinaus
            let talking = matches!(mode, screen::Mode::Listening | screen::Mode::Speech | screen::Mode::Thinking | screen::Mode::Talking);
            if talking {
                face_mode = mode;
            }
            let on_clock = app.lock().unwrap().pager.cur == pages::PageId::Clock && !sliding && up <= 0.0;
            let face_target = if talking && (on_clock || face_k > 0.0) { 1.0 } else { 0.0 };
            face_k = if (face_target - face_k).abs() < 0.01 { face_target } else { face_k + (face_target - face_k) * 0.2 };
            let animating = mode != screen::Mode::Idle || timer.is_some() || hud_shown || face_k > 0.0;
            if dirty || sliding || animating || was_animating || r.key != "pages" {
                let shown: Vec<&screen::Renderer> = list
                    .iter()
                    .map(|p| match p {
                        pages::PageId::Clock => &page_clock,
                        pages::PageId::Timer => &page_timer,
                        pages::PageId::Media => &page_media,
                        pages::PageId::Lyrics => &page_lyrics,
                        pages::PageId::Calendar => &page_week,
                        pages::PageId::Tasks => &page_tasks,
                        pages::PageId::Home => &page_home,
                        pages::PageId::Weather => &page_weather,
                    })
                    .collect();
                r.compose(&shown, pos);
                r.listen_face(face_k, face_mode, t, level);
                r.glow(mode, t, level, timer);
                // Punkte verbergen, solange das Gesicht da ist
                if up > 0.0 {
                    r.slide_up(&page_home, up);
                } else if face_k <= 0.0 {
                    r.dots(list.len(), pos);
                }
                r.volume_hud(hud_val, vol_a);
                fb.blit(&r.buf, r.w, r.h);
                dirty = false;
            }
            was_animating = animating || sliding;
            // schneller Takt beim Wischen und bei Animation; sonst kurz genug, dass Antippen sofort wirkt
            let pause = if sliding { 16 } else if animating { 33 } else { 100 };
            std::thread::sleep(Duration::from_millis(pause));
        }
    });
}

/// Timer, wie ihn das Board meldet: (Rest, gesamt) in Sekunden
fn timer_left(cur: Option<&Shown>, now: Instant) -> Option<(u32, u32)> {
    cur.and_then(|c| c.timer).and_then(|(end, total)| {
        let left = end.saturating_duration_since(now).as_secs_f32().ceil() as u32;
        (left > 0).then_some((left, total.max(left)))
    })
}

/// Wischen blättert zwischen den Seiten (nur bei leuchtendem Display und ohne Menü). Liefert das Antippen,
/// das noch an `on_tap` geht: ein echtes Antippen, oder bei dunklem Display das Ende eines Wischens (weckt nur).
fn on_gesture(app: &App, g: touch::Gesture, w: usize, h: usize, lit: bool, now: Instant) -> Option<touch::Tap> {
    let mut a = app.lock().unwrap();
    let free = lit && a.menu.is_none();
    let media = a.media.as_ref().is_some_and(|m| media_shown(m, now));
    let timer = timer_left(shown(&a, now).as_ref(), now).is_some();
    let list = pages::list(timer, media);
    match g {
        touch::Gesture::Tap(t) => Some(t),
        touch::Gesture::Down(_) => None,
        touch::Gesture::Hold(t) => {
            if lit && on_hold(&mut a, t, w, h, now) {
                None
            } else {
                Some(t)
            }
        }
        touch::Gesture::Drag { dx } => {
            if free {
                a.pager.drag(&list, dx, w, now);
            }
            None
        }
        touch::Gesture::Scroll { dy } => {
            if let Some(m) = a.menu.as_mut() {
                m.scroll(dy, h, now);
            }
            None
        }
        touch::Gesture::ScrollEnd { dy, at } => {
            if let Some(m) = a.menu.as_mut() {
                m.scroll_end();
                None
            } else if !lit {
                Some(at) // weckt nur
            } else {
                // von unten nach oben: Favoriten; nach unten: wieder weg
                a.pager.swipe_v(dy, h, now);
                a.pager.touched(now);
                None
            }
        }
        touch::Gesture::Release { dx, vx, at } => {
            if free {
                a.pager.release(&list, dx, vx, w, now);
                a.pager.touched(now);
                None
            } else if !lit {
                Some(at) // weckt nur
            } else if let Some(m) = a.menu.as_ref() {
                // im Menü: deutlich nach rechts wischen = Zurück (wie Antippen des Zurück-Knopfs)
                (dx > menu::SWIPE_BACK && vx > 0.0).then(|| menu::back_point(m, w, h)).flatten()
            } else {
                None
            }
        }
    }
}

/// Hinweiszeile unter der Uhr: nur wenn etwas fehlt (kein Netzwerk), sonst steht dort nichts.
/// Bei offenem Menü öfter, damit es aktuell ist.
async fn hint_loop(app: App) {
    loop {
        refresh_status(app.clone()).await;
        let open = app.lock().unwrap().menu.is_some();
        tokio::time::sleep(Duration::from_secs(if open { 3 } else { 10 })).await;
    }
}

/// Name des verbundenen WLANs aus den Menüzeilen („Name (80 %)“)
fn a_ssid(lines: &[(String, String)]) -> String {
    lines.iter().find(|(k, _)| k == "WLAN").map(|(_, v)| v.rsplit_once(" (").map(|x| x.0).unwrap_or(v).to_string()).unwrap_or_default()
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
    v["phone"] = phone::json();
    Json(v)
}

async fn board_cfg_get() -> Json<Value> {
    let c = board::config_full();
    Json(json!({"server": c.server, "has_token": !c.token.is_empty(), "via_pi": c.via_pi, "mesh_server": c.mesh_server, "mesh_up": sys::mesh_up()}))
}

#[derive(Deserialize)]
struct BoardCfg {
    #[serde(default)]
    server: String,
    #[serde(default)]
    token: String,
    via_pi: Option<bool>,
    mesh_server: Option<String>,
}
async fn board_cfg_set(Json(c): Json<BoardCfg>) -> Res {
    board::save_config(&c.server, &c.token, c.via_pi, c.mesh_server.as_deref()).map_err(bad)?;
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
    station_update().await.map(|m| Json(json!({"ok": true, "msg": m}))).map_err(bad)
}

async fn station_update() -> Result<String, String> {
    let url = "https://github.com/L8teNever/ida-speaker/releases/download/pi-latest/pi-station-aarch64";
    let bytes = reqwest::get(url).await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() < 1_000_000 {
        return Err("Datei zu klein".into());
    }
    let tmp = "/usr/local/bin/pi-station.new";
    std::fs::write(tmp, &bytes).map_err(|e| e.to_string())?;
    sys::run("chmod", &["755", tmp]).await?;
    std::fs::rename(tmp, "/usr/local/bin/pi-station").map_err(|e| e.to_string())?;
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = sys::run("systemctl", &["restart", "pi-station"]).await;
    });
    Ok("Aktualisiert, startet neu".into())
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
    tokio::task::spawn_blocking(move || board::ask(m, "set", Duration::from_secs(5))).await.map_err(|e| bad(e.to_string()))?.map(Json).map_err(bad)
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
    start_flash(&app, f.tag, f.erase).map_err(|e| err(StatusCode::CONFLICT, e))?;
    Ok(Json(json!({"ok": true})))
}

/// Flashen im Hintergrund starten (Fortschritt in `job`)
fn start_flash(app: &App, tag: String, erase: bool) -> Result<(), String> {
    {
        let mut a = app.lock().unwrap();
        if a.job_running {
            return Err("Es läuft schon ein Vorgang".into());
        }
        a.job_running = true;
        a.job.clear();
    }
    let app2 = app.clone();
    tokio::spawn(async move {
        let log = |m: String| app2.lock().unwrap().job.push(m);
        let r = board::flash(&tag, erase, log).await;
        let mut a = app2.lock().unwrap();
        match r {
            Ok(()) => a.job.push("OK".into()),
            Err(e) => a.job.push(format!("FEHLER: {e}")),
        }
        a.job_running = false;
    });
    Ok(())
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
    Json(
        json!({"state": cur.as_ref().map(|c| c.mode.clone()).unwrap_or_else(|| "idle".into()), "timer": timer, "from_board": a.ring.as_ref().is_some_and(|r| r.until > now), "room": a.room}),
    )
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
    set_room(&app, &r.room).map_err(bad)?;
    Ok(Json(json!({"ok": true})))
}

fn set_room(app: &App, room: &str) -> Result<(), String> {
    let room = room.trim().to_string();
    let _ = std::fs::create_dir_all("/etc/ida");
    std::fs::write("/etc/ida/room", &room).map_err(|e| e.to_string())?;
    app.lock().unwrap().room = room;
    board::reprovision(); // das Board bekommt den neuen Raum
    Ok(())
}

async fn reboot() -> Res {
    sys::run("systemctl", &["reboot"]).await.map(|_| Json(json!({"ok": true}))).map_err(bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nachtmodus() {
        assert!(is_night(22) && is_night(23) && is_night(0) && is_night(6));
        assert!(!is_night(7) && !is_night(12) && !is_night(21));
        let now = Instant::now();
        let unix = 1_000_000;
        assert!(screen_on(false, false, false, None, None, now, unix), "tagsüber an");
        assert!(!screen_on(true, false, false, None, None, now, unix), "nachts aus");
        assert!(screen_on(true, true, false, None, None, now, unix), "nachts an, wenn es klingelt");
        assert!(screen_on(true, false, false, Some(now + TOUCH_ON), None, now, unix), "nach Antippen an");
        assert!(!screen_on(true, false, false, Some(now), None, now + Duration::from_secs(1), unix), "5 Minuten vorbei");
        assert!(screen_on(true, false, false, None, Some(unix + 60), now, unix), "IDA: an bis …");
        assert!(!screen_on(true, false, false, None, Some(unix - 1), now, unix), "IDA-Zeit abgelaufen");
        assert!(!screen_on(false, false, true, None, None, now, unix), "Routine: Display aus, auch tagsüber");
        assert!(!screen_on(false, false, true, None, Some(unix + 60), now, unix), "aus bleibt aus");
        assert!(screen_on(false, true, true, None, None, now, unix), "aber an, wenn es klingelt");
        assert!(screen_on(false, false, true, Some(now + TOUCH_ON), None, now, unix), "und nach Antippen");
    }

    #[test]
    fn spotify_screen_und_antippen() {
        let app: App = Arc::new(Mutex::new(Inner::default()));
        let m = json!({"type": "media", "running": true, "playing": true, "track": "Lied", "artist": "A",
                       "cover": "", "duration_ms": 200_000, "position_ms": 10_000});
        on_station_msg(&app, &m);
        let now = Instant::now();
        app.lock().unwrap().pager.cur = pages::PageId::Media; // Spotify-Seite steht
        let got = app.lock().unwrap().media.clone().unwrap();
        assert!(media_shown(&got, now));
        assert!(got.position(now + Duration::from_secs(5)) >= 15_000, "Zeit läuft weiter, solange es spielt");
        assert_eq!(got.position(now + Duration::from_secs(999)), 200_000, "nie über das Ende");
        // nachts, Display aus: der erste Tipp weckt nur, drückt keinen Knopf
        let l = screen::layout(800, 480);
        for bx in l.btn_x {
            assert_eq!(menu::volume_corner(800, 480, bx, l.btn_y), None, "Knöpfe liegen nicht in den Lautstärke-Ecken");
        }
        let tap = touch::Tap { x: l.btn_x[1], y: l.btn_y };
        on_tap(&app, tap, 800, 480, false, true);
        {
            let a = app.lock().unwrap();
            assert!(a.touch_until.is_some());
            assert!(a.media.as_ref().unwrap().playing, "Wecken pausiert nicht");
        }
        on_tap(&app, tap, 800, 480, true, true);
        assert!(!app.lock().unwrap().media.as_ref().unwrap().playing, "zweiter Tipp: Pause");
        // Ecken rechts: Lautstärke, kein Spotify-Knopf
        on_tap(&app, touch::Tap { x: 790.0, y: 470.0 }, 800, 480, true, true);
        on_tap(&app, touch::Tap { x: 790.0, y: 10.0 }, 800, 480, true, true);
        assert!(!app.lock().unwrap().media.as_ref().unwrap().playing, "Lautstärke-Ecken schalten nicht um");
        // andere Seite (oder beim Wischen): Spotify-Knöpfe gelten nicht
        app.lock().unwrap().pager.cur = pages::PageId::Clock;
        on_tap(&app, tap, 800, 480, true, true);
        assert!(!app.lock().unwrap().media.as_ref().unwrap().playing, "auf der Uhr pausiert Antippen nicht");
        app.lock().unwrap().pager.cur = pages::PageId::Media;
        // pausiert bleibt der Screen eine Weile, dann wieder die Uhr
        let mut p = app.lock().unwrap().media.clone().unwrap();
        assert!(media_shown(&p, now + Duration::from_secs(60)));
        p.changed = now - MEDIA_PAUSED_KEEP - Duration::from_secs(1);
        assert!(!media_shown(&p, now));
        // IDA: an bis …, und wieder normal
        on_station_msg(&app, &json!({"type": "display", "until": unix_now() + 600}));
        assert!(app.lock().unwrap().ai_until.is_some());
        on_station_msg(&app, &json!({"type": "display", "until": 0}));
        let mut a = app.lock().unwrap();
        assert!(a.ai_until.is_none() && a.touch_until.is_none());
        drop(a);
        on_station_msg(&app, &json!({"type": "display", "page": "timer"}));
        a = app.lock().unwrap();
        assert_eq!(a.page_req.as_deref(), Some("timer"));
        assert!(a.touch_until.is_some(), "weckt das Display");
        drop(a);
        // Routine: Display aus, dann wieder an
        on_station_msg(&app, &json!({"type": "screen", "on": false}));
        a = app.lock().unwrap();
        assert!(a.screen_off && a.touch_until.is_none());
        drop(a);
        on_station_msg(&app, &json!({"type": "screen", "on": true}));
        assert!(!app.lock().unwrap().screen_off);
    }

    #[test]
    fn lautstaerke_anzeige() {
        let app: App = Arc::new(Mutex::new(Inner::default()));
        // welcome merkt sich den Wert, zeigt aber nichts
        on_station_msg(&app, &json!({"type": "welcome", "room": "simon", "volume": 40}));
        {
            let a = app.lock().unwrap();
            assert_eq!(a.volume, Some(40));
            assert!(a.volume_at.is_none());
        }
        // Ecke rechts oben: sofort +10 und Anzeige an
        on_tap(&app, touch::Tap { x: 790.0, y: 10.0 }, 800, 480, true, false);
        {
            let a = app.lock().unwrap();
            assert_eq!(a.volume, Some(50));
            assert!(a.volume_at.is_some());
        }
        // Bestätigung bzw. Änderung von woanders (IDA, Board-Taste)
        on_station_msg(&app, &json!({"type": "volume", "value": 100}));
        on_tap(&app, touch::Tap { x: 790.0, y: 10.0 }, 800, 480, true, false);
        assert_eq!(app.lock().unwrap().volume, Some(100), "nie über 100");
        // auf dem Kalender ist oben rechts der Knopf „nächste Woche“, nicht lauter
        app.lock().unwrap().pager.cur = pages::PageId::Calendar;
        app.lock().unwrap().volume = Some(50);
        on_tap(&app, touch::Tap { x: 790.0, y: 30.0 }, 800, 480, true, false);
        {
            let a = app.lock().unwrap();
            assert_eq!((a.volume, a.cal.week), (Some(50), 1), "Woche weiter, Lautstärke bleibt");
        }
        app.lock().unwrap().pager.cur = pages::PageId::Clock;
        // Gedrückthalten: erst nach HOLD_START, dann alle HOLD_REPEAT ein Schritt, höchstens HOLD_MAX
        let t0 = Instant::now();
        let mut p = VolPress::new(1, t0);
        assert!(!p.due(t0 + Duration::from_millis(300)), "kurz: noch nichts (das macht das Antippen)");
        assert!(p.due(t0 + HOLD_START));
        assert!(!p.due(t0 + HOLD_START + Duration::from_millis(50)));
        assert!(p.due(t0 + HOLD_START + HOLD_REPEAT));
        let mut t = t0 + HOLD_START + HOLD_REPEAT;
        for _ in 0..30 {
            t += HOLD_REPEAT;
            p.due(t);
        }
        assert_eq!(p.steps, HOLD_MAX);
        // schon zu sehen: nochmal lauter gleitet nicht neu herein, sondern bleibt voll da
        let now = Instant::now();
        let shown = now - Duration::from_millis(1000);
        assert_eq!(volume_alpha(now.saturating_duration_since(show_volume(Some(shown), now))), 1.0);
        assert_eq!(volume_alpha(now.saturating_duration_since(show_volume(None, now))), 0.0, "neu: gleitet herein");
        // Ein- und Ausblenden
        assert_eq!(volume_alpha(Duration::ZERO), 0.0);
        assert!(volume_alpha(Duration::from_millis(80)) > 0.3);
        assert_eq!(volume_alpha(Duration::from_millis(1000)), 1.0);
        assert!(volume_alpha(Duration::from_millis(1900)) < 0.5);
        assert_eq!(volume_alpha(VOLUME_SHOW), 0.0);
    }

    #[test]
    fn songtext_abgleich() {
        assert_eq!(sync_value(vec![310, 290, 300]), Some(300), "drei dichte Werte: der mittlere");
        assert_eq!(sync_value(vec![300, 1900, 320]), Some(310), "Ausreißer zählt nicht");
        assert_eq!(sync_value(vec![100, 900]), None);
        assert_eq!(sync_value(vec![300]), None, "einmal reicht nicht");
        let now = Instant::now();
        let mut m = Media { running: true, playing: true, track: "L".into(), artist: String::new(), cover: String::new(), context: String::new(), duration_ms: 0, position_ms: 10_000, lag_ms: 200, at: now, changed: now };
        assert_eq!(m.heard(now, 250), 9_550);
        assert_eq!(m.heard(now, 20_000), 0);
        m.playing = false;
        assert_eq!(m.heard(now, 250), 10_000, "pausiert: nichts abziehen");
    }

    #[test]
    fn hallo_und_abschied_ablauf() {
        let t0 = Instant::now();
        let (mut lit, mut greet) = (false, None);
        // Start im Dunkeln: sofort aus, kein Abschied
        assert_eq!(step_greet(&mut lit, &mut greet, false, false, t0), DisplayPhase::Off);
        assert!(!lit);
        // Display geht an: erst Hallo, danach normal
        assert!(matches!(step_greet(&mut lit, &mut greet, true, false, t0), DisplayPhase::Greet(screen::Greet::Hello, p) if p == 0.0));
        assert!(lit);
        assert!(matches!(step_greet(&mut lit, &mut greet, true, false, t0 + Duration::from_millis(500)), DisplayPhase::Greet(screen::Greet::Hello, p) if p > 0.2 && p < 0.8));
        assert_eq!(step_greet(&mut lit, &mut greet, true, false, t0 + Duration::from_secs(2)), DisplayPhase::Normal);
        // Display geht aus: erst Abschied, danach wirklich aus
        let t1 = t0 + Duration::from_secs(5);
        assert!(matches!(step_greet(&mut lit, &mut greet, false, false, t1), DisplayPhase::Greet(screen::Greet::Bye, p) if p == 0.0));
        assert!(lit, "während des Abschieds bleibt die Beleuchtung noch an");
        assert_eq!(step_greet(&mut lit, &mut greet, false, false, t1 + Duration::from_secs(2)), DisplayPhase::Off);
        assert!(!lit);
        // Klingeln beim Aufwachen: kein Hallo davor
        let t2 = t1 + Duration::from_secs(5);
        assert_eq!(step_greet(&mut lit, &mut greet, true, true, t2), DisplayPhase::Normal);
        assert!(lit && greet.is_none());
        // Während des Abschieds wieder an (z. B. angetippt): bricht sofort ab
        assert!(matches!(step_greet(&mut lit, &mut greet, false, false, t2), DisplayPhase::Greet(screen::Greet::Bye, _)));
        assert_eq!(step_greet(&mut lit, &mut greet, true, false, t2 + Duration::from_millis(300)), DisplayPhase::Normal);
    }

}
