//! Touch des Displays ohne Bibliotheken: liest die Ereignisse direkt aus /dev/input/event* (evdev, z. B. ft5x06 am
//! offiziellen 7"-Display) und meldet jedes Antippen mit der Stelle in Bildschirm-Pixeln.

use std::io::Read;
use std::time::Duration;

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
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

/// Liest das Touch-Gerät in einem eigenen Thread; jedes Antippen geht an `on_tap`. Ohne Gerät: nichts.
pub fn spawn(w: usize, h: usize, on_tap: impl Fn(Tap) + Send + 'static) {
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

fn read_loop(path: &str, w: usize, h: usize, on_tap: &impl Fn(Tap)) -> Result<(), String> {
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
                (EV_KEY, BTN_TOUCH) if value == 1 => down = true,
                (EV_KEY, BTN_TOUCH) if value == 0 && down => {
                    down = false;
                    on_tap(Tap { x: scale(x, rx, w), y: scale(y, ry, h) });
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
}
