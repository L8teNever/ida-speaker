//! Display ohne Browser: zeichnet die Uhr und das Rand-Leuchten selbst in den Framebuffer (/dev/fb0, KMS-Emulation).
//! Farben und Takte folgen dem LED-Ring der Firmware (firmware/main/main.c).
//! Uhr im Stil von Android (Material 3 Expressive): Google Sans Flex, gerundet und kräftig, weiß auf Schwarz.
//! Die Schriften sind feste Ausschnitte der variablen Schrift (assets/, Lizenz OFL in GoogleSansFlex-OFL.txt).

use crate::card::Card;
use crate::weather::{Icon, Now, Slot};
use std::f32::consts::PI;

const FONT_CLOCK: &[u8] = include_bytes!("../assets/GoogleSansFlex-clock.ttf");
const FONT_TEXT: &[u8] = include_bytes!("../assets/GoogleSansFlex-text.ttf");
/// Für Titel und Künstler: ganze europäische Zeichen (Latin-1 und Latin Extended-A), gerundet, halbfett
const FONT_MEDIA: &[u8] = include_bytes!("../assets/GoogleSansFlex-media.ttf");

/// Glanz-Breite des Rand-Leuchtens in Pixeln (von außen nach innen)
const GLOW: f32 = 64.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Idle,
    Connecting,
    Listening,
    Speech,
    Thinking,
    Talking,
    Ringing,
    Muted,
    Offline,
    Setup,
}

impl Mode {
    pub fn parse(s: &str) -> Mode {
        match s {
            "connecting" => Mode::Connecting,
            "listening" => Mode::Listening,
            "speech" => Mode::Speech,
            "thinking" => Mode::Thinking,
            "talking" => Mode::Talking,
            "ringing" => Mode::Ringing,
            "muted" => Mode::Muted,
            "offline" => Mode::Offline,
            "setup" => Mode::Setup,
            _ => Mode::Idle,
        }
    }
}

/// Kurze Begrüßung beim Einschalten und Abschied beim Ausschalten des Displays
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Greet {
    Hello,
    Bye,
}

impl Greet {
    pub fn duration(self) -> std::time::Duration {
        std::time::Duration::from_millis(match self {
            Greet::Hello => 1400,
            Greet::Bye => 1500,
        })
    }

    /// Hintergrundbeleuchtung sanft hoch- bzw. herunterfahren (1..=`target` %)
    pub fn backlight(self, p: f32, target: u32) -> u32 {
        let t = target.clamp(1, 100) as f32;
        let k = match self {
            Greet::Hello => smoothstep(0.0, 0.25, p),
            Greet::Bye => 1.0 - smoothstep(0.60, 1.0, p),
        };
        (1.0 + (t - 1.0) * k).round().clamp(1.0, 100.0) as u32
    }
}

/// Cover eines Lieds, schon dekodiert (0x00RRGGBB)
pub struct Cover {
    pub url: String,
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

/// Was der Spotify-Screen zeigt
pub struct LyricsView<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub clock: &'a str,
    pub lines: &'a [(u64, String)],
    /// Zeile, die gerade dran ist (nur mit Zeitmarken)
    pub cur: Option<usize>,
    pub synced: bool,
    /// Meldung statt Text („Suche Songtext …“, „Kein Songtext gefunden“); leer = Text zeigen
    pub status: &'a str,
}

/// Wochenübersicht: Zeilen (Tag, Termine, ist heute)
pub struct WeekView<'a> {
    pub title: &'a str,
    pub rows: &'a [(String, String, bool)],
    /// Meldung unter der Überschrift (lädt, Fehler); leer = nichts
    pub status: &'a str,
}

/// Was auf der Wochenseite angetippt wurde
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WeekHit {
    Prev,
    Next,
    Day(usize),
}

const WEEK_TOP: f32 = 76.0;

fn week_row(h: usize) -> f32 {
    (h as f32 - WEEK_TOP - 52.0) / 7.0
}

/// Kopfzeile der Seiten (Kalender, Aufgaben): überall gleich, ein Knopf ganz links, einer ganz rechts.
/// Dort hat der Knopf Vorrang vor der Ecke für lauter (siehe `in_head`).
const HEAD_X: f32 = 18.0;
const HEAD_Y: f32 = 14.0;
const HEAD_H: f32 = 52.0;

fn head_left(bw: f32) -> (f32, f32, f32, f32) {
    (HEAD_X, HEAD_Y, bw, HEAD_H)
}

fn head_right(w: usize, bw: f32) -> (f32, f32, f32, f32) {
    (w as f32 - HEAD_X - bw, HEAD_Y, bw, HEAD_H)
}

/// Liegt das Antippen in der Kopfzeile? (dann gehört es der Seite, nicht der Lautstärke-Ecke)
pub fn in_head(y: f32) -> bool {
    y < HEAD_Y + HEAD_H + 8.0
}

/// Icon in einem Knopf der Kopfzeile (aus Formen, die Schrift hat keine Symbole)
#[derive(Clone, Copy, PartialEq)]
enum HeadIcon {
    Prev,
    Next,
    Plus,
    Mic,
}

/// Pfeile der Wochenseite: ganz links und ganz rechts: (x, y, Breite, Höhe)
fn week_arrows(w: usize) -> [(f32, f32, f32, f32); 2] {
    [head_left(HEAD_H), head_right(w, HEAD_H)]
}

pub fn week_hit(w: usize, h: usize, x: f32, y: f32) -> Option<WeekHit> {
    let [prev, next] = week_arrows(w);
    let on = |(bx, by, bw, bh): (f32, f32, f32, f32)| x >= bx - 10.0 && x <= bx + bw + 10.0 && y >= by - 10.0 && y <= by + bh + 6.0;
    if on(prev) {
        return Some(WeekHit::Prev);
    }
    if on(next) {
        return Some(WeekHit::Next);
    }
    let row = week_row(h);
    (y >= WEEK_TOP && y < WEEK_TOP + 7.0 * row).then(|| WeekHit::Day(((y - WEEK_TOP) / row) as usize))
}

/// Favoriten-Seite: Kacheln (Name, Zustand, an)
pub struct HomeView<'a> {
    pub tiles: &'a [(String, String, bool)],
    pub status: &'a str,
}

/// Höchstens so viele Kacheln (3 × 3); sie enden über den Ecken für Menü und Lautstärke
pub const TILES: usize = 9;

fn tile_rect(w: usize, h: usize, i: usize) -> (f32, f32, f32, f32) {
    let (tw, th) = ((w as f32 - 60.0) / 3.0, (h as f32 - 76.0 - 124.0) / 3.0);
    (30.0 + (i % 3) as f32 * tw + 4.0, 76.0 + (i / 3) as f32 * th + 4.0, tw - 8.0, th - 8.0)
}

/// Welche Favoriten-Kachel liegt dort? (Geräte und Reihenfolge stellt man in den Einstellungen unter „Smart Home“)
pub fn home_hit(w: usize, h: usize, x: f32, y: f32, n: usize) -> Option<usize> {
    let on = |(bx, by, bw, bh): (f32, f32, f32, f32)| x >= bx && x < bx + bw && y >= by && y < by + bh;
    (0..n.min(TILES)).find(|&i| on(tile_rect(w, h, i)))
}

/// Aufgaben-Seite: Zeilen (Titel, Frist/Priorität, abgehakt), Anzahl offener, Meldung
pub struct TasksView<'a> {
    pub rows: &'a [(String, String, bool)],
    pub open: usize,
    pub status: &'a str,
}

/// Was auf der Aufgaben-Seite angetippt wurde
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TasksHit {
    Add,
    Talk,
    Row(usize),
    /// „… weitere“: ganze Liste
    More,
}

const TASKS_TOP: f32 = 80.0;
const TASK_ROW: f32 = 58.0;

/// Lautstärke-Anzeige: Breite, Höhe und Abstand zum rechten Rand
const VOL_W: f32 = 56.0;
const VOL_H: f32 = 240.0;
const VOL_RIGHT: f32 = 26.0;

/// Knöpfe oben: „+ Neu“ ganz links, „Sprechen“ ganz rechts
fn tasks_buttons(w: usize) -> [(f32, f32, f32, f32); 2] {
    [head_left(130.0), head_right(w, 168.0)]
}

/// So viele Zeilen passen (über der Menü-Ecke und den Punkten)
pub fn task_rows(h: usize) -> usize {
    (((h as f32 - TASKS_TOP - 50.0) / TASK_ROW).floor() as usize).max(1)
}

pub fn tasks_hit(w: usize, h: usize, x: f32, y: f32, n: usize) -> Option<TasksHit> {
    let on = |(bx, by, bw, bh): (f32, f32, f32, f32)| x >= bx - 8.0 && x < bx + bw + 8.0 && y >= by - 10.0 && y < by + bh + 6.0;
    let [add, talk] = tasks_buttons(w);
    if on(add) {
        return Some(TasksHit::Add);
    }
    if on(talk) {
        return Some(TasksHit::Talk);
    }
    if y < TASKS_TOP || x < 30.0 || x > w as f32 - 30.0 {
        return None;
    }
    let i = ((y - TASKS_TOP) / TASK_ROW) as usize;
    let max = task_rows(h);
    if i >= n.min(max) {
        return None;
    }
    Some(if n > max && i == max - 1 { TasksHit::More } else { TasksHit::Row(i) })
}

/// Wetter-Seite
pub struct WeatherView<'a> {
    pub now: Option<&'a Now>,
    pub hours: &'a [Slot],
    /// (Wochentag, Werte)
    pub days: &'a [(String, Slot)],
    pub status: &'a str,
    pub clock: &'a str,
}

pub struct MediaView<'a> {
    pub track: &'a str,
    pub artist: &'a str,
    pub playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub cover: Option<&'a Cover>,
    /// kleine Uhr über dem Titel
    pub clock: &'a str,
}

/// Knöpfe auf dem Spotify-Screen
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Button {
    Prev,
    Toggle,
    Next,
}

/// Aufteilung des Spotify-Screens (innerhalb des Leuchtbands)
pub struct Layout {
    pub cover_x: f32,
    pub cover_y: f32,
    pub cover: f32,
    pub text_x: f32,
    pub text_w: f32,
    pub bar_y: f32,
    pub btn_y: f32,
    pub btn_x: [f32; 3],
    pub play_r: f32,
}

pub fn layout(w: usize, h: usize) -> Layout {
    let (w, h) = (w as f32, h as f32);
    let m = GLOW + 8.0;
    let cover = (h - 2.0 * m).min((w - 2.0 * m) * 0.48).max(40.0);
    let (cover_x, cover_y) = (m, (h - cover) / 2.0);
    let text_x = cover_x + cover + 40.0;
    let text_w = (w - m - text_x).max(40.0);
    let mid = text_x + text_w / 2.0;
    let gap = (text_w / 3.0).min(100.0);
    Layout {
        cover_x,
        cover_y,
        cover,
        text_x,
        text_w,
        bar_y: cover_y + cover * 0.58,
        btn_y: cover_y + cover - 40.0,
        btn_x: [mid - gap, mid, mid + gap],
        play_r: 38.0,
    }
}

/// Uhr oben rechts in der Ecke: auf allen Seiten an derselben Stelle (rechte Kante, Grundlinie)
const CLOCK_RIGHT: f32 = 36.0;
const CLOCK_BASE: f32 = 42.0;

/// Kleiner Knopf „Playlists“ oben in der Textspalte: (x, y, Breite, Höhe)
pub fn playlists_btn(w: usize, h: usize) -> (f32, f32, f32, f32) {
    let l = layout(w, h);
    (l.text_x, l.cover_y + 2.0, 150.0, 40.0)
}

/// Liegt das Antippen auf „Playlists“? (etwas großzügig)
pub fn hit_playlists(w: usize, h: usize, x: f32, y: f32) -> bool {
    let (bx, by, bw, bh) = playlists_btn(w, h);
    x >= bx - 12.0 && x <= bx + bw + 12.0 && y >= by - 12.0 && y <= by + bh + 12.0
}

/// Welcher Knopf liegt an dieser Stelle? (großzügig, Finger sind ungenau)
pub fn hit(w: usize, h: usize, x: f32, y: f32) -> Option<Button> {
    let l = layout(w, h);
    if (y - l.btn_y).abs() > 55.0 {
        return None;
    }
    let half = (l.btn_x[1] - l.btn_x[0]) / 2.0;
    [Button::Prev, Button::Toggle, Button::Next].into_iter().zip(l.btn_x).find(|(_, bx)| (x - bx).abs() <= half.max(45.0)).map(|(b, _)| b)
}

