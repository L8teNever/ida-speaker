//! Touch des Displays ohne Bibliotheken: liest die Ereignisse direkt aus /dev/input/event* (evdev, z. B. ft5x06 am
//! offiziellen 7"-Display) und meldet Antippen und waagrechtes Wischen in Bildschirm-Pixeln.

use std::io::Read;
use std::time::{Duration, Instant};

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_SYN: u16 = 0x00;
const SYN_REPORT: u16 = 0x00;
const BTN_TOUCH: u16 = 0x14a;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_X: u16 = 0x35;
const ABS_MT_Y: u16 = 0x36;

/// Ein Antippen (beim Loslassen), in Pixeln des Displays
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tap {
    pub x: f32,
    pub y: f32,
}

/// Ab so vielen Pixeln waagrecht ist es Wischen statt Antippen
pub const SWIPE_START: f32 = 30.0;

/// Was der Finger macht
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gesture {
    /// Finger setzt auf (zum Gedrückthalten, z. B. Lautstärke; danach kommt beim Loslassen noch eine Geste)
    Down(Tap),
    /// kurz angetippt (beim Loslassen, Finger kaum bewegt)
    Tap(Tap),
    /// wischt gerade: Weg seit dem Aufsetzen (x, Pixel, nach rechts positiv)
    Drag { dx: f32 },
    /// Wischen zu Ende: Weg und Tempo beim Loslassen (Pixel pro Millisekunde)
    Release { dx: f32, vx: f32, at: Tap },
    /// scrollt gerade senkrecht (Listen): Weg seit dem Aufsetzen (y, Pixel, nach unten positiv)
    Scroll { dy: f32 },
    /// Scrollen zu Ende
    ScrollEnd { dy: f32, at: Tap },
    /// lange gedrückt (beim Loslassen, Finger kaum bewegt)
    Hold(Tap),
}

impl Gesture {
    /// Dieselbe Geste auf einem um 180 Grad gedrehten Display: Stellen gespiegelt, Richtungen umgekehrt
    pub fn rotated(self, w: usize, h: usize) -> Gesture {
        let t = |p: Tap| Tap { x: w as f32 - 1.0 - p.x, y: h as f32 - 1.0 - p.y };
        match self {
            Gesture::Down(p) => Gesture::Down(t(p)),
            Gesture::Tap(p) => Gesture::Tap(t(p)),
            Gesture::Hold(p) => Gesture::Hold(t(p)),
            Gesture::Drag { dx } => Gesture::Drag { dx: -dx },
            Gesture::Release { dx, vx, at } => Gesture::Release { dx: -dx, vx: -vx, at: t(at) },
            Gesture::Scroll { dy } => Gesture::Scroll { dy: -dy },
            Gesture::ScrollEnd { dy, at } => Gesture::ScrollEnd { dy: -dy, at: t(at) },
        }
    }
}

/// Ab so langem Liegen ist es langes Drücken
pub const HOLD: Duration = Duration::from_millis(600);

/// Weg ab dem Moment, ab dem es Wischen ist (sonst springt die Seite beim Losgehen um SWIPE_START)
fn soft(dx: f32) -> f32 {
    dx - dx.signum() * dx.abs().min(SWIPE_START)
}

/// Macht aus Aufsetzen, Bewegen und Loslassen eine Geste. Wischen löst beim Loslassen nie ein Antippen aus.
#[derive(Default)]
pub struct Tracker {
    start: Option<(f32, f32)>,
    last: (f32, f32, Option<Instant>),
    vx: f32,
    swiping: bool,
    scrolling: bool,
    since: Option<Instant>,
}

impl Tracker {
    /// Finger liegt (noch) auf, an dieser Stelle (beim Synchronisieren jedes Ereignis-Pakets)
    pub fn moved(&mut self, x: f32, y: f32, now: Instant) -> Option<Gesture> {
        let Some((sx, sy)) = self.start else {
            self.start = Some((x, y));
            self.last = (x, y, Some(now));
            self.vx = 0.0;
            self.swiping = false;
            self.scrolling = false;
            self.since = Some(now);
            return Some(Gesture::Down(Tap { x, y }));
        };
        if let Some(t) = self.last.2 {
            let dt = now.saturating_duration_since(t).as_secs_f32() * 1000.0;
            if dt > 0.5 {
                self.vx = 0.5 * self.vx + 0.5 * (x - self.last.0) / dt;
            }
        }
        self.last = (x, y, Some(now));
        let (dx, dy) = (x - sx, y - sy);
        if !self.swiping && !self.scrolling {
            if dx.abs() > SWIPE_START && dx.abs() > dy.abs() {
                self.swiping = true;
            } else if dy.abs() > SWIPE_START && dy.abs() > dx.abs() {
                self.scrolling = true;
            }
        }
        if self.scrolling {
            return Some(Gesture::Scroll { dy: soft(dy) });
        }
        self.swiping.then_some(Gesture::Drag { dx: soft(dx) })
    }

