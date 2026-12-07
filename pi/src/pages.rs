//! Seiten am Display: Uhr, Timer (solange einer läuft) und Spotify (solange es spielt). Unten in der Mitte ein Punkt
//! pro Seite; zwischen den Seiten wischt man waagrecht, sie gleiten weich mit dem Finger und rasten ein.
//! Kommt etwas Neues (Musik startet, Timer startet), springt das Display von selbst dorthin. Der Timer gibt nach
//! `AUTO_RETURN` wieder an Spotify zurück, wenn vorher Spotify zu sehen war; sonst bleibt er stehen.
//! Hier wird nur gerechnet; gezeichnet wird in main.rs (je Seite ein eigener Renderer, `Renderer::compose`).

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PageId {
    #[default]
    Clock,
    ClockWeather,
    Weather,
    Timer,
    Media,
    Lyrics,
    Calendar,
    Home,
}

/// Von IDA auf eine Seite gestellt („zeig Spotify“, „wie lange läuft der Timer“): so lange bleibt sie, dann zurück
pub const REMOTE_RETURN: Duration = Duration::from_secs(90);

impl PageId {
    /// Seitenname aus dem Befehl von IDA (`display.page`)
    pub fn from_name(n: &str) -> Option<PageId> {
        match n.trim().to_lowercase().as_str() {
            "clock" | "uhr" => Some(PageId::Clock),
            "timer" => Some(PageId::Timer),
            "media" | "spotify" | "musik" => Some(PageId::Media),
            "lyrics" | "songtext" | "text" => Some(PageId::Lyrics),
            "calendar" | "kalender" => Some(PageId::Calendar),
            "clockweather" | "uhrwetter" => Some(PageId::ClockWeather),
            "weather" | "wetter" => Some(PageId::Weather),
            "home" | "smarthome" => Some(PageId::Home),
            _ => None,
        }
    }
}

/// Nach so langer Zeit ohne Antippen geht ein von selbst geöffneter Timer zurück zur Seite davor
pub const AUTO_RETURN: Duration = Duration::from_secs(90);
/// So lange gleitet eine Seite ins Ziel
pub const SLIDE: Duration = Duration::from_millis(280);
/// Ab diesem Anteil der Breite (oder schnell geschnippt) geht es zur Nachbarseite
const SNAP_FRAC: f32 = 0.25;
const FLICK: f32 = 0.45; // Pixel pro Millisekunde

/// Welche Seiten es gerade gibt, in fester Reihenfolge
pub fn list(timer: bool, media: bool) -> Vec<PageId> {
    let mut v = vec![PageId::Clock, PageId::ClockWeather, PageId::Weather];
    if timer {
        v.push(PageId::Timer);
    }
    // Spotify gibt es immer (von dort lässt sich Musik starten), den Songtext nur, solange ein Lied da ist
    v.push(PageId::Media);
    if media {
        v.push(PageId::Lyrics);
    }
    v.push(PageId::Calendar);
    v.push(PageId::Home);
    v
}