/// Cover aus JPEG (so liefert Spotify sie): dekodieren und auf höchstens `max` Pixel Kantenlänge verkleinern
pub fn decode_cover(url: &str, jpeg: &[u8], max: usize) -> Result<Cover, String> {
    let mut d = jpeg_decoder::Decoder::new(jpeg);
    let data = d.decode().map_err(|e| e.to_string())?;
    let info = d.info().ok_or("kein Bild")?;
    let (w, h) = (info.width as usize, info.height as usize);
    let rgb: Box<dyn Fn(usize) -> u32> = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => Box::new(|i| (data[i * 3] as u32) << 16 | (data[i * 3 + 1] as u32) << 8 | data[i * 3 + 2] as u32),
        jpeg_decoder::PixelFormat::L8 => Box::new(|i| (data[i] as u32) * 0x010101),
        f => return Err(format!("Bildformat {f:?} nicht unterstützt")),
    };
    if w == 0 || h == 0 || data.len() < w * h {
        return Err("leeres Bild".into());
    }
    // Verkleinern mit Mittelwert über die Quellpixel (sieht weicher aus als einfaches Weglassen)
    let k = w.max(h).div_ceil(max).max(1);
    let (ow, oh) = (w / k, h / k);
    let mut px = Vec::with_capacity(ow * oh);
    for oy in 0..oh {
        for ox in 0..ow {
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for y in oy * k..oy * k + k {
                for x in ox * k..ox * k + k {
                    let p = rgb(y * w + x);
                    r += p >> 16 & 0xff;
                    g += p >> 8 & 0xff;
                    b += p & 0xff;
                }
            }
            let n = (k * k) as u32;
            px.push((r / n) << 16 | (g / n) << 8 | (b / n));
        }
    }
    Ok(Cover { url: url.to_string(), w: ow, h: oh, px })
}