    /// Finger hebt ab
    pub fn up(&mut self) -> Option<Gesture> {
        let (sx, sy) = self.start.take()?;
        let (x, y, _) = self.last;
        if self.scrolling {
            return Some(Gesture::ScrollEnd { dy: soft(y - sy), at: Tap { x, y } });
        }
        // beim Loslassen zählt die Zeit (ein ruhiger Finger meldet zwischendurch nichts)
        let held = matches!((self.since, self.last.2), (Some(a), Some(b)) if b.saturating_duration_since(a) >= HOLD);
        if !self.swiping && held {
            return Some(Gesture::Hold(Tap { x, y }));
        }
        Some(if self.swiping { Gesture::Release { dx: soft(x - sx), vx: self.vx, at: Tap { x, y } } } else { Gesture::Tap(Tap { x, y }) })
    }
}

#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// Wertebereich einer Achse (EVIOCGABS)
fn abs_range(fd: i32, code: u16) -> Option<(i32, i32)> {
    let mut a = AbsInfo::default();
    // _IOR('E', 0x40 + code, struct input_absinfo) – 24 Bytes
    let req = (2u64 << 30) | ((std::mem::size_of::<AbsInfo>() as u64) << 16) | ((b'E' as u64) << 8) | (0x40 + code as u64);
    let ok = unsafe { libc::ioctl(fd, req as _, &mut a) } == 0;
    (ok && a.maximum > a.minimum).then_some((a.minimum, a.maximum))
}

/// Touch-Gerät suchen: das erste event*, dessen Name nach Touch klingt oder das absolute Achsen hat
fn find() -> Option<String> {
    let list = std::fs::read_to_string("/proc/bus/input/devices").ok()?;
    let mut name = String::new();
    for line in list.lines() {
        if let Some(n) = line.strip_prefix("N: Name=") {
            name = n.trim_matches('"').to_lowercase();
        }
        if let Some(h) = line.strip_prefix("H: Handlers=") {
            let touchy = ["touch", "ft5x06", "ft5406", "goodix", "edt-ft", "ili", "tsc"].iter().any(|k| name.contains(k));
            if touchy && let Some(ev) = h.split_whitespace().find(|w| w.starts_with("event")) {
                return Some(format!("/dev/input/{ev}"));
            }
        }
    }
    None
}

/// Rohwerte → Pixel, mit dem Wertebereich des Geräts
pub fn scale(v: i32, range: (i32, i32), size: usize) -> f32 {
    let (lo, hi) = range;
    ((v - lo) as f32 / (hi - lo).max(1) as f32 * size as f32).clamp(0.0, size as f32 - 1.0)
}

/// Liest das Touch-Gerät in einem eigenen Thread; jede Geste geht an `on_tap`. Ohne Gerät: nichts.
pub fn spawn(w: usize, h: usize, on_tap: impl Fn(Gesture) + Send + 'static) {
    std::thread::spawn(move || {
        loop {
            match find() {
                Some(path) => {
                    if let Err(e) = read_loop(&path, w, h, &on_tap) {
                        tracing::debug!("Touch {path}: {e}");
                    }
                }
                None => tracing::debug!("Touch: kein Gerät gefunden"),
            }
            std::thread::sleep(Duration::from_secs(10));
        }
    });
}