fn ease_out(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

#[derive(Clone, Debug, Default)]
pub struct Pager {
    /// Seite, auf der das Display steht (oder in die es gerade gleitet)
    pub cur: PageId,
    /// Gleiten: Versatz in Seiten beim Start (relativ zu `cur`) und Startzeit
    slide: Option<(f32, Instant)>,
    /// Ziehen mit dem Finger: Weg in Pixeln
    drag: Option<f32>,
    /// Von selbst geöffnet: dann zurück zu dieser Seite, sobald die Zeit um ist
    pub return_to: Option<(PageId, Instant)>,
    /// Seiten beim letzten Mal (um neue zu erkennen)
    last: Vec<PageId>,
}

impl Pager {
    fn idx(list: &[PageId], p: PageId) -> f32 {
        list.iter().position(|&x| x == p).unwrap_or(0) as f32
    }

    /// Versatz zur aktuellen Seite in Seiten (0 = genau drauf, positiv = Richtung nächster Seite)
    fn offset(&self, list: &[PageId], w: usize, now: Instant) -> f32 {
        if let Some(dx) = self.drag {
            let i = Self::idx(list, self.cur);
            let raw = -dx / w.max(1) as f32;
            // am Anfang und Ende gibt es nach, statt weiterzugehen
            let max = list.len().saturating_sub(1) as f32 - i;
            let min = -i;
            return if raw > max {
                max + (raw - max) * 0.3
            } else if raw < min {
                min + (raw - min) * 0.3
            } else {
                raw
            };
        }
        match self.slide {
            Some((from, t0)) => from * (1.0 - ease_out(now.saturating_duration_since(t0).as_secs_f32() / SLIDE.as_secs_f32())),
            None => 0.0,
        }
    }

    /// Sichtbare Stelle (0 = erste Seite; 1.5 = halb zwischen zweiter und dritter)
    pub fn pos(&self, list: &[PageId], w: usize, now: Instant) -> f32 {
        Self::idx(list, self.cur) + self.offset(list, w, now)
    }

    /// Bewegt sich gerade etwas (dann schneller zeichnen)?
    pub fn moving(&self, now: Instant) -> bool {
        self.drag.is_some() || self.slide.is_some_and(|(_, t0)| now.saturating_duration_since(t0) < SLIDE)
    }

    /// Steht das Display ruhig auf dieser Seite? (Dann gelten Knöpfe auf ihr.)
    pub fn resting_on(&self, p: PageId, now: Instant) -> bool {
        self.cur == p && !self.moving(now)
    }

    /// Weich zu einer Seite gleiten
    pub fn go(&mut self, list: &[PageId], to: PageId, w: usize, now: Instant) {
        if !list.contains(&to) {
            return;
        }
        let from = self.pos(list, w, now) - Self::idx(list, to);
        self.cur = to;
        self.drag = None;
        self.slide = (from.abs() > 0.001).then_some((from, now));
    }

    /// IDA zeigt eine Seite: hin gleiten und nach `REMOTE_RETURN` ohne Antippen zurück zur Seite davor
    /// (nicht, wenn es keine andere Seite davor gab). Gibt es die Seite nicht, passiert nichts (false).
    pub fn show(&mut self, list: &[PageId], to: PageId, w: usize, now: Instant) -> bool {
        if !list.contains(&to) {
            return false;
        }
        let before = self.cur;
        // schon eine IDA-Seite offen: zurück geht es weiter zur ursprünglichen
        let back = self.return_to.map(|(p, _)| p).unwrap_or(before);
        self.go(list, to, w, now);
        self.return_to = (back != to).then_some((back, now + REMOTE_RETURN));
        true
    }

    /// Jedes Bild: auf neue und verschwundene Seiten reagieren, von selbst zurückgehen.
    pub fn update(&mut self, list: &[PageId], w: usize, now: Instant) {
        if self.slide.is_some() && !self.moving(now) {
            self.slide = None;
        }
        let fresh = |p: PageId| list.contains(&p) && !self.last.contains(&p);
        // Musik kommt oder geht: zu erkennen an der Songtext-Seite
        let gone = self.last.contains(&PageId::Lyrics) && !list.contains(&PageId::Lyrics);
        if fresh(PageId::Lyrics) {
            self.return_to = None;
            self.go(list, PageId::Media, w, now);
        } else if fresh(PageId::Timer) {
            // vorher Spotify: später wieder dorthin; sonst bleibt der Timer stehen
            self.return_to = matches!(self.cur, PageId::Media | PageId::Lyrics).then_some((self.cur, now + AUTO_RETURN));
            self.go(list, PageId::Timer, w, now);
        }
        if !list.contains(&self.cur) {
            // Seite ist weg (Timer abgelaufen, Songtext ohne Lied): mit Musik zu Spotify, vom Songtext auch, sonst zur Uhr
            let to = if list.contains(&PageId::Lyrics) || self.cur == PageId::Lyrics { PageId::Media } else { PageId::Clock };
            let from = if Self::idx(&self.last, self.cur) > Self::idx(list, to) { 1.0 } else { -1.0 };
            self.cur = to;
            self.drag = None;
            self.slide = Some((from * 0.6, now));
            self.return_to = None;
        }
        // Musik ist aus und die Spotify-Seite steht noch da: nach einer Weile zurück zur Uhr
        if gone && self.cur == PageId::Media {
            self.return_to = Some((PageId::Clock, now + AUTO_RETURN));
        }
        if let Some((to, at)) = self.return_to
            && now >= at
            && self.drag.is_none()
        {
            self.return_to = None;
            if list.contains(&to) {
                self.go(list, to, w, now);
            }
        }
        self.last = list.to_vec();
    }

    /// Antippen oder Wischen: von selbst zurückgehen erst nach der vollen Zeit ab jetzt
    pub fn touched(&mut self, now: Instant) {
        if let Some((_, at)) = self.return_to.as_mut() {
            *at = now + AUTO_RETURN;
        }
    }

    /// Finger zieht: Weg seit dem Aufsetzen in Pixeln
    pub fn drag(&mut self, list: &[PageId], dx: f32, w: usize, now: Instant) {
        if self.drag.is_none() {
            // läuft noch eine Animation, dort weitermachen, wo sie gerade ist
            let off = self.offset(list, w, now);
            if off.abs() > 0.001 {
                let i = (Self::idx(list, self.cur) + off).round().clamp(0.0, list.len().saturating_sub(1) as f32) as usize;
                self.cur = list[i];
            }
            self.slide = None;
        }
        self.drag = Some(dx);
        self.return_to = None; // selbst gewählt: bleibt so
    }

    /// Finger hebt ab: zur Nachbarseite, wenn weit genug oder schnell gewischt, sonst zurück
    pub fn release(&mut self, list: &[PageId], dx: f32, vx: f32, w: usize, now: Instant) {
        self.drag = Some(dx);
        let i = Self::idx(list, self.cur) as i64;
        let step = if dx < -(w as f32) * SNAP_FRAC || (vx < -FLICK && dx < 0.0) {
            1
        } else if dx > w as f32 * SNAP_FRAC || (vx > FLICK && dx > 0.0) {
            -1
        } else {
            0
        };
        let to = (i + step).clamp(0, list.len() as i64 - 1) as usize;
        let from = self.pos(list, w, now) - to as f32;
        self.drag = None;
        self.cur = list[to];
        self.slide = (from.abs() > 0.001).then_some((from, now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 800;

    fn settle(p: &mut Pager, l: &[PageId], t: Instant) -> Instant {
        let t = t + SLIDE + Duration::from_millis(10);
        p.update(l, W, t);
        t
    }

    #[test]
    fn seitenliste() {
        assert_eq!(list(false, false), vec![PageId::Clock, PageId::ClockWeather, PageId::Weather, PageId::Media, PageId::Calendar, PageId::Home], "Spotify gibt es auch ohne Musik");
        assert_eq!(list(true, true), vec![PageId::Clock, PageId::ClockWeather, PageId::Weather, PageId::Timer, PageId::Media, PageId::Lyrics, PageId::Calendar, PageId::Home]);
        assert_eq!(list(false, true), vec![PageId::Clock, PageId::ClockWeather, PageId::Weather, PageId::Media, PageId::Lyrics, PageId::Calendar, PageId::Home]);
    }

    #[test]
    fn wischen_und_einrasten() {
        let now = Instant::now();
        // feste Liste: hier geht es nur um die Gesten
        let l = vec![PageId::Clock, PageId::Timer, PageId::Media, PageId::Lyrics, PageId::Calendar, PageId::Home];
        let mut p = Pager { cur: PageId::Clock, last: l.clone(), ..Default::default() };
        // kurz gezogen: zurück auf die Uhr
        p.drag(&l, -100.0, W, now);
        assert!((p.pos(&l, W, now) - 0.125).abs() < 0.001, "folgt dem Finger");
        p.release(&l, -100.0, -0.1, W, now);
        assert_eq!(p.cur, PageId::Clock);
        assert!(p.moving(now) && p.pos(&l, W, now) > 0.1, "gleitet zurück, springt nicht");
        let t = settle(&mut p, &l, now);
        assert_eq!(p.pos(&l, W, t), 0.0);
        // weit gezogen: nächste Seite
        p.drag(&l, -300.0, W, t);
        p.release(&l, -300.0, -0.1, W, t);
        assert_eq!(p.cur, PageId::Timer);
        assert!((p.pos(&l, W, t) - 0.375).abs() < 0.001, "startet dort, wo der Finger war");
        let mid = p.pos(&l, W, t + SLIDE / 2);
        assert!(mid > 0.375 && mid < 1.0, "gleitet: {mid}");
        let t = settle(&mut p, &l, t);
        assert!(p.resting_on(PageId::Timer, t));
        // kurz, aber schnell geschnippt: nächste Seite
        p.drag(&l, -60.0, W, t);
        p.release(&l, -60.0, -1.2, W, t);
        assert_eq!(p.cur, PageId::Media);
        let t = settle(&mut p, &l, t);
        // weiter zum Songtext
        p.drag(&l, -300.0, W, t);
        p.release(&l, -300.0, -0.1, W, t);
        assert_eq!(p.cur, PageId::Lyrics);
        let t = settle(&mut p, &l, t);
        p.drag(&l, -300.0, W, t);
        p.release(&l, -300.0, -0.1, W, t);
        assert_eq!(p.cur, PageId::Calendar);
        let t = settle(&mut p, &l, t);
        p.drag(&l, -300.0, W, t);
        p.release(&l, -300.0, -0.1, W, t);
        assert_eq!(p.cur, PageId::Home);
        let t = settle(&mut p, &l, t);
        // am Ende geht es nicht weiter, gibt nur nach
        p.drag(&l, -400.0, W, t);
        let pos = p.pos(&l, W, t);
        assert!(pos > 5.0 && pos < 5.2, "gibt nach: {pos}");
        p.release(&l, -400.0, -2.0, W, t);
        assert_eq!(p.cur, PageId::Home);
        // nach rechts zurück
        let t = settle(&mut p, &l, t);
        p.drag(&l, 500.0, W, t);
        p.release(&l, 500.0, 0.5, W, t);
        assert_eq!(p.cur, PageId::Calendar);
    }

    #[test]
    fn ida_zeigt_seite_und_geht_zurueck() {
        let now = Instant::now();
        let l = list(true, true);
        let mut p = Pager { cur: PageId::Media, last: l.clone(), ..Default::default() };
        assert!(!p.show(&list(false, true), PageId::Timer, W, now), "ohne Timer keine Timer-Seite");
        assert_eq!(p.cur, PageId::Media);
        assert!(p.show(&l, PageId::Timer, W, now));
        assert_eq!(p.cur, PageId::Timer);
        p.update(&l, W, now + REMOTE_RETURN - Duration::from_secs(1));
        assert_eq!(p.cur, PageId::Timer);
        p.update(&l, W, now + REMOTE_RETURN + Duration::from_secs(1));
        assert_eq!(p.cur, PageId::Media, "nach 90 s zurück zu Spotify");
        // auf der gleichen Seite: nichts zu tun
        let mut q = Pager { cur: PageId::Clock, last: l.clone(), ..Default::default() };
        assert!(q.show(&l, PageId::Clock, W, now));
        assert!(q.return_to.is_none());
        assert_eq!(PageId::from_name("Spotify"), Some(PageId::Media));
        assert_eq!(PageId::from_name("nix"), None);
    }

    #[test]
    fn musik_aus_spotify_bleibt_erst() {
        let now = Instant::now();
        let mut p = Pager::default();
        p.update(&list(false, false), W, now);
        assert_eq!(p.cur, PageId::Clock, "ohne Musik kein Sprung zu Spotify");
        let an = list(false, true);
        p.update(&an, W, now);
        assert_eq!(p.cur, PageId::Media);
        let aus = list(false, false);
        p.update(&aus, W, now);
        assert_eq!(p.cur, PageId::Media);
        p.update(&aus, W, now + AUTO_RETURN + Duration::from_secs(1));
        assert_eq!(p.cur, PageId::Clock, "später zurück zur Uhr");
        // selbst hingewischt ohne Musik: bleibt
        let spaeter = now + AUTO_RETURN * 2;
        p.update(&aus, W, spaeter);
        p.drag(&aus, -300.0, W, spaeter);
        p.release(&aus, -300.0, 0.0, W, spaeter);
        p.update(&aus, W, now + AUTO_RETURN * 4);
        assert_eq!(p.cur, PageId::ClockWeather, "neben der Uhr");
    }

    #[test]
    fn neue_seiten_und_zurueck() {
        let now = Instant::now();
        let mut p = Pager::default();
        p.update(&list(false, false), W, now);
        assert_eq!(p.cur, PageId::Clock);
        // Musik startet: hin zu Spotify
        let l = list(false, true);
        p.update(&l, W, now);
        assert_eq!(p.cur, PageId::Media);
        let t = settle(&mut p, &l, now);
        // Timer startet: hin zum Timer, nach AUTO_RETURN zurück zu Spotify
        let l = list(true, true);
        p.update(&l, W, t);
        assert_eq!(p.cur, PageId::Timer);
        p.update(&l, W, t + AUTO_RETURN - Duration::from_secs(1));
        assert_eq!(p.cur, PageId::Timer);
        p.touched(t + Duration::from_secs(30));
        p.update(&l, W, t + AUTO_RETURN + Duration::from_secs(1));
        assert_eq!(p.cur, PageId::Timer, "Antippen verlängert");
        p.update(&l, W, t + Duration::from_secs(30) + AUTO_RETURN + Duration::from_secs(1));
        assert_eq!(p.cur, PageId::Media);
        // Timer ohne Musik: bleibt stehen
        let mut q = Pager::default();
        q.update(&list(false, false), W, now);
        let l = list(true, false);
        q.update(&l, W, now);
        assert_eq!(q.cur, PageId::Timer);
        q.update(&l, W, now + AUTO_RETURN * 3);
        assert_eq!(q.cur, PageId::Timer);
        // Timer läuft ab: zurück zur Uhr
        let l = list(false, false);
        q.update(&l, W, now + AUTO_RETURN * 4);
        assert_eq!(q.cur, PageId::Clock);
        // selbst gewischt: kein Zurück
        let mut r = Pager::default();
        r.update(&list(false, true), W, now);
        let l = list(true, true);
        r.update(&l, W, now);
        assert_eq!(r.cur, PageId::Timer);
        r.drag(&l, 300.0, W, now);
        r.release(&l, 300.0, 0.0, W, now);
        assert_eq!(r.cur, PageId::Clock);
        r.update(&l, W, now + AUTO_RETURN * 2);
        assert_eq!(r.cur, PageId::Clock);
    }
}