fn mmss(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

pub struct Renderer {
    pub w: usize,
    pub h: usize,
    /// 0x00RRGGBB
    pub buf: Vec<u32>,
    /// Pixel im Leuchtband: (Index, Stärke 0..255, Winkel 0..1 als u16)
    band: Vec<(u32, u8, u16)>,
    font: fontdue::Font,
    text_font: fontdue::Font,
    media_font: fontdue::Font,
    /// Was die Mitte gerade zeigt (nur bei Änderung neu zeichnen)
    pub(crate) key: String,
    pub(crate) from_menu: bool, // zuletzt war das Menü zu sehen (beim nächsten Bild alles löschen)
    /// Deckkraft für alles, was gerade gezeichnet wird (Ein-/Ausblenden der Lautstärke-Anzeige), sonst 1
    fade: f32,
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Breite der weichen Kante am Kopf eines laufenden Lichts (Anteil des Umfangs)
const HEAD_SOFT: f32 = 0.035;

/// Laufendes Licht mit Schweif: Kopf bei `pos`, Schweif der Länge `len` dahinter (gegen den Uhrzeigersinn), 0..1.
/// Vor dem Kopf blendet es über HEAD_SOFT weich aus, statt hart abzuschneiden.
fn arc(pos: f32, ang: f32, len: f32) -> f32 {
    let d = (pos - ang).rem_euclid(1.0); // Abstand hinter dem Kopf
    if d < len {
        1.0 - d / len
    } else if d > 1.0 - HEAD_SOFT {
        let x = (d - (1.0 - HEAD_SOFT)) / HEAD_SOFT; // 0 = weit vor dem Kopf, 1 = am Kopf
        x * x * (3.0 - 2.0 * x)
    } else {
        0.0
    }
}

fn tri(t_ms: u64, period: u64) -> f32 {
    let p = (t_ms % period) as f32 / period as f32;
    if p < 0.5 { p * 2.0 } else { 2.0 - p * 2.0 }
}

impl Renderer {
    pub fn new(w: usize, h: usize) -> Renderer {
        let font = fontdue::Font::from_bytes(FONT_CLOCK, fontdue::FontSettings::default()).expect("Schrift");
        let text_font = fontdue::Font::from_bytes(FONT_TEXT, fontdue::FontSettings::default()).expect("Schrift");
        let media_font = fontdue::Font::from_bytes(FONT_MEDIA, fontdue::FontSettings::default()).expect("Schrift");
        let mut band = Vec::new();
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let radius = 46.0; // Ecken des Displays runden das Leuchten
        for y in 0..h {
            for x in 0..w {
                // Abstand zum Rand des abgerundeten Displays (Rechteck-SDF), nach innen gemessen
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let (qx, qy) = ((px - cx).abs() - (cx - radius), (py - cy).abs() - (cy - radius));
                let sdf = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - radius;
                let d = (-sdf).max(0.0); // Pixel vom Rand nach innen
                let a = 1.0 - smoothstep(0.0, GLOW, d);
                let a = a * a; // weicher Auslauf
                if a > 0.004 {
                    let ang = (py - cy).atan2(px - cx) / (2.0 * PI); // -0.5..0.5, 0 = rechts
                    let ang = ((ang + 0.25).rem_euclid(1.0) * 65535.0) as u16; // 0 = oben, im Uhrzeigersinn
                    band.push(((y * w + x) as u32, (a * 255.0) as u8, ang));
                }
            }
        }
        Renderer { w, h, buf: vec![0; w * h], band, font, text_font, media_font, key: String::new(), from_menu: false, fade: 1.0 }
    }

    fn text_width(font: &fontdue::Font, s: &str, px: f32, mono: bool) -> f32 {
        let digit = font.metrics('0', px).advance_width;
        s.chars().map(|c| if mono && c.is_ascii_digit() { digit } else { font.metrics(c, px).advance_width }).sum()
    }

    fn draw_text(&mut self, s: &str, px: f32, cx: f32, baseline: f32, gray: u8, mono: bool, clock: bool) {
        let font = if clock { &self.font } else { &self.text_font };
        let digit = font.metrics('0', px).advance_width;
        let mut x = cx - Self::text_width(font, s, px, mono) / 2.0;
        let glyphs: Vec<_> = s.chars().map(|c| (c, font.rasterize(c, px))).collect();
        for (c, (m, bmp)) in glyphs {
            let adv = if mono && c.is_ascii_digit() { digit } else { m.advance_width };
            let ox = x + if mono && c.is_ascii_digit() { (digit - m.advance_width) / 2.0 } else { 0.0 };
            let gx = (ox + m.xmin as f32).round() as i32;
            let gy = (baseline - m.height as f32 - m.ymin as f32).round() as i32;
            for row in 0..m.height {
                for col in 0..m.width {
                    let (xx, yy) = (gx + col as i32, gy + row as i32);
                    if xx < 0 || yy < 0 || xx as usize >= self.w || yy as usize >= self.h {
                        continue;
                    }
                    let v = (bmp[row * m.width + col] as u32 * gray as u32 / 255) as u32;
                    let p = &mut self.buf[yy as usize * self.w + xx as usize];
                    let cur = *p & 0xff;
                    let n = cur.max(v);
                    *p = n << 16 | n << 8 | n;
                }
            }
            x += adv;
        }
    }

    /// Uhr (und kleine Hinweiszeile) neu in die Mitte zeichnen. `gray` = Helligkeit der Ziffern (nachts dunkler).
    /// Liefert true, wenn sich etwas geändert hat.
    pub fn set_clock(&mut self, hhmm: &str, hint: &str, gray: u8) -> bool {
        let key = format!("clock|{hhmm}|{hint}|{gray}");
        if self.key == key {
            return false;
        }
        self.key = key;
        self.clear_page();
        // Große, kräftige, gerundete Ziffern; Breite passt immer in die Fläche innerhalb des Leuchtens
        let w = self.w as f32;
        let avail = w - 2.0 * (GLOW + 24.0);
        let mut px = self.h as f32 * 0.56;
        let width = Self::text_width(&self.font, hhmm, px, true);
        if width > avail {
            px *= avail / width;
        }
        // Ziffern optisch mittig: Höhe der Ziffern (Versalhöhe) um die Bildmitte
        let digit_h = self.font.metrics('0', px).height as f32;
        let base = self.h as f32 / 2.0 + digit_h / 2.0;
        self.draw_text(hhmm, px, w / 2.0, base, gray, true, true);
        if !hint.is_empty() {
            self.draw_text(hint, 24.0, w / 2.0, self.h as f32 - GLOW - 8.0, 130, false, false);
        }
        true
    }

    /// Bild vor dem Neuzeichnen löschen. Die Seiten nutzen das ganze Display, das Leuchtband legt sich später darüber.
    fn clear_page(&mut self) {
        self.from_menu = false;
        self.buf.fill(0);
    }

    /// Display aus: alles schwarz. Liefert true, wenn es vorher etwas zeigte.
    pub fn blank(&mut self) -> bool {
        if self.key == "off" {
            return false;
        }
        self.key = "off".into();
        self.buf.fill(0);
        true
    }

    /// Farbe mit Deckkraft `a` (0..1) über das Bild legen
    fn blend(&mut self, x: i32, y: i32, color: u32, a: f32) {
        if a <= 0.0 || x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        let a = (a * self.fade).min(1.0);
        let p = &mut self.buf[y as usize * self.w + x as usize];
        let mix = |sh: u32| -> u32 {
            let (o, n) = ((*p >> sh) & 0xff, (color >> sh) & 0xff);
            ((o as f32 * (1.0 - a) + n as f32 * a).round() as u32).min(255) << sh
        };
        *p = mix(16) | mix(8) | mix(0);
    }

    /// Abgerundetes Rechteck mit weicher Kante
    pub(crate) fn fill_rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32) {
        let (cx, cy, hw, hh) = (x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0);
        let r = r.min(hw).min(hh);
        for py in y.floor() as i32..(y + h).ceil() as i32 {
            for px in x.floor() as i32..(x + w).ceil() as i32 {
                let (qx, qy) = ((px as f32 + 0.5 - cx).abs() - (hw - r), (py as f32 + 0.5 - cy).abs() - (hh - r));
                let sdf = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
                self.blend(px, py, color, (0.5 - sdf).clamp(0.0, 1.0));
            }
        }
    }

    /// Wie `fill_rrect`, aber nur unterhalb von `from_y` (weiche Kante auch dort)
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn fill_rrect_below(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32, from_y: f32) {
        let (cx, cy, hw, hh) = (x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0);
        let r = r.min(hw).min(hh);
        for py in from_y.max(y).floor() as i32..(y + h).ceil() as i32 {
            let cut = (py as f32 + 1.0 - from_y).clamp(0.0, 1.0);
            for px in x.floor() as i32..(x + w).ceil() as i32 {
                let (qx, qy) = ((px as f32 + 0.5 - cx).abs() - (hw - r), (py as f32 + 0.5 - cy).abs() - (hh - r));
                let sdf = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
                self.blend(px, py, color, (0.5 - sdf).clamp(0.0, 1.0) * cut);
            }
        }
    }

    pub(crate) fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: u32) {
        self.fill_rrect(cx - r, cy - r, 2.0 * r, 2.0 * r, r, color);
    }

    /// Gefülltes Dreieck, Kanten geglättet (4×4 Abtastpunkte pro Pixel)
    pub(crate) fn fill_tri(&mut self, p: [(f32, f32); 3], color: u32) {
        let edge = |a: (f32, f32), b: (f32, f32), x: f32, y: f32| (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0);
        let area = edge(p[0], p[1], p[2].0, p[2].1);
        if area.abs() < 0.01 {
            return;
        }
        let (x0, x1) = (p.iter().map(|q| q.0).fold(f32::MAX, f32::min), p.iter().map(|q| q.0).fold(f32::MIN, f32::max));
        let (y0, y1) = (p.iter().map(|q| q.1).fold(f32::MAX, f32::min), p.iter().map(|q| q.1).fold(f32::MIN, f32::max));
        for py in y0.floor() as i32..y1.ceil() as i32 {
            for px in x0.floor() as i32..x1.ceil() as i32 {
                let mut hit = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let (x, y) = (px as f32 + (sx as f32 + 0.5) / 4.0, py as f32 + (sy as f32 + 0.5) / 4.0);
                        let (a, b, c) = (edge(p[0], p[1], x, y), edge(p[1], p[2], x, y), edge(p[2], p[0], x, y));
                        if (a >= 0.0 && b >= 0.0 && c >= 0.0) || (a <= 0.0 && b <= 0.0 && c <= 0.0) {
                            hit += 1;
                        }
                    }
                }
                self.blend(px, py, color, hit as f32 / 16.0);
            }
        }
    }

    /// Text in Farbe, links (align 0), mittig (1) oder rechts (2) an `x`; zu lang wird mit „…“ gekürzt
    pub(crate) fn text(&mut self, s: &str, px: f32, x: f32, baseline: f32, color: u32, align: u8, max_w: f32) {
        let font = &self.media_font;
        let width = |t: &str| -> f32 { t.chars().map(|c| font.metrics(c, px).advance_width).sum() };
        let mut t = s.to_string();
        if width(&t) > max_w {
            let mut chars: Vec<char> = s.chars().collect();
            while !chars.is_empty() && width(&format!("{}…", chars.iter().collect::<String>().trim_end())) > max_w {
                chars.pop();
            }
            t = format!("{}…", chars.iter().collect::<String>().trim_end());
        }
        let tw = width(&t);
        let mut cx = match align {
            1 => x - tw / 2.0,
            2 => x - tw,
            _ => x,
        };
        let glyphs: Vec<_> = t.chars().map(|c| self.media_font.rasterize(c, px)).collect();
        for (m, bmp) in glyphs {
            let gx = (cx + m.xmin as f32).round() as i32;
            let gy = (baseline - m.height as f32 - m.ymin as f32).round() as i32;
            for row in 0..m.height {
                for col in 0..m.width {
                    let a = bmp[row * m.width + col] as f32 / 255.0;
                    self.blend(gx + col as i32, gy + row as i32, color, a);
                }
            }
            cx += m.advance_width;
        }
    }

    /// Cover (beliebige Größe) weich skaliert und mit runden Ecken an (x, y) in der Größe `size` zeichnen
    pub(crate) fn draw_cover(&mut self, c: &Cover, x: f32, y: f32, size: f32, r: f32) {
        let s = size.round() as i32;
        for py in 0..s {
            for px in 0..s {
                // Ecke abrunden
                let (qx, qy) = ((px as f32 + 0.5 - size / 2.0).abs() - (size / 2.0 - r), (py as f32 + 0.5 - size / 2.0).abs() - (size / 2.0 - r));
                let sdf = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
                let a = (0.5 - sdf).clamp(0.0, 1.0);
                if a <= 0.0 {
                    continue;
                }
                // bilinear aus dem Cover
                let fx = ((px as f32 + 0.5) / size * c.w as f32 - 0.5).clamp(0.0, c.w as f32 - 1.0);
                let fy = ((py as f32 + 0.5) / size * c.h as f32 - 0.5).clamp(0.0, c.h as f32 - 1.0);
                let (x0, y0) = (fx as usize, fy as usize);
                let (x1, y1) = ((x0 + 1).min(c.w - 1), (y0 + 1).min(c.h - 1));
                let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
                let at = |xx: usize, yy: usize| c.px[yy * c.w + xx];
                let ch = |sh: u32| -> u32 {
                    let g = |p: u32| ((p >> sh) & 0xff) as f32;
                    let top = g(at(x0, y0)) * (1.0 - tx) + g(at(x1, y0)) * tx;
                    let bot = g(at(x0, y1)) * (1.0 - tx) + g(at(x1, y1)) * tx;
                    ((top * (1.0 - ty) + bot * ty).round() as u32).min(255) << sh
                };
                let color = ch(16) | ch(8) | ch(0);
                self.blend(x.round() as i32 + px, y.round() as i32 + py, color, a);
            }
        }
    }

    /// Uhrzeit oben rechts in der Ecke (Spotify, Songtext, Wetter, Timer: überall gleich)
    fn corner_clock(&mut self, clock: &str) {
        self.text(clock, 22.0, self.w as f32 - CLOCK_RIGHT, CLOCK_BASE, 0x8a8a8a, 2, 90.0);
    }

    /// Spotify-Screen: Cover groß links, rechts Titel, Künstler, Fortschritt und Knöpfe. Liefert true bei Änderung.
    pub fn set_media(&mut self, v: &MediaView) -> bool {
        let pos_s = v.position_ms / 1000;
        let key = format!(
            "media|{}|{}|{}|{}|{}|{}|{}",
            v.track,
            v.artist,
            v.playing,
            pos_s,
            v.duration_ms / 1000,
            v.cover.map(|c| c.url.as_str()).unwrap_or(""),
            v.clock
        );
        if self.key == key {
            return false;
        }
        self.key = key;
        self.clear_page();
        let l = layout(self.w, self.h);
        match v.cover {
            Some(c) => self.draw_cover(c, l.cover_x, l.cover_y, l.cover, 20.0),
            None => {
                // Platzhalter: dunkle Fläche mit Note
                self.fill_rrect(l.cover_x, l.cover_y, l.cover, l.cover, 20.0, 0x1c1c1c);
                let (cx, cy, u) = (l.cover_x + l.cover / 2.0, l.cover_y + l.cover / 2.0, l.cover / 10.0);
                self.fill_circle(cx - u * 0.6, cy + u * 1.4, u * 0.9, 0x5a5a5a);
                self.fill_rrect(cx + u * 0.05, cy - u * 2.2, u * 0.4, u * 3.7, u * 0.2, 0x5a5a5a);
            }
        }
        let (x, w) = (l.text_x, l.text_w);
        self.corner_clock(v.clock);
        let (px, py, pw, ph) = playlists_btn(self.w, self.h);
        self.fill_rrect(px, py, pw, ph, ph / 2.0, 0x262626);
        self.text("Playlists", 19.0, px + pw / 2.0, py + ph / 2.0 + 7.0, 0xdddddd, 1, pw - 20.0);
        let title = if v.track.is_empty() { "Spotify" } else { v.track };
        self.text(title, 34.0, x, l.cover_y + 100.0, 0xffffff, 0, w);
        self.text(v.artist, 24.0, x, l.cover_y + 138.0, 0xb3b3b3, 0, w);
        // Fortschritt
        let frac = if v.duration_ms > 0 { (v.position_ms as f32 / v.duration_ms as f32).clamp(0.0, 1.0) } else { 0.0 };
        self.fill_rrect(x, l.bar_y - 3.0, w, 6.0, 3.0, 0x3a3a3a);
        if frac > 0.0 {
            self.fill_rrect(x, l.bar_y - 3.0, (w * frac).max(6.0), 6.0, 3.0, 0xffffff);
        }
        self.text(&mmss(v.position_ms), 18.0, x, l.bar_y + 30.0, 0x8a8a8a, 0, w / 2.0);
        self.text(&mmss(v.duration_ms), 18.0, x + w, l.bar_y + 30.0, 0x8a8a8a, 2, w / 2.0);
        // Knöpfe: zurück, Play/Pause (weißer Kreis), vor
        let (by, u) = (l.btn_y, 13.0);
        let (px, nx) = (l.btn_x[0], l.btn_x[2]);
        self.fill_tri([(px + u, by - u), (px + u, by + u), (px - u * 0.6, by)], 0xffffff);
        self.fill_rrect(px - u * 1.05, by - u, 4.5, 2.0 * u, 2.0, 0xffffff);
        self.fill_tri([(nx - u, by - u), (nx - u, by + u), (nx + u * 0.6, by)], 0xffffff);
        self.fill_rrect(nx + u * 0.6, by - u, 4.5, 2.0 * u, 2.0, 0xffffff);
        let cx = l.btn_x[1];
        self.fill_circle(cx, by, l.play_r, 0xffffff);
        if v.playing {
            self.fill_rrect(cx - 11.0, by - 14.0, 8.0, 28.0, 2.5, 0x000000);
            self.fill_rrect(cx + 3.0, by - 14.0, 8.0, 28.0, 2.5, 0x000000);
        } else {
            self.fill_tri([(cx - 9.0, by - 15.0), (cx - 9.0, by + 15.0), (cx + 15.0, by)], 0x000000);
        }
        true
    }

    /// Zeilen auf die Breite umbrechen (Wörter), mit der Schrift der Medien-Seite
    fn wrap(&self, s: &str, px: f32, max_w: f32) -> Vec<String> {
        let font = &self.media_font;
        let width = |t: &str| -> f32 { t.chars().map(|c| font.metrics(c, px).advance_width).sum() };
        let mut out: Vec<String> = Vec::new();
        let mut cur = String::new();
        for word in s.split_whitespace() {
            let try_line = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if !cur.is_empty() && width(&try_line) > max_w {
                out.push(std::mem::take(&mut cur));
                cur = word.to_string();
            } else {
                cur = try_line;
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }

    /// Songtext-Seite: ganz oben am Rand Titel und Künstler, rechts die Uhrzeit; mit Zeitmarken groß die aktuelle Zeile, davor und danach blasser,
    /// sonst der Text von oben. `status` (z. B. „Suche Songtext …“) ersetzt den Text. Liefert true bei Änderung.
    pub fn set_lyrics(&mut self, v: &LyricsView) -> bool {
        let key = format!("lyrics|{}|{}|{}|{:?}|{}|{}|{}", v.title, v.artist, v.clock, v.cur, v.status, v.lines.len(), v.synced);
        if self.key == key {
            return false;
        }
        self.key = key;
        self.clear_page();
        let (w, h) = (self.w as f32, self.h as f32);
        let m = GLOW + 24.0;
        let avail = w - 2.0 * m;
        // Kopf ganz oben am Rand (Abstände wie Kalender und Wetter): Lied, grau der Künstler, rechts die Uhrzeit.
        // Der Künstler behält seinen Platz; ein langer Titel wird gekürzt.
        let (x, head) = (30.0, w - 160.0);
        let width = |r: &Self, t: &str| -> f32 { t.chars().map(|c| r.media_font.metrics(c, 26.0).advance_width).sum() };
        let artist = if v.artist.is_empty() { String::new() } else { format!(" · {}", v.artist) };
        let artist_w = width(self, &artist).min(head * 0.45);
        let title_w = width(self, v.title).min(head - artist_w);
        self.text(v.title, 26.0, x, CLOCK_BASE, 0xffffff, 0, title_w + 0.5);
        self.text(&artist, 26.0, x + title_w, CLOCK_BASE, 0x8a8a8a, 0, head - title_w);
        self.corner_clock(v.clock);
        if !v.status.is_empty() {
            self.text(v.status, 28.0, w / 2.0, h / 2.0, 0x8a8a8a, 1, avail);
            return true;
        }
        if !v.synced {
            // ganzer Text von oben, so viele Zeilen wie passen
            let mut y = m + 64.0;
            for (_, l) in v.lines.iter().take(10) {
                if y > h - m - 40.0 {
                    break;
                }
                self.text(l, 26.0, w / 2.0, y, 0xdddddd, 1, avail);
                y += 34.0;
            }
            return true;
        }
        let line = |i: Option<usize>, d: i32| -> String { i.and_then(|i| (i as i32 + d).try_into().ok()).and_then(|i: usize| v.lines.get(i)).map(|(_, l)| l.clone()).unwrap_or_default() };
        let cur = v.cur;
        // aktuelle Zeile: bis zu drei Zeilen, in der Mitte
        let main_txt = if cur.is_some() { line(cur, 0) } else { String::new() };
        let main = self.wrap(&main_txt, 40.0, avail);
        let lh = 50.0;
        let top = h / 2.0 - (main.len().min(3) as f32 * lh) / 2.0 + 34.0;
        for (i, l) in main.iter().take(3).enumerate() {
            self.text(l, 40.0, w / 2.0, top + i as f32 * lh, 0xffffff, 1, avail);
        }
        // davor und danach (blasser, eine Zeile, gekürzt)
        let prev = if cur.is_some() { line(cur, -1) } else { String::new() };
        let next1 = if cur.is_some() { line(cur, 1) } else { line(Some(0), 0) };
        let next2 = if cur.is_some() { line(cur, 2) } else { line(Some(0), 1) };
        self.text(&prev, 26.0, w / 2.0, top - 62.0, 0x555555, 1, avail);
        let after = top + main.len().min(3) as f32 * lh - 8.0;
        self.text(&next1, 28.0, w / 2.0, after + 30.0, 0x8a8a8a, 1, avail);
        self.text(&next2, 24.0, w / 2.0, after + 66.0, 0x555555, 1, avail);
        true
    }

    /// Text, wie ihn die Schrift zeigen kann: ohne Markdown und ohne Zeichen, die ihr fehlen (z. B. Emojis)
    fn clean(&self, s: &str) -> String {
        let s: String = s
            .chars()
            .filter(|c| !matches!(c, '*' | '`' | '#' | '_'))
            .map(|c| match c {
                c if c.is_whitespace() => ' ',
                c if self.media_font.lookup_glyph_index(c) != 0 => c,
                '„' | '“' | '”' => '"',
                '‚' | '‘' | '’' => '\'',
                '–' | '—' | '−' => '-',
                _ => '\u{0}',
            })
            .filter(|&c| c != '\u{0}')
            .collect();
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Antwort-Karte: oben klein, was verstanden wurde; darunter groß die Antwort, so groß wie sie passt.
    /// Mit `title`/`big`/`lines` stattdessen die Karte aus IDAs Werkzeug. Liefert true bei Änderung.
    pub fn set_card(&mut self, c: &Card) -> bool {
        let key = format!("card|{}|{}|{}|{}|{}|{:?}", c.heard, c.answer, c.waiting, c.title, c.big, c.lines);
        if self.key == key {
            return false;
        }
        self.key = key;
        self.clear_page();
        let (w, h) = (self.w as f32, self.h as f32);
        let m = GLOW + 16.0;
        let avail = w - 2.0 * m;
        let heard = self.clean(&c.heard);
        let answer = self.clean(&c.answer);
        let (title, big) = (self.clean(&c.title), self.clean(&c.big));
        let lines: Vec<String> = c.lines.iter().map(|l| self.clean(l)).filter(|l| !l.is_empty()).collect();

        // nur gehört (er redet noch, oder es ist ein Befehl): groß in die Mitte
        if !c.rich() && answer.is_empty() && !c.waiting {
            self.paragraph(&heard, &[44.0, 36.0, 30.0], m, h - m, 0xdddddd);
            return true;
        }
        let mut top = m;
        if !heard.is_empty() {
            // die letzte Zeile der Frage reicht
            let q = self.wrap(&heard, 24.0, avail);
            let q = if q.len() > 1 { format!("… {}", q[q.len() - 1]) } else { heard.clone() };
            self.text(&q, 24.0, w / 2.0, m + 18.0, 0x8a8a8a, 1, avail);
            top += 40.0;
        }
        let bottom = h - m;
        if c.rich() {
            if !title.is_empty() {
                self.text(&title, 32.0, w / 2.0, top + 30.0, 0x00e5e5, 1, avail);
                top += 48.0;
            }
            // Liste unten, der große Wert bekommt den Rest
            let row = 38.0;
            let list_h = lines.len() as f32 * row;
            if !big.is_empty() {
                let room = (bottom - top - list_h).max(60.0);
                let mut px = (room * 0.8).min(if lines.is_empty() { 150.0 } else { 100.0 });
                let width: f32 = big.chars().map(|ch| self.media_font.metrics(ch, px).advance_width).sum();
                if width > avail {
                    px = (px * avail / width).max(36.0);
                }
                self.text(&big, px, w / 2.0, top + room / 2.0 + px * 0.35, 0xffffff, 1, avail);
                top += room;
            } else {
                top += ((bottom - top - list_h) / 2.0).max(0.0);
            }
            for l in &lines {
                if top + row > bottom + 6.0 {
                    break;
                }
                self.text(l, 28.0, w / 2.0, top + 28.0, 0xdddddd, 1, avail);
                top += row;
            }
        } else if c.waiting && answer.is_empty() {
            self.paragraph("Ich schaue nach …", &[40.0], top, bottom, 0x8a8a8a);
        } else {
            self.paragraph(&answer, &[56.0, 46.0, 38.0, 32.0, 28.0], top, bottom, 0xffffff);
        }
        true
    }

    /// Absatz mittig zwischen `top` und `bottom`: die größte Schrift, mit der er ganz passt; sonst das Ende
    /// (die Antwort läuft mit, während IDA spricht).
    fn paragraph(&mut self, s: &str, sizes: &[f32], top: f32, bottom: f32, color: u32) {
        let w = self.w as f32;
        let avail = w - 2.0 * (GLOW + 16.0);
        let room = bottom - top;
        let mut px = sizes[0];
        let mut lines = Vec::new();
        for &size in sizes {
            px = size;
            lines = self.wrap(s, size, avail);
            if lines.len() as f32 * size * 1.3 <= room {
                break;
            }
        }
        let lh = px * 1.3;
        let fit = ((room / lh) as usize).max(1);
        let skip = lines.len().saturating_sub(fit);
        let shown = &lines[skip..];
        let start = top + (room - shown.len() as f32 * lh).max(0.0) / 2.0;
        for (i, l) in shown.iter().enumerate() {
            let l = if i == 0 && skip > 0 { format!("… {l}") } else { l.clone() };
            self.text(&l, px, w / 2.0, start + i as f32 * lh + px, color, 1, avail);
        }
    }

    /// Knopf der Kopfzeile: Pille, Icon links (ohne Text: mittig), Text daneben
    fn head_button(&mut self, (x, y, bw, bh): (f32, f32, f32, f32), icon: HeadIcon, label: &str, primary: bool) {
        // ohne Text rund (wie Zurück im Menü), sonst als Pille wie „Suche“ und „Abspielen“
        self.fill_rrect(x, y, bw, bh, bh / 2.0, if primary { 0x1d3557 } else { 0x262626 });
        let cy = y + bh / 2.0;
        let cx = if label.is_empty() { x + bw / 2.0 } else { x + 30.0 };
        let c = 0xffffff;
        match icon {
            HeadIcon::Prev => {
                self.thick_line((cx + 4.0, cy - 10.0), (cx - 6.0, cy), 3.5, c);
                self.thick_line((cx - 6.0, cy), (cx + 4.0, cy + 10.0), 3.5, c);
            }
            HeadIcon::Next => {
                self.thick_line((cx - 4.0, cy - 10.0), (cx + 6.0, cy), 3.5, c);
                self.thick_line((cx + 6.0, cy), (cx - 4.0, cy + 10.0), 3.5, c);
            }
            HeadIcon::Plus => {
                self.thick_line((cx - 8.0, cy), (cx + 8.0, cy), 3.0, c);
                self.thick_line((cx, cy - 8.0), (cx, cy + 8.0), 3.0, c);
            }
            HeadIcon::Mic => {
                let m = 0xff4d8d;
                self.fill_rrect(cx - 5.0, cy - 12.0, 10.0, 16.0, 5.0, m);
                self.thick_line((cx, cy + 8.0), (cx, cy + 12.0), 2.5, m);
                self.thick_line((cx - 7.5, cy - 1.0), (cx - 5.0, cy + 5.5), 2.5, m);
                self.thick_line((cx + 7.5, cy - 1.0), (cx + 5.0, cy + 5.5), 2.5, m);
            }
        }
        if !label.is_empty() {
            self.text(label, 21.0, x + 50.0, cy + 8.0, 0xffffff, 0, bw - 60.0);
        }
    }

    /// Kalender-Seite: sieben Zeilen, heute hervorgehoben. Liefert true bei Änderung.
    pub fn set_week(&mut self, v: &WeekView) -> bool {
        let key = format!("week|{}|{:?}|{}", v.title, v.rows, v.status);
        if self.key == key {
            return false;
        }
        self.key = key;
        self.clear_page();
        let w = self.w as f32;
        let [prev, next] = week_arrows(self.w);
        self.head_button(prev, HeadIcon::Prev, "", false);
        self.head_button(next, HeadIcon::Next, "", false);
        self.text(v.title, 26.0, w / 2.0, HEAD_Y + HEAD_H / 2.0 + 9.0, 0xffffff, 1, w - 2.0 * (HEAD_X + HEAD_H + 16.0));
        let row = week_row(self.h);
        for (i, (day, text, today)) in v.rows.iter().enumerate() {
            let y = WEEK_TOP + i as f32 * row;
            self.fill_rrect(30.0, y + 2.0, w - 60.0, row - 4.0, 10.0, if *today { 0x1d3557 } else { 0x161616 });
            let base = y + row / 2.0 + 7.0;
            self.text(day, 22.0, 44.0, base, if *today { 0xffffff } else { 0x9a9a9a }, 0, 90.0);
            self.text(text, 22.0, 140.0, base, 0xdddddd, 0, w - 184.0);
        }
        if !v.status.is_empty() {
            self.text(v.status, 18.0, w / 2.0, self.h as f32 - 52.0, 0xffd166, 1, w - 260.0);
        }
        true
    }

    /// Smart-Home-Seite: oben der Titel, darunter die Favoriten als Kacheln
    pub fn set_home(&mut self, v: &HomeView) -> bool {
        let key = format!("home|{:?}|{}", v.tiles, v.status);
        if self.key == key {
            return false;
        }
        self.key = key;
        self.clear_page();
        let w = self.w as f32;
        // Griff oben: die Seite geht mit Wischen nach unten wieder weg
        self.fill_rrect(w / 2.0 - 34.0, 7.0, 68.0, 6.0, 3.0, 0x5a5a5a);
        self.text("Smart Home", 26.0, w / 2.0, HEAD_Y + HEAD_H / 2.0 + 9.0, 0xffffff, 1, w - 2.0 * (HEAD_X + HEAD_H + 16.0));
        for (i, (name, state, on)) in v.tiles.iter().take(TILES).enumerate() {
            let (x, y, tw, th) = tile_rect(self.w, self.h, i);
            self.fill_rrect(x, y, tw, th, 14.0, if *on { 0x5c4a12 } else { 0x1c1c1c });
            self.text(name, 20.0, x + 14.0, y + th / 2.0 - 4.0, 0xffffff, 0, tw - 28.0);
            self.text(state, 17.0, x + 14.0, y + th / 2.0 + 24.0, if *on { 0xffd166 } else { 0x9a9a9a }, 0, tw - 28.0);
        }
        if v.tiles.is_empty() {
            self.text("Noch keine Favoriten", 26.0, w / 2.0, self.h as f32 / 2.0 - 16.0, 0xdddddd, 1, w - 80.0);
            self.text("Einstellungen (links unten) > Smart Home, dort mit dem Stern", 19.0, w / 2.0, self.h as f32 / 2.0 + 20.0, 0x8a8a8a, 1, w - 80.0);
        }
        if !v.status.is_empty() {
            self.text(v.status, 18.0, w / 2.0, self.h as f32 - 62.0, 0xffd166, 1, w - 260.0);
        }
        true
    }

    /// Gerade Linie mit runden Enden
    pub(crate) fn thick_line(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), thick: f32, color: u32) {
        let r = thick / 2.0;
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-3);
        for py in (y0.min(y1) - r - 1.0).floor() as i32..(y0.max(y1) + r + 1.0).ceil() as i32 {
            for px in (x0.min(x1) - r - 1.0).floor() as i32..(x0.max(x1) + r + 1.0).ceil() as i32 {
                let (qx, qy) = (px as f32 + 0.5 - x0, py as f32 + 0.5 - y0);
                let t = ((qx * dx + qy * dy) / len2).clamp(0.0, 1.0);
                let d = ((qx - t * dx).powi(2) + (qy - t * dy).powi(2)).sqrt();
                self.blend(px, py, color, (r + 0.5 - d).clamp(0.0, 1.0));
            }
        }
    }

    /// Kreis-Umriss mit weicher Kante
    pub(crate) fn ring(&mut self, cx: f32, cy: f32, r: f32, thick: f32, color: u32) {
        let ext = r + thick;
        for py in (cy - ext).floor() as i32..(cy + ext).ceil() as i32 {
            for px in (cx - ext).floor() as i32..(cx + ext).ceil() as i32 {
                let (dx, dy) = (px as f32 + 0.5 - cx, py as f32 + 0.5 - cy);
                let d = ((dx * dx + dy * dy).sqrt() - r).abs();
                self.blend(px, py, color, (thick / 2.0 + 0.5 - d).clamp(0.0, 1.0));
            }
        }
    }

    /// Kästchen zum Abhaken (rund), abgehakt mit Häkchen – aus Formen, die Schrift hat kein ✓
    fn check_box(&mut self, cx: f32, cy: f32, done: bool, bg: u32) {
        if done {
            self.fill_circle(cx, cy, 15.0, 0x2a9d8f);
            self.thick_line((cx - 7.0, cy + 0.5), (cx - 2.0, cy + 6.0), 3.5, 0xffffff);
            self.thick_line((cx - 2.0, cy + 6.0), (cx + 7.5, cy - 5.5), 3.5, 0xffffff);
        } else {
            self.fill_circle(cx, cy, 15.0, 0x8a8a8a);
            self.fill_circle(cx, cy, 12.5, bg);
        }
    }

    /// Aufgaben-Seite: oben „+ Neu“, Anzahl und „Sprechen“, darunter die Aufgaben zum Abhaken
    pub fn set_tasks(&mut self, v: &TasksView) -> bool {
        let key = format!("tasks|{:?}|{}|{}", v.rows, v.open, v.status);
        if self.key == key {
            return false;
        }
        self.key = key;
        self.clear_page();
        let w = self.w as f32;
        let [add, talk] = tasks_buttons(self.w);
        self.head_button(add, HeadIcon::Plus, "Neu", true);
        self.head_button(talk, HeadIcon::Mic, "Sprechen", false);
        let title = if v.open == 0 { "Aufgaben".to_string() } else { format!("Aufgaben · {}", v.open) };
        let room = (talk.0 - w / 2.0).min(w / 2.0 - add.0 - add.2) * 2.0 - 20.0;
        self.text(&title, 26.0, w / 2.0, HEAD_Y + HEAD_H / 2.0 + 9.0, 0xffffff, 1, room);
        let max = task_rows(self.h);
        let n = v.rows.len();
        for (i, (title, sub, done)) in v.rows.iter().take(max).enumerate() {
            let y = TASKS_TOP + i as f32 * TASK_ROW;
            let bg = 0x161616;
            self.fill_rrect(30.0, y + 3.0, w - 60.0, TASK_ROW - 6.0, 12.0, bg);
            if n > max && i == max - 1 {
                let more = format!("… und {} weitere", n - max + 1);
                self.text(&more, 21.0, w / 2.0, y + TASK_ROW / 2.0 + 7.0, 0x9a9a9a, 1, w - 120.0);
                break;
            }
            self.check_box(62.0, y + TASK_ROW / 2.0, *done, bg);
            let color = if *done { 0x6a6a6a } else { 0xffffff };
            if sub.is_empty() {
                self.text(title, 22.0, 92.0, y + TASK_ROW / 2.0 + 8.0, color, 0, w - 140.0);
            } else {
                self.text(title, 21.0, 92.0, y + TASK_ROW / 2.0 - 1.0, color, 0, w - 140.0);
                let sc = if *done { 0x5a5a5a } else if sub.starts_with("überfällig") { 0xff6b6b } else { 0x9a9a9a };
                self.text(sub, 16.0, 92.0, y + TASK_ROW / 2.0 + 19.0, sc, 0, w - 140.0);
            }
            if *done {
                let tw = Self::text_width(&self.media_font, title, if sub.is_empty() { 22.0 } else { 21.0 }, false).min(w - 140.0);
                let ly = if sub.is_empty() { y + TASK_ROW / 2.0 + 1.0 } else { y + TASK_ROW / 2.0 - 8.0 };
                self.thick_line((92.0, ly), (92.0 + tw, ly), 2.0, 0x6a6a6a);
            }
        }
        if n == 0 && v.status.is_empty() {
            self.text("Alles erledigt", 28.0, w / 2.0, self.h as f32 / 2.0 - 6.0, 0xdddddd, 1, w - 80.0);
            self.text("„Neu“ antippen oder einfach sagen, was ansteht", 19.0, w / 2.0, self.h as f32 / 2.0 + 30.0, 0x8a8a8a, 1, w - 80.0);
        }
        if !v.status.is_empty() {
            self.text(v.status, 18.0, w / 2.0, self.h as f32 - 52.0, 0xffd166, 1, w - 260.0);
        }
        true
    }

    /// Wetter-Bildchen aus einfachen Formen, Mitte (cx, cy), `s` = halbe Größe
    fn weather_icon(&mut self, icon: Icon, cx: f32, cy: f32, s: f32) {
        let sun = |r: &mut Renderer, x: f32, y: f32, s: f32| {
            r.fill_circle(x, y, s * 0.5, 0xffd166);
            for k in 0..8 {
                let a = std::f32::consts::TAU * k as f32 / 8.0;
                r.fill_circle(x + a.cos() * s * 0.82, y + a.sin() * s * 0.82, s * 0.11, 0xffd166);
            }
        };
        let cloud = |r: &mut Renderer, x: f32, y: f32, s: f32, c: u32| {
            r.fill_circle(x - s * 0.38, y + s * 0.08, s * 0.36, c);
            r.fill_circle(x + s * 0.08, y - s * 0.14, s * 0.5, c);
            r.fill_circle(x + s * 0.5, y + s * 0.12, s * 0.32, c);
            r.fill_rrect(x - s * 0.74, y + s * 0.08, s * 1.56, s * 0.38, s * 0.19, c);
        };
        match icon {
            Icon::Sun => sun(self, cx, cy, s),
            Icon::Moon => {
                // Ausschnitt in der Farbe des Hintergrunds (Fläche oder schwarz)
                let (bx, by) = ((cx as usize).min(self.w - 1), (cy as usize).min(self.h - 1));
                let bg = self.buf[by * self.w + bx];
                self.fill_circle(cx, cy, s * 0.62, 0xd8dee9);
                self.fill_circle(cx + s * 0.3, cy - s * 0.2, s * 0.52, bg);
            }
            Icon::Partly => {
                sun(self, cx - s * 0.28, cy - s * 0.28, s * 0.7);
                cloud(self, cx + s * 0.12, cy + s * 0.16, s * 0.8, 0xc7ccd4);
            }
            Icon::Cloud => cloud(self, cx, cy, s, 0xaab0ba),
            Icon::Fog => {
                for k in 0..4 {
                    let w = if k % 2 == 0 { 1.6 } else { 1.2 };
                    self.fill_rrect(cx - s * w / 2.0, cy - s * 0.6 + k as f32 * s * 0.38, s * w, s * 0.16, s * 0.08, 0xaab0ba);
                }
            }
            Icon::Rain | Icon::Snow | Icon::Storm => {
                cloud(self, cx, cy - s * 0.22, s * 0.9, 0x8d94a0);
                match icon {
                    Icon::Storm => self.fill_tri([(cx + s * 0.12, cy + s * 0.18), (cx - s * 0.28, cy + s * 0.66), (cx + s * 0.1, cy + s * 0.56)], 0xffd166),
                    _ => {
                        for k in 0..3 {
                            let x = cx + (k as f32 - 1.0) * s * 0.42;
                            if icon == Icon::Rain {
                                self.fill_rrect(x - s * 0.06, cy + s * 0.4, s * 0.12, s * 0.36, s * 0.06, 0x5aa9ff);
                            } else {
                                self.fill_circle(x, cy + s * 0.56, s * 0.1, 0xffffff);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Wetter-Seite: oben jetzt, darunter die nächsten Stunden, unten die nächsten Tage. Liefert true bei Änderung.
    pub fn set_weather(&mut self, v: &WeatherView) -> bool {
        let key = format!("weather|{:?}|{:?}|{:?}|{}|{}", v.now, v.hours, v.days, v.status, v.clock);
        if self.key == key {
            return false;
        }
        self.key = key;
        self.clear_page();
        let w = self.w as f32;
        let Some(n) = v.now else {
            self.text(v.status, 26.0, w / 2.0, self.h as f32 / 2.0, 0x8a8a8a, 1, w - 80.0);
            return true;
        };
        self.weather_icon(n.icon, 100.0, 88.0, 52.0);
        self.text(&format!("{}°", n.temp), 76.0, 180.0, 115.0, 0xffffff, 0, 190.0);
        self.text(&n.text, 30.0, 380.0, 78.0, 0xffffff, 0, w - 480.0);
        self.text(&format!("Gefühlt {}° · Wind {} km/h", n.feels, n.wind), 20.0, 380.0, 112.0, 0x9a9a9a, 0, w - 420.0);
        self.corner_clock(v.clock);
        let hw = (w - 60.0) / 6.0;
        self.fill_rrect(30.0, 160.0, w - 60.0, 118.0, 16.0, 0x161616);
        for (i, s) in v.hours.iter().take(6).enumerate() {
            let x = 30.0 + hw * (i as f32 + 0.5);
            self.text(&format!("{} Uhr", s.when), 18.0, x, 186.0, 0x9a9a9a, 1, hw);
            self.weather_icon(s.icon, x, 218.0, 20.0);
            self.text(&format!("{}°", s.temp), 24.0, x, 264.0, 0xffffff, 1, hw);
        }
        let dw = (w - 60.0) / 5.0;
        for (i, (label, s)) in v.days.iter().take(5).enumerate() {
            let x = 30.0 + dw * (i as f32 + 0.5);
            self.fill_rrect(x - dw / 2.0 + 3.0, 290.0, dw - 6.0, 134.0, 14.0, if i == 0 { 0x1d3557 } else { 0x161616 });
            self.text(label, 20.0, x, 318.0, 0xdddddd, 1, dw - 10.0);
            self.weather_icon(s.icon, x, 355.0, 22.0);
            self.text(&format!("{}° / {}°", s.temp, s.min), 20.0, x, 408.0, 0xffffff, 1, dw - 10.0);
        }
        true
    }

    /// Fotorahmen: Foto mittig auf Schwarz, Uhrzeit unten rechts auf dunkler Fläche
    pub fn set_photo(&mut self, photo: &Cover, clock: &str) -> bool {
        let key = format!("photo|{}|{clock}", photo.url);
        if self.key == key {
            return false;
        }
        self.key = key;
        self.from_menu = true; // danach wieder alles neu
        self.buf.fill(0);
        let (ox, oy) = ((self.w.saturating_sub(photo.w)) / 2, (self.h.saturating_sub(photo.h)) / 2);
        for y in 0..photo.h.min(self.h) {
            let n = photo.w.min(self.w);
            let at = (y + oy) * self.w + ox;
            self.buf[at..at + n].copy_from_slice(&photo.px[y * photo.w..y * photo.w + n]);
        }
        let (w, h) = (self.w as f32, self.h as f32);
        self.fade = 0.6;
        self.fill_rrect(w - 160.0, h - 74.0, 140.0, 54.0, 16.0, 0x000000);
        self.fade = 1.0;
        self.text(clock, 34.0, w - 90.0, h - 35.0, 0xffffff, 1, 130.0);
        true
    }

    /// Timer-Seite: oben „Timer“ und die Uhrzeit, groß die Restzeit, darunter ein Balken, der kürzer wird.
    /// `left`/`total` in Sekunden. Liefert true bei Änderung.
    pub fn set_timer(&mut self, left: u32, total: u32, clock: &str) -> bool {
        let key = format!("timer|{left}|{total}|{clock}");
        if self.key == key {
            return false;
        }
        self.key = key;
        self.clear_page();
        let (w, h) = (self.w as f32, self.h as f32);
        let m = GLOW + 24.0;
        self.text("Timer", 26.0, w / 2.0, m + 18.0, 0x8a8a8a, 1, w - 2.0 * m);
        self.corner_clock(clock);
        let s = if left >= 3600 { format!("{}:{:02}:{:02}", left / 3600, left / 60 % 60, left % 60) } else { format!("{:02}:{:02}", left / 60, left % 60) };
        let avail = w - 2.0 * m;
        let mut px = h * 0.42;
        let width = Self::text_width(&self.font, &s, px, true);
        if width > avail {
            px *= avail / width;
        }
        let digit_h = self.font.metrics('0', px).height as f32;
        let base = h / 2.0 + digit_h / 2.0 + 4.0;
        self.draw_text(&s, px, w / 2.0, base, 255, true, true);
        // Balken: so viel ist noch übrig
        let (bw, by) = (avail * 0.7, base + 36.0);
        let bx = (w - bw) / 2.0;
        let frac = if total > 0 { (left as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
        self.fill_rrect(bx, by, bw, 8.0, 4.0, 0x2a2a2a);
        if frac > 0.0 {
            self.fill_rrect(bx, by, (bw * frac).max(8.0), 8.0, 4.0, 0x00e5e5);
        }
        true
    }

    /// Seiten nebeneinander ins Bild setzen: `pos` = welche Seite (0 = erste; 0.5 = halb zwischen erster und zweiter).
    /// Kopiert die ganze Seite und löscht vorher alles, also auch Reste vom Menü.
    /// Leuchtband (`glow`) und Punkte (`dots`) kommen danach.
    pub fn compose(&mut self, pages: &[&Renderer], pos: f32) {
        self.buf.fill(0);
        self.from_menu = false;
        self.key = "pages".into();
        let (w, h) = (self.w, self.h);
        for (i, p) in pages.iter().enumerate() {
            if p.w != w || p.h != h {
                continue;
            }
            // Seite i beginnt um `shift` Pixel versetzt (nach rechts positiv)
            let shift = ((i as f32 - pos) * w as f32).round() as i64;
            let lo = shift.max(0);
            let hi = (w as i64).min(w as i64 + shift);
            if lo >= hi {
                continue;
            }
            let (lo, hi) = (lo as usize, hi as usize);
            let (slo, shi) = ((lo as i64 - shift) as usize, (hi as i64 - shift) as usize);
            for y in 0..h {
                let row = y * w;
                self.buf[row + lo..row + hi].copy_from_slice(&p.buf[row + slo..row + shi]);
            }
        }
    }

    /// Seite von unten über das Bild schieben (`up` 0 = noch nicht zu sehen, 1 = ganz)
    pub fn slide_up(&mut self, page: &Renderer, up: f32) {
        if page.w != self.w || page.h != self.h {
            return;
        }
        let top = ((1.0 - up.clamp(0.0, 1.0)) * self.h as f32).round() as usize * self.w;
        let n = self.buf.len() - top;
        self.buf[top..].copy_from_slice(&page.buf[..n]);
    }

    /// Punkte unten in der Mitte (eine pro Seite): die aktuelle ist ein breiter weißer Strich, beim Wischen fließend.
    pub fn dots(&mut self, n: usize, pos: f32) {
        if n < 2 {
            return;
        }
        let (gap, r, y) = (22.0, 5.0, self.h as f32 - 34.0);
        let widths: Vec<f32> = (0..n).map(|i| 2.0 * r + 14.0 * (1.0 - (i as f32 - pos).abs()).max(0.0)).collect();
        let total: f32 = widths.iter().sum::<f32>() + gap * (n - 1) as f32;
        let mut x = (self.w as f32 - total) / 2.0;
        for (i, dw) in widths.iter().enumerate() {
            let k = (1.0 - (i as f32 - pos).abs()).max(0.0);
            let g = (0x60 as f32 + (0xff - 0x60) as f32 * k) as u32;
            self.fill_rrect(x, y - r, *dw, 2.0 * r, r, g << 16 | g << 8 | g);
            x += dw + gap;
        }
    }

    /// Lautstärke-Anzeige oben in der Mitte (über allem, nach `glow` und `dots`): dunkle Pille mit Lautsprecher,
    /// Balken und Prozentzahl. `value` 0..100 (darf zwischen zwei Werten gleiten), `a` 0..1 = Ein-/Ausblenden
    /// (rutscht dabei ein Stück von oben herein).
    pub fn volume_hud(&mut self, value: f32, a: f32) {
        let a = a.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let v = value.clamp(0.0, 100.0);
        // senkrechte Pille am rechten Rand, neben den Ecken für lauter (oben) und leiser (unten); gleitet von rechts herein
        let (pw, ph) = (VOL_W, VOL_H);
        let ease = 1.0 - (1.0 - a) * (1.0 - a);
        let x = self.w as f32 - VOL_RIGHT - pw + (VOL_RIGHT + pw) * (1.0 - ease) * 0.5;
        let y = (self.h as f32 - ph) / 2.0 + 14.0;
        self.fade = a * 0.94;
        self.fill_rrect(x - 1.5, y - 1.5, pw + 3.0, ph + 3.0, pw / 2.0 + 1.5, 0x48484a);
        self.fill_rrect(x, y, pw, ph, pw / 2.0, 0x1c1c1e);
        self.fade = a;
        // Füllung von unten, genau in der Form der Pille (oben gerade abgeschnitten)
        let fill = ph * v / 100.0;
        if fill > 0.0 {
            self.fill_rrect_below(x, y, pw, ph, pw / 2.0, 0xffffff, y + ph - fill);
        }
        // Lautsprecher unten in der Pille: dunkel auf der weißen Füllung, sonst hell
        let (ix, cy) = (x + pw / 2.0 - 10.0, y + ph - 30.0);
        let icon = if fill > 44.0 { 0x1c1c1e } else if v < 0.5 { 0x8a8a8a } else { 0xffffff };
        self.fill_rrect(ix - 2.0, cy - 5.0, 7.0, 10.0, 1.5, icon);
        self.fill_tri([(ix + 3.0, cy - 5.0), (ix + 12.0, cy - 11.0), (ix + 12.0, cy + 11.0)], icon);
        self.fill_tri([(ix + 3.0, cy - 5.0), (ix + 12.0, cy + 11.0), (ix + 3.0, cy + 5.0)], icon);
        if v < 0.5 {
            self.thick_line((ix + 15.0, cy - 5.0), (ix + 23.0, cy + 5.0), 2.2, icon);
            self.thick_line((ix + 15.0, cy + 5.0), (ix + 23.0, cy - 5.0), 2.2, icon);
        } else {
            self.ring_arc(ix + 12.0, cy, 6.0, 2.2, icon);
            if v >= 50.0 {
                self.ring_arc(ix + 12.0, cy, 11.0, 2.2, icon);
            }
        }
        // Zahl über der Pille
        self.text(&format!("{}", v.round() as u32), 24.0, x + pw / 2.0, y - 14.0, 0xffffff, 1, 80.0);
        self.fade = 1.0;
    }

    /// Bogen (rechte Hälfte eines Rings um cx/cy, ±45°) mit weicher Kante, für die Schallwellen
    fn ring_arc(&mut self, cx: f32, cy: f32, r: f32, thick: f32, color: u32) {
        let ext = r + thick;
        for py in (cy - ext).floor() as i32..(cy + ext).ceil() as i32 {
            for px in cx.floor() as i32..(cx + ext).ceil() as i32 {
                let (dx, dy) = (px as f32 + 0.5 - cx, py as f32 + 0.5 - cy);
                if dx <= 0.0 || dy.abs() > dx * 1.1 {
                    continue;
                }
                let d = ((dx * dx + dy * dy).sqrt() - r).abs();
                self.blend(px, py, color, (thick / 2.0 + 0.5 - d).clamp(0.0, 1.0));
            }
        }
    }

    /// Unterer Kreisbogen (Lächeln) um (cx, cy) mit Radius `r`, halber Öffnung `half_angle` (rad) und runden Enden
    fn smile_arc(&mut self, cx: f32, cy: f32, r: f32, half_angle: f32, thick: f32, color: u32) {
        let (sa, ca) = (half_angle.sin(), half_angle.cos());
        let (ex, ey) = (r * sa, r * ca);
        let pad = thick / 2.0 + 2.0;
        let x0 = (cx - ex - pad).floor() as i32;
        let x1 = (cx + ex + pad).ceil() as i32;
        let y0 = (cy + ey - pad).floor() as i32;
        let y1 = (cy + r + pad).ceil() as i32;
        for py in y0..=y1 {
            for px in x0..=x1 {
                let (ax, dy) = ((px as f32 + 0.5 - cx).abs(), py as f32 + 0.5 - cy);
                let d = if dy > 0.0 && ax * ca < dy * sa {
                    ((ax * ax + dy * dy).sqrt() - r).abs()
                } else {
                    ((ax - ex).powi(2) + (dy - ey).powi(2)).sqrt()
                };
                self.blend(px, py, color, (thick / 2.0 + 0.5 - d).clamp(0.0, 1.0));
            }
        }
    }

    /// Begrüßung („Hallo“, Augen öffnen sich und blinzeln) oder Abschied („Auf Wiedersehen“, Augen schließen sich).
    /// `p` 0..1 = Fortschritt, `level` 0..100 = Helligkeit (nachts dunkler).
    pub fn draw_greet(&mut self, kind: Greet, p: f32, level: u32) {
        let p = p.clamp(0.0, 1.0);
        self.key = "greet".into();
        self.clear_page();
        let lvl = level.min(100) as f32 / 100.0;
        let dim = if level <= 30 { 0.65 } else { 1.0 };
        let ease_out = |x: f32| {
            let t = 1.0 - x.clamp(0.0, 1.0);
            1.0 - t * t * t
        };
        let (cx, cy) = (self.w as f32 / 2.0, self.h as f32 / 2.0);
        let (alpha, open, smile_a, face_dy, text_dy, eye_col, smile_col, text_col, label, text_px, glow_a) = match kind {
            Greet::Hello => {
                let enter = smoothstep(0.0, 0.28, p);
                let exit = 1.0 - smoothstep(0.76, 1.0, p);
                let a = enter * exit;
                let mut open = smoothstep(0.04, 0.30, p);
                // kurzes freundliches Blinzeln in der Mitte
                let blink = smoothstep(0.0, 1.0, 1.0 - ((p - 0.54).abs() / 0.065).clamp(0.0, 1.0));
                open *= 1.0 - 0.92 * blink;
                let face_dy = 14.0 * (1.0 - ease_out(p / 0.30)) - 6.0 * smoothstep(0.76, 1.0, p);
                let text_dy = 22.0 * (1.0 - ease_out(p / 0.34)) - 8.0 * smoothstep(0.76, 1.0, p);
                let smile_a = smoothstep(0.14, 0.38, p) * exit;
                let glow_a = 0.85 * smoothstep(0.0, 0.25, p) * (1.0 - smoothstep(0.72, 1.0, p));
                (a, open, smile_a, face_dy, text_dy, 0xf4faff, 0x8be2ff, 0xffffff, "Hallo", 82.0, glow_a)
            }
            Greet::Bye => {
                let enter = smoothstep(0.0, 0.20, p);
                let exit = 1.0 - smoothstep(0.68, 1.0, p);
                let a = enter * exit;
                let open = 1.0 - smoothstep(0.26, 0.58, p);
                let face_dy = -8.0 * (1.0 - ease_out(p / 0.22)) + 6.0 * (1.0 - open) + 12.0 * smoothstep(0.68, 1.0, p);
                let text_dy = -8.0 * (1.0 - ease_out(p / 0.22)) + 16.0 * smoothstep(0.68, 1.0, p);
                let smile_a = a * (0.45 + 0.55 * open);
                let glow_a = 0.75 * enter * (1.0 - smoothstep(0.55, 0.96, p));
                (a, open, smile_a, face_dy, text_dy, 0xf2efe8, 0xc9c2b8, 0xf2f0eb, "Auf Wiedersehen", 58.0, glow_a)
            }
        };
        // weiches Rand-Leuchten passend zur Stimmung
        let glow_k = glow_a * lvl;
        if glow_k > 0.002 {
            for &(i, a, ang) in &self.band {
                let ang = ang as f32 / 65535.0;
                let col = match kind {
                    Greet::Hello => {
                        let w = 0.5 + 0.5 * ((ang - p * 0.75) * 2.0 * PI).sin();
                        (42.0 + (30.0 - 42.0) * w, 130.0 + (220.0 - 130.0) * w, 255.0 + (215.0 - 255.0) * w)
                    }
                    Greet::Bye => {
                        let w = smoothstep(0.15, 0.80, p);
                        (255.0 + (90.0 - 255.0) * w, 155.0 + (115.0 - 155.0) * w, 70.0 + (235.0 - 70.0) * w)
                    }
                };
                let k = (glow_k * (a as f32 / 255.0)).clamp(0.0, 1.0);
                let px = &mut self.buf[i as usize];
                let mix = |sh: u32, c: f32| (((*px >> sh) & 0xff) as f32 * (1.0 - k) + c * k) as u32;
                *px = mix(16, col.0) << 16 | mix(8, col.1) << 8 | mix(0, col.2);
            }
        }
        // Gesicht: zwei gerundete Augen + sanftes Lächeln
        let eye_y = cy - 58.0 + face_dy;
        let eye_dx = 44.0;
        let ew = 26.0 + 8.0 * (1.0 - open);
        let eh = 6.0 + 40.0 * open;
        let er = ew.min(eh) / 2.0;
        if alpha > 0.004 {
            self.fade = alpha * dim;
            self.fill_rrect(cx - eye_dx - ew / 2.0, eye_y - eh / 2.0, ew, eh, er, eye_col);
            self.fill_rrect(cx + eye_dx - ew / 2.0, eye_y - eh / 2.0, ew, eh, er, eye_col);
            self.text(label, text_px, cx, cy + 94.0 + text_dy, text_col, 1, self.w as f32 - 2.0 * GLOW);
        }
        if smile_a > 0.004 {
            self.fade = smile_a * dim;
            self.smile_arc(cx, eye_y + 18.0, 34.0, 0.72, 5.5, smile_col);
        }
        self.fade = 1.0;
    }

    /// Zuhör-Gesicht: das fertige Bild (Uhr) gleitet um `k` (0..1) nach links hinaus, von rechts kommt das Gesicht
    /// aus der Begrüßung herein. Augen blinzeln ab und zu; der Mund zeigt, was gerade passiert:
    /// zuhören = kleines Lächeln, Sprache erkannt = pulsierendes „o“, nachdenken = Augen wandern, sprechen = Mund bewegt sich.
    pub fn listen_face(&mut self, k: f32, mode: Mode, t_ms: u64, level: u32) {
        let k = k.clamp(0.0, 1.0);
        if k <= 0.001 {
            return;
        }
        let e = smoothstep(0.0, 1.0, k);
        let (w, h) = (self.w, self.h);
        let shift = ((e * w as f32).round() as usize).min(w);
        for y in 0..h {
            let row = &mut self.buf[y * w..(y + 1) * w];
            row.copy_within(shift.., 0);
            row[w - shift..].fill(0);
        }
        let dim = if level <= 30 { 0.65 } else { 1.0 };
        let t = t_ms as f32 / 1000.0;
        let cx = w as f32 / 2.0 + (1.0 - e) * w as f32;
        let cy = h as f32 / 2.0;
        // Blinzeln etwa alle 4 Sekunden, kurz
        let ph = (t % 4.0) / 4.0;
        let blink = 1.0 - ((ph - 0.96).abs() / 0.025).clamp(0.0, 1.0);
        let mut open = 1.0 - 0.9 * blink;
        let (mut look_x, mut look_y) = (0.0, 0.0);
        let (label, col) = match mode {
            Mode::Thinking => {
                look_x = 10.0 * (t * 1.6).sin();
                look_y = -8.0;
                ("Moment …", 0xffd58a)
            }
            Mode::Talking => ("", 0x8be2ff),
            Mode::Speech => {
                open = open.max(0.0) * 1.08;
                ("Ich höre zu …", 0x8be2ff)
            }
            _ => ("Ich höre zu …", 0x8be2ff),
        };
        let eye_y = cy - 58.0 + look_y;
        let eye_dx = 44.0;
        let ew = 26.0 + 8.0 * (1.0 - open);
        let eh = 6.0 + 40.0 * open.min(1.1);
        let er = ew.min(eh) / 2.0;
        self.fade = e * dim;
        self.fill_rrect(cx - eye_dx - ew / 2.0 + look_x, eye_y - eh / 2.0, ew, eh, er, 0xf4faff);
        self.fill_rrect(cx + eye_dx - ew / 2.0 + look_x, eye_y - eh / 2.0, ew, eh, er, 0xf4faff);
        let mouth_y = cy - 58.0 + 30.0;
        match mode {
            Mode::Speech => {
                // „o“: hört gerade Sprache, pulsiert leicht
                let d = 18.0 + 5.0 * (t * 7.0).sin().abs();
                self.fill_rrect(cx - d / 2.0, mouth_y + 10.0 - d / 2.0, d, d, d / 2.0, col);
            }
            Mode::Talking => {
                // Mund bewegt sich beim Sprechen
                let m = 0.5 + 0.5 * ((t * 11.0).sin() * 0.6 + (t * 17.0).sin() * 0.4);
                let mh = 6.0 + 18.0 * m;
                self.fill_rrect(cx - 22.0, mouth_y + 10.0 - mh / 2.0, 44.0, mh, mh.min(44.0) / 2.0, col);
            }
            Mode::Thinking => {
                self.fill_rrect(cx - 16.0, mouth_y + 8.0, 32.0, 6.0, 3.0, col);
            }
            _ => self.smile_arc(cx, eye_y + 18.0 - look_y, 34.0, 0.72, 5.5, col),
        }
        if !label.is_empty() {
            self.text(label, 50.0, cx, cy + 94.0, 0xffffff, 1, w as f32 - 2.0 * GLOW);
        }
        self.fade = 1.0;
    }

    /// Leuchtband für diesen Zeitpunkt (ms) zeichnen. `level` = Helligkeit 0..100 (Nachtmodus), `timer` = (Rest, gesamt) in s.
    pub fn glow(&mut self, mode: Mode, t: u64, level: u32, timer: Option<(u32, u32)>) {
        let lvl = level.min(100) as f32 / 100.0;
        let timer = timer.filter(|(l, tot)| *l > 0 && *tot > 0 && matches!(mode, Mode::Idle | Mode::Muted));
        // Farbe (r,g,b) und Helligkeit je Winkel (0..1) als Funktion
        let (col, kind): ((f32, f32, f32), u8) = match (mode, timer) {
            (_, Some(_)) => ((0.0, 229.0, 229.0), 9),
            (Mode::Listening, _) => ((42.0, 107.0, 255.0), 0),
            (Mode::Speech, _) => ((42.0, 107.0, 255.0), 1),
            (Mode::Talking, _) => ((35.0, 209.0, 96.0), 2),
            (Mode::Ringing, _) => ((0.0, 229.0, 229.0), 3),
            (Mode::Muted, _) => ((230.0, 194.0, 0.0), 1),
            (Mode::Thinking, _) => ((255.0, 106.0, 0.0), 4),
            (Mode::Connecting, _) => ((255.0, 255.0, 255.0), 5),
            (Mode::Offline, _) => ((255.0, 42.0, 42.0), 6),
            (Mode::Setup, _) => ((200.0, 0.0, 255.0), 1),
            (Mode::Idle, _) => ((0.0, 0.0, 0.0), 8),
        };
        let uniform = match kind {
            0 => 0.17 + 0.83 * tri(t, 2000),
            1 => 1.0,
            2 => 0.25 + 0.75 * tri(t, 2000),
            3 => if (t / 250) % 2 == 0 { 1.0 } else { 0.0 },
            6 => if (t / 700) % 2 == 0 { 1.0 } else { 0.0 },
            _ => 1.0,
        };
        // Timer: Bogen wird kürzer und dreht schneller (wie der Ring)
        let (arc_len, arc_pos) = match timer {
            Some((left, total)) => {
                let frac = (left as f32 / total as f32).clamp(0.03, 1.0);
                let inv = 1.0 - frac;
                let rps = 0.12 + 1.6 * inv * inv * inv + if frac < 0.15 { 3.5 * (0.15 - frac) / 0.15 } else { 0.0 };
                (frac, (t as f32 / 1000.0 * rps) % 1.0)
            }
            None => (0.0, 0.0),
        };
        let think_pos = (t % 1100) as f32 / 1100.0;
        let conn_pos = (t % 1400) as f32 / 1400.0;
        for &(i, a, ang) in &self.band {
            let ang = ang as f32 / 65535.0;
            let v = match kind {
                4 => {
                    let tail = arc(think_pos, ang, 0.3);
                    0.08 + 0.92 * tail * tail
                }
                5 => arc(conn_pos, ang, 0.12) * 0.5,
                9 => {
                    // Bogen hinter dem Kopf, mit weichen Enden
                    let d = (arc_pos - ang).rem_euclid(1.0); // 0 = am Kopf, wächst nach hinten
                    let soft = HEAD_SOFT.min(arc_len / 2.0);
                    let body = smoothstep(arc_len, arc_len - soft, d); // Ende des Bogens
                    let ahead = smoothstep(1.0 - soft, 1.0, d); // knapp vor dem Kopf
                    body.max(ahead)
                }
                8 => 0.0,
                _ => uniform,
            };
            let k = v * lvl * (a as f32 / 255.0);
            // über den Inhalt legen (die Seiten gehen bis an den Rand), nicht ersetzen
            let p = &mut self.buf[i as usize];
            let mix = |sh: u32, c: f32| (((*p >> sh) & 0xff) as f32 * (1.0 - k) + c * k) as u32;
            *p = mix(16, col.0) << 16 | mix(8, col.1) << 8 | mix(0, col.2);
        }
    }
}

// ---- Framebuffer ----

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Bitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct VarInfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transp: Bitfield,
    rest: [u32; 20],
}
#[repr(C)]
struct FixInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    typ: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    caps: u16,
    reserved: [u16; 2],
}

pub struct Fb {
    map: memmap2::MmapMut,
    pub w: usize,
    pub h: usize,
    stride: usize,
    bpp: usize,
    ro: u32,
    go: u32,
    bo: u32,
    rl: u32,
    gl: u32,
    bl: u32,
    /// um 180 Grad gedreht ausgeben (Display steht auf dem Kopf)
    pub flip: bool,
    _file: std::fs::File,
}

impl Fb {
    pub fn open(path: &str) -> Result<Fb, String> {
        use std::os::fd::AsRawFd;
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(|e| format!("{path}: {e}"))?;
        let fd = file.as_raw_fd();
        let mut var = VarInfo::default();
        let mut fix: FixInfo = unsafe { std::mem::zeroed() };
        // FBIOGET_VSCREENINFO = 0x4600, FBIOGET_FSCREENINFO = 0x4602
        if unsafe { libc::ioctl(fd, 0x4600, &mut var) } != 0 || unsafe { libc::ioctl(fd, 0x4602, &mut fix) } != 0 {
            return Err("ioctl auf dem Framebuffer fehlgeschlagen".into());
        }
        let map = unsafe { memmap2::MmapOptions::new().len(fix.smem_len as usize).map_mut(&file) }.map_err(|e| e.to_string())?;
        Ok(Fb {
            map,
            w: var.xres as usize,
            h: var.yres as usize,
            stride: fix.line_length as usize,
            bpp: var.bits_per_pixel as usize,
            ro: var.red.offset,
            go: var.green.offset,
            bo: var.blue.offset,
            rl: var.red.length,
            gl: var.green.length,
            bl: var.blue.length,
            flip: false,
            _file: file,
        })
    }

    /// Textmodus abschalten (kein Cursor, keine Konsolenausgabe über dem Bild)
    pub fn graphics_mode() {
        use std::os::fd::AsRawFd;
        if let Ok(tty) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty1") {
            unsafe { libc::ioctl(tty.as_raw_fd(), 0x4B3A, 1) }; // KDSETMODE, KD_GRAPHICS
            std::mem::forget(tty); // offen lassen, sonst geht der Modus beim Schließen zurück
        }
    }

    pub fn blit(&mut self, buf: &[u32], w: usize, h: usize) {
        let (ow, oh) = (w.min(self.w), h.min(self.h));
        let (bytes, stride) = (self.bpp / 8, self.stride);
        for y in 0..oh {
            let ty = if self.flip { oh - 1 - y } else { y };
            let row = &mut self.map[ty * stride..ty * stride + ow * bytes];
            for x in 0..ow {
                let p = buf[y * w + x];
                let x = if self.flip { ow - 1 - x } else { x };
                let (r, g, b) = ((p >> 16) & 0xff, (p >> 8) & 0xff, p & 0xff);
                let v = (r >> (8 - self.rl.min(8))) << self.ro | (g >> (8 - self.gl.min(8))) << self.go | (b >> (8 - self.bl.min(8))) << self.bo;
                match bytes {
                    4 => row[x * 4..x * 4 + 4].copy_from_slice(&v.to_le_bytes()),
                    2 => row[x * 2..x * 2 + 2].copy_from_slice(&(v as u16).to_le_bytes()),
                    3 => row[x * 3..x * 3 + 3].copy_from_slice(&v.to_le_bytes()[..3]),
                    _ => {}
                }
            }
        }
    }
}

// ---- Hintergrundbeleuchtung ----

/// Hintergrundbeleuchtung des Displays (/sys/class/backlight/*), z. B. beim offiziellen 7"-Display.
pub struct Backlight {
    path: std::path::PathBuf,
    max: u32,
    last: Option<u32>,
}

impl Backlight {
    pub fn find() -> Option<Backlight> {
        let dir = std::fs::read_dir("/sys/class/backlight").ok()?.flatten().next()?.path();
        let max = std::fs::read_to_string(dir.join("max_brightness")).ok()?.trim().parse().ok()?;
        Some(Backlight { path: dir.join("brightness"), max, last: None })
    }

    /// Ganz aus (Nachtmodus)
    pub fn off(&mut self) {
        if self.last != Some(0) {
            self.last = Some(0);
            if let Err(e) = std::fs::write(&self.path, "0") {
                tracing::debug!("Hintergrundbeleuchtung: {e}");
            }
        }
    }

    /// Helligkeit in Prozent (nie ganz aus, die Uhr soll lesbar bleiben). Schreibt nur bei Änderung.
    pub fn set(&mut self, percent: u32) {
        let v = (self.max * percent.clamp(1, 100) / 100).max(1);
        if self.last != Some(v) {
            self.last = Some(v);
            if let Err(e) = std::fs::write(&self.path, v.to_string()) {
                tracing::debug!("Hintergrundbeleuchtung: {e}");
            }
        }
    }
}

// ---- Zeit ----

/// Heutiges Datum (Jahr, Monat, Tag) in der Ortszeit
pub fn local_date() -> (i64, u32, u32) {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        (tm.tm_year as i64 + 1900, tm.tm_mon as u32 + 1, tm.tm_mday as u32)
    }
}

pub fn local_hhmm() -> (String, u32) {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        (format!("{:02}:{:02}", tm.tm_hour, tm.tm_min), tm.tm_hour as u32)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn antwort_karten() {
        let mut r = Renderer::new(800, 480);
        let q = |heard: &str, answer: &str| Card { heard: heard.into(), answer: answer.into(), ..Card::default() };
        let long = "Heute hast du erst um 9:30 Uhr Unterricht, weil Mathe ausfällt. Danach kommen Englisch und zwei Stunden Technik in Raum 204. 🎉 ".repeat(4);
        let cases = [
            ("heard", q("Wie viel ist siebzehn mal dreiundzwanzig", "")),
            ("answer", q("Wann fängt morgen die Schule an?", "Morgen um **9:30 Uhr**, Mathe fällt aus – „schlaf aus“.")),
            ("long", q("Was steht heute an?", &long)),
            ("waiting", Card { heard: "Was sind meine Hausaufgaben?".into(), waiting: true, ..Card::default() }),
            ("big", Card { heard: "Was ist 17 mal 23?".into(), title: "17 × 23".into(), big: "391".into(), ..Card::default() }),
            ("list", Card { heard: "Was brauche ich für Pfannkuchen?".into(), title: "Pfannkuchen".into(), lines: ["250 g Mehl", "3 Eier", "½ l Milch", "1 Prise Salz", "1 EL Zucker", "Butter"].map(String::from).to_vec(), ..Card::default() }),
            ("hours", Card { heard: "Wann hat der Bäcker offen?".into(), title: "Bäcker".into(), big: "6:00 – 18:30".into(), lines: vec!["Samstag 7:00 – 13:00".into()], ..Card::default() }),
        ];
        for (name, c) in &cases {
            assert!(r.set_card(c));
            assert!(!r.set_card(c), "gleiches Bild: nicht neu zeichnen");
            assert!(r.buf.iter().any(|&p| p != 0));
            if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
                dump(&r, &format!("{dir}/card-{name}.ppm"));
            }
        }
        assert_eq!(r.clean("**Hallo** 🎉  du"), "Hallo du");
    }

    /// Schreibt Beispielbilder als PPM nach $PI_PREVIEW_DIR (zum Ansehen), prüft sonst nur, dass nichts abstürzt.
    #[test]
    fn render_all_modes() {
        let mut r = Renderer::new(800, 480);
        r.set_clock("14:07", "Kein Netzwerk · WLAN einrichten", 255);
        for (i, m) in [Mode::Idle, Mode::Listening, Mode::Thinking, Mode::Talking, Mode::Ringing, Mode::Muted, Mode::Offline, Mode::Connecting, Mode::Setup].iter().enumerate() {
            r.glow(*m, 330, 100, None);
            if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
                dump(&r, &format!("{dir}/{i}-{m:?}.ppm"));
            }
        }
        r.glow(Mode::Idle, 1000, 100, Some((40, 60)));
        if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
            dump(&r, &format!("{dir}/9-timer.ppm"));
        }
        assert!(r.buf.iter().any(|&p| p != 0));
    }

    /// Spotify-Screen mit Cover-Ersatz (Verlauf) und ohne Cover, Display aus
    #[test]
    fn render_media() {
        let mut r = Renderer::new(800, 480);
        let n = 64;
        let px = (0..n * n).map(|i| (((i % n) * 4) as u32) << 16 | (((i / n) * 3) as u32) << 8 | 0x60).collect();
        let cover = Cover { url: "x".into(), w: n, h: n, px };
        let v = MediaView {
            track: "Ein sehr langer Liedtitel, der nicht mehr in die Zeile passt",
            artist: "Beyoncé, Sigur Rós, Mø",
            playing: true,
            position_ms: 83_000,
            duration_ms: 215_000,
            cover: Some(&cover),
            clock: "23:41",
        };
        assert!(r.set_media(&v));
        assert!(!r.set_media(&v), "gleiches Bild: nicht neu zeichnen");
        r.glow(Mode::Talking, 500, 100, None);
        if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
            dump(&r, &format!("{dir}/media-playing.ppm"));
        }
        assert!(r.set_media(&MediaView { playing: false, cover: None, track: "Kurz", ..v }));
        r.glow(Mode::Idle, 0, 100, None);
        if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
            dump(&r, &format!("{dir}/media-paused.ppm"));
        }
        assert!(r.blank());
        assert!(r.buf.iter().all(|&p| p == 0));
        assert!(!r.blank());
        assert!(r.set_clock("07:00", "", 255), "nach dem Ausschalten zeichnet die Uhr wieder");
    }

    #[test]
    fn knoepfe_treffen() {
        let l = layout(800, 480);
        assert_eq!(hit(800, 480, l.btn_x[1], l.btn_y), Some(Button::Toggle));
        assert_eq!(hit(800, 480, l.btn_x[0] - 10.0, l.btn_y + 20.0), Some(Button::Prev));
        assert_eq!(hit(800, 480, l.btn_x[2] + 10.0, l.btn_y - 20.0), Some(Button::Next));
        assert_eq!(hit(800, 480, l.cover_x + 50.0, l.btn_y), None, "aufs Cover tippen ist kein Knopf");
        assert_eq!(hit(800, 480, l.btn_x[1], l.cover_y), None);
        assert!(l.cover >= 300.0, "Cover groß: {}", l.cover);
        assert!(l.text_x + l.text_w <= 800.0 - GLOW, "Text bleibt innerhalb des Leuchtbands");
    }

    #[test]
    fn cover_jpeg() {
        assert!(decode_cover("x", b"kein jpeg", 320).is_err());
        let c = decode_cover("x", include_bytes!("../tests-data/cover.jpg"), 320).unwrap();
        assert_eq!((c.w, c.h), (320, 320), "640er Cover von Spotify → 320");
        let p = c.px[160 * 320 + 160];
        assert!(((p >> 16) as i32 - 200).abs() < 8 && ((p >> 8 & 0xff) as i32 - 40).abs() < 8, "Farbe stimmt: {p:06x}");
        let g = decode_cover("x", include_bytes!("../tests-data/gray.jpg"), 320).unwrap();
        assert_eq!(g.w, 300);
    }

    /// Seiten nebeneinander: ruhig, halb gewischt, mit Punkten; Mittelfläche verschiebt sich, Rand bleibt frei
    #[test]
    fn seiten_und_punkte() {
        let (w, h) = (800, 480);
        let mut clock = Renderer::new(w, h);
        clock.set_clock("14:07", "Kein Netzwerk · WLAN einrichten", 255);
        let mut timer = Renderer::new(w, h);
        assert!(timer.set_timer(754, 900, "14:07"));
        assert!(!timer.set_timer(754, 900, "14:07"));
        assert!(timer.set_timer(3725, 7200, "14:07"), "über eine Stunde: h:mm:ss");
        let mut media = Renderer::new(w, h);
        media.set_media(&MediaView { track: "Lied", artist: "Jemand", playing: true, position_ms: 1000, duration_ms: 9000, cover: None, clock: "14:07" });
        let mut out = Renderer::new(w, h);
        out.buf.fill(0x123456); // Reste (z. B. vom Menü) müssen weg
        for (name, pos) in [("0", 0.0), ("0.5", 0.5), ("1", 1.0), ("1.7", 1.7), ("2", 2.0)] {
            out.compose(&[&clock, &timer, &media], pos);
            out.glow(Mode::Idle, 0, 100, Some((754, 900)));
            out.dots(3, pos);
            if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
                dump(&out, &format!("{dir}/seiten-{name}.ppm"));
            }
        }
        assert!(!out.buf.contains(&0x123456), "nichts vom alten Bild übrig");
        // ruhig auf Seite 1: genau die Timer-Seite, bis an den Rand
        out.compose(&[&clock, &timer, &media], 1.0);
        assert!(out.buf == timer.buf);
        // halb gewischt: Uhr um eine halbe Breite nach links verschoben
        out.compose(&[&clock, &timer, &media], 0.5);
        for y in (0..h).step_by(7) {
            for x in (w / 2..w).step_by(5) {
                assert_eq!(out.buf[y * w + x - w / 2], clock.buf[y * w + x]);
            }
        }
    }

    #[test]
    fn gedreht_ausgeben() {
        let map = memmap2::MmapMut::map_anon(3 * 2 * 4).unwrap();
        let file = std::fs::File::open("/dev/null").unwrap();
        let mut fb = Fb { map, w: 3, h: 2, stride: 12, bpp: 32, ro: 16, go: 8, bo: 0, rl: 8, gl: 8, bl: 8, flip: false, _file: file };
        let px = |fb: &Fb| fb.map.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect::<Vec<_>>();
        fb.blit(&[1, 2, 3, 4, 5, 6], 3, 2);
        assert_eq!(px(&fb), [1, 2, 3, 4, 5, 6]);
        fb.flip = true;
        fb.blit(&[1, 2, 3, 4, 5, 6], 3, 2);
        assert_eq!(px(&fb), [6, 5, 4, 3, 2, 1], "180 Grad");
    }

    /// Aufgaben-Seite: leer, ein paar (eine abgehakt) und mehr als passen; Treffer der Knöpfe und Zeilen
    #[test]
    fn aufgaben_seite() {
        let (w, h) = (800, 480);
        let mut r = Renderer::new(w, h);
        let row = |t: &str, s: &str, d: bool| (t.to_string(), s.to_string(), d);
        let few = vec![
            row("Bewerbung an cloud4you schicken", "bis 11.12. · wichtig", false),
            row("Milch kaufen", "", true),
            row("Themenblatt von Herrn Samarajiwa unterschreiben lassen, bevor die Frist abläuft", "überfällig", false),
        ];
        let many: Vec<_> = (0..10).map(|i| row(&format!("Aufgabe {i}"), "", false)).collect();
        for (name, rows, status) in [("leer", vec![], ""), ("ein-paar", few, ""), ("viele", many, ""), ("fehler", vec![], "Aufgaben sind am Server nicht eingerichtet")] {
            let open = rows.iter().filter(|x| !x.2).count();
            assert!(r.set_tasks(&TasksView { rows: &rows, open, status }));
            assert!(!r.set_tasks(&TasksView { rows: &rows, open, status }), "gleiches Bild: nicht neu zeichnen");
            if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
                dump(&r, &format!("{dir}/aufgaben-{name}.ppm"));
            }
        }
        let max = task_rows(h);
        assert_eq!(max, 6);
        assert_eq!(tasks_hit(w, h, 60.0, 40.0, 3), Some(TasksHit::Add));
        assert_eq!(tasks_hit(w, h, w as f32 - 40.0, 40.0, 3), Some(TasksHit::Talk), "Sprechen ganz rechts");
        assert_eq!(tasks_hit(w, h, 300.0, TASKS_TOP + 10.0, 3), Some(TasksHit::Row(0)));
        assert_eq!(tasks_hit(w, h, 300.0, TASKS_TOP + 3.5 * TASK_ROW, 3), None, "unter der letzten Aufgabe");
        assert_eq!(tasks_hit(w, h, 300.0, TASKS_TOP + (max as f32 - 0.5) * TASK_ROW, 10), Some(TasksHit::More));
        assert!(in_head(40.0) && !in_head(TASKS_TOP + 5.0), "Kopfzeile gehört der Seite");
    }

    /// Die vollen Seiten so, wie sie am Display ankommen: nichts abgeschnitten, auch wenn der Rand leuchtet
    #[test]
    fn seiten_bis_an_den_rand() {
        let (w, h) = (800, 480);
        let mut week = Renderer::new(w, h);
        let rows: Vec<(String, String, bool)> = ["Mo 7", "Di 8", "Mi 9", "Do 10", "Fr 11", "Sa 12", "So 13"]
            .iter()
            .enumerate()
            .map(|(i, d)| (d.to_string(), if i < 5 { "08:00 TPh  ·  09:55 M  ·  11:40 AT  ·  14:00 D".into() } else { String::new() }, i == 0))
            .collect();
        week.set_week(&WeekView { title: "7. Dez – 13. Dez", rows: &rows, status: "" });
        let mut home = Renderer::new(w, h);
        let tiles: Vec<(String, String, bool)> = (0..9).map(|i| (format!("Lampe {i}"), "An · 60 %".into(), i % 2 == 0)).collect();
        home.set_home(&HomeView { tiles: &tiles, status: "" });
        let mut out = Renderer::new(w, h);
        // Favoriten halb von unten hereingeschoben
        out.compose(&[&week], 0.0);
        out.slide_up(&home, 0.5);
        assert_eq!(out.buf[..w * h / 2], week.buf[..w * h / 2]);
        assert_eq!(out.buf[w * h / 2..], home.buf[..w * h / 2]);
        if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
            dump(&out, &format!("{dir}/favoriten-halb.ppm"));
        }
        for (name, page) in [("woche", &week), ("home", &home)] {
            for (mode_name, mode) in [("ruhig", Mode::Idle), ("hoert", Mode::Speech)] {
                out.compose(&[page], 0.0);
                out.glow(mode, 0, 100, None);
                out.dots(7, 5.0);
                if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
                    dump(&out, &format!("{dir}/rand-{name}-{mode_name}.ppm"));
                }
            }
        }
        out.compose(&[&week], 0.0);
        out.glow(Mode::Idle, 0, 100, None);
        assert!(out.buf == week.buf, "ruhig: genau die Seite");
        assert_ne!(out.buf[100 * w + 34], 0, "Zeile links außen sichtbar");
        assert_ne!(out.buf[100 * w + 766], 0, "Zeile rechts außen sichtbar");
    }

    /// Lautstärke-Anzeige über der Uhr: halb eingeblendet, ganz, leise/stumm; nachher wieder volle Deckkraft
    #[test]
    fn lautstaerke_anzeige() {
        let (w, h) = (800, 480);
        let mut clock = Renderer::new(w, h);
        clock.set_clock("14:07", "", 255);
        let mut out = Renderer::new(w, h);
        for (name, v, a) in [("70", 70.0, 1.0), ("halb", 40.0, 0.5), ("0", 0.0, 1.0), ("5", 5.0, 1.0), ("20", 20.0, 1.0), ("100", 100.0, 1.0)] {
            out.compose(&[&clock], 0.0);
            out.glow(Mode::Idle, 0, 100, None);
            out.volume_hud(v, a);
            if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
                dump(&out, &format!("{dir}/laut-{name}.ppm"));
            }
        }
        // ganz eingeblendet bei 100 %: Pille rechts, oben weiß gefüllt; links davon und oben die Seite unberührt
        let px = |o: &Renderer, x: usize, y: usize| o.buf[y * w + x];
        let (cx, top) = (w - VOL_RIGHT as usize - VOL_W as usize / 2, (h - VOL_H as usize) / 2 + 14);
        assert_eq!(px(&out, cx, top + 40) & 0xff, 0xff, "Balken voll");
        assert_eq!(px(&out, 400, 300), clock.buf[300 * w + 400], "Mitte unberührt");
        assert_eq!(px(&out, 400, 30), clock.buf[30 * w + 400], "oben frei (Knöpfe der Seiten)");
        out.compose(&[&clock], 0.0);
        out.glow(Mode::Idle, 0, 100, None);
        out.volume_hud(20.0, 1.0);
        assert!((px(&out, cx, top + 40) & 0xff) < 0x40, "leiser: oben dunkel");
        assert_eq!(px(&out, cx, top + VOL_H as usize - 8) & 0xff, 0xff, "unten gefüllt");
        assert_eq!(out.fade, 1.0);
        let before = out.buf.clone();
        out.volume_hud(50.0, 0.0);
        assert_eq!(out.buf, before, "ausgeblendet: nichts gezeichnet");
    }

    /// Songtext: Lied und Künstler stehen ganz oben am Rand
    #[test]
    fn songtext_kopf_oben() {
        let mut r = Renderer::new(800, 480);
        let lines = vec![(0, "Die Zeile davor".to_string()), (1000, "Das ist die Zeile, die gerade gesungen wird".to_string()), (2000, "Und die kommt danach".to_string())];
        assert!(r.set_lyrics(&LyricsView { title: "Ein ziemlich langer Liedname (Remastered 2011)", artist: "Jemand", clock: "14:07", lines: &lines, cur: Some(1), synced: true, status: "" }));
        assert!(r.buf[..800 * 48].iter().any(|&p| p != 0), "Kopf liegt in den obersten Zeilen");
        let mut out = Renderer::new(800, 480);
        out.compose(&[&r], 0.0);
        out.glow(Mode::Speech, 0, 100, None);
        if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
            dump(&r, &format!("{dir}/songtext.ppm"));
            dump(&out, &format!("{dir}/songtext-hoert.ppm"));
        }
    }

    /// Zuhör-Gesicht: Uhr gleitet nach links hinaus, Gesicht kommt von rechts; bei k = 0 bleibt das Bild unverändert
    #[test]
    fn zuhoer_gesicht() {
        let mut clock = Renderer::new(800, 480);
        clock.set_clock("12:34", "", 255);
        let mut r = Renderer::new(800, 480);
        r.compose(&[&clock], 0.0);
        let before = r.buf.clone();
        r.listen_face(0.0, Mode::Listening, 0, 100);
        assert_eq!(r.buf, before);
        for (name, mode, k) in [
            ("zuhoeren-halb", Mode::Listening, 0.5),
            ("zuhoeren", Mode::Listening, 1.0),
            ("sprache", Mode::Speech, 1.0),
            ("nachdenken", Mode::Thinking, 1.0),
            ("spricht", Mode::Talking, 1.0),
        ] {
            r.compose(&[&clock], 0.0);
            r.listen_face(k, mode, 1234, 100);
            assert_eq!(r.fade, 1.0);
            if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
                dump(&r, &format!("{dir}/{name}.ppm"));
            }
        }
    }

    /// Begrüßung („Hallo“) und Abschied („Auf Wiedersehen“): sichtbar in der Mitte, dunkel am Rand, Beleuchtung sanft
    #[test]
    fn begruessung_und_abschied() {
        let mut r = Renderer::new(800, 480);
        for (name, kind, p) in [
            ("hallo-start", Greet::Hello, 0.12),
            ("hallo-mitte", Greet::Hello, 0.38),
            ("hallo-blinzeln", Greet::Hello, 0.54),
            ("tschau-offen", Greet::Bye, 0.22),
            ("tschau-zu", Greet::Bye, 0.60),
        ] {
            r.draw_greet(kind, p, 100);
            assert_eq!(r.fade, 1.0);
            assert!(r.buf.iter().any(|&px| px != 0), "{name}: sichtbar");
            if let Ok(dir) = std::env::var("PI_PREVIEW_DIR") {
                dump(&r, &format!("{dir}/{name}.ppm"));
            }
        }
        // am Ende ganz dunkel, danach setzt blank() sauber auf "off"
        r.draw_greet(Greet::Bye, 1.0, 100);
        assert!(r.buf.iter().all(|&px| px == 0), "am Ende dunkel");
        assert!(r.blank(), "blank erkennt Wechsel auf off");
        // Hintergrundbeleuchtung: beim Hallo hoch, beim Abschied runter
        assert_eq!(Greet::Hello.backlight(0.0, 80), 1);
        assert_eq!(Greet::Hello.backlight(0.5, 80), 80);
        assert_eq!(Greet::Bye.backlight(0.3, 80), 80);
        assert_eq!(Greet::Bye.backlight(1.0, 80), 1);
    }

    pub(crate) fn dump(r: &Renderer, path: &str) {
        let mut out = format!("P6\n{} {}\n255\n", r.w, r.h).into_bytes();
        for &p in &r.buf {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        std::fs::write(path, out).unwrap();
    }
}