fn read_loop(path: &str, w: usize, h: usize, on_tap: &impl Fn(Gesture)) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let fd = f.as_raw_fd();
    let rx = abs_range(fd, ABS_MT_X).or_else(|| abs_range(fd, ABS_X)).unwrap_or((0, w as i32 - 1));
    let ry = abs_range(fd, ABS_MT_Y).or_else(|| abs_range(fd, ABS_Y)).unwrap_or((0, h as i32 - 1));
    tracing::info!("Touch: {path} (x {rx:?}, y {ry:?})");
    // struct input_event: timeval (2 × long), u16 type, u16 code, i32 value
    let size = std::mem::size_of::<libc::timeval>() + 8;
    let mut buf = vec![0u8; size * 64];
    let (mut x, mut y, mut down) = (0i32, 0i32, false);
    let mut tr = Tracker::default();
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("Gerät weg".into());
        }
        for ev in buf[..n].chunks_exact(size) {
            let o = size - 8;
            let typ = u16::from_ne_bytes([ev[o], ev[o + 1]]);
            let code = u16::from_ne_bytes([ev[o + 2], ev[o + 3]]);
            let value = i32::from_ne_bytes([ev[o + 4], ev[o + 5], ev[o + 6], ev[o + 7]]);
            match (typ, code) {
                (EV_ABS, ABS_MT_X | ABS_X) => x = value,
                (EV_ABS, ABS_MT_Y | ABS_Y) => y = value,
                // die Stelle steht erst beim Synchronisieren fest (BTN_TOUCH kommt oft vor den Achsen)
                (EV_KEY, BTN_TOUCH) if value == 1 => down = true,
                (EV_KEY, BTN_TOUCH) if value == 0 && down => {
                    down = false;
                    tr.moved(scale(x, rx, w), scale(y, ry, h), Instant::now());
                    if let Some(g) = tr.up() {
                        on_tap(g);
                    }
                }
                (EV_SYN, SYN_REPORT) if down => {
                    if let Some(g) = tr.moved(scale(x, rx, w), scale(y, ry, h), Instant::now()) {
                        on_tap(g);
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skaliert_auf_pixel() {
        assert_eq!(scale(0, (0, 799), 800), 0.0);
        assert!((scale(400, (0, 800), 800) - 400.0).abs() < 0.01);
        assert_eq!(scale(5000, (0, 4095), 480), 479.0);
    }

    #[test]
    fn gedreht() {
        let at = Tap { x: 0.0, y: 479.0 };
        let there = Tap { x: 799.0, y: 0.0 };
        assert_eq!(Gesture::Tap(at).rotated(800, 480), Gesture::Tap(there));
        assert_eq!(Gesture::Hold(at).rotated(800, 480), Gesture::Hold(there));
        assert_eq!(Gesture::Drag { dx: 40.0 }.rotated(800, 480), Gesture::Drag { dx: -40.0 });
        assert_eq!(Gesture::Release { dx: 40.0, vx: 1.0, at }.rotated(800, 480), Gesture::Release { dx: -40.0, vx: -1.0, at: there });
        assert_eq!(Gesture::Scroll { dy: -90.0 }.rotated(800, 480), Gesture::Scroll { dy: 90.0 });
        assert_eq!(Gesture::ScrollEnd { dy: -90.0, at }.rotated(800, 480), Gesture::ScrollEnd { dy: 90.0, at: there });
    }

    #[test]
    fn lange_druecken() {
        let t0 = Instant::now();
        let mut tr = Tracker::default();
        tr.moved(100.0, 100.0, t0);
        tr.moved(104.0, 102.0, t0 + HOLD);
        assert_eq!(tr.up(), Some(Gesture::Hold(Tap { x: 104.0, y: 102.0 })));
    }

    #[test]
    fn antippen_und_wischen() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        // kaum bewegt: Antippen an der letzten Stelle
        let mut tr = Tracker::default();
        assert_eq!(tr.moved(100.0, 100.0, ms(0)), Some(Gesture::Down(Tap { x: 100.0, y: 100.0 })), "Aufsetzen");
        assert_eq!(tr.moved(110.0, 108.0, ms(30)), None);
        assert_eq!(tr.up(), Some(Gesture::Tap(Tap { x: 110.0, y: 108.0 })));
        assert_eq!(tr.up(), None, "zweimal loslassen: nichts");
        // nach links wischen: Ziehen, dann Loslassen mit Tempo, kein Antippen
        assert!(matches!(tr.moved(600.0, 200.0, ms(100)), Some(Gesture::Down(_))));
        assert_eq!(tr.moved(590.0, 202.0, ms(116)), None);
        assert_eq!(tr.moved(500.0, 210.0, ms(132)), Some(Gesture::Drag { dx: -70.0 }));
        assert_eq!(tr.moved(400.0, 215.0, ms(148)), Some(Gesture::Drag { dx: -170.0 }));
        match tr.up() {
            Some(Gesture::Release { dx, vx, .. }) => {
                assert!(dx == -170.0 && vx < -2.0, "dx {dx}, vx {vx}")
            }
            g => panic!("{g:?}"),
        }
        // senkrecht ist kein Wischen
        tr.moved(400.0, 100.0, ms(200));
        assert_eq!(tr.moved(410.0, 300.0, ms(260)), Some(Gesture::Scroll { dy: 170.0 }));
        assert!(matches!(tr.up(), Some(Gesture::ScrollEnd { dy, .. }) if dy == 170.0), "senkrecht scrollt, tippt nicht");
        // wieder zurück zum Start gewischt: bleibt Wischen (kein Knopf beim Loslassen)
        tr.moved(400.0, 100.0, ms(300));
        tr.moved(300.0, 100.0, ms(320));
        assert_eq!(tr.moved(398.0, 100.0, ms(340)), Some(Gesture::Drag { dx: 0.0 }));
        assert!(matches!(tr.up(), Some(Gesture::Release { .. })));
    }
}
