//! Display ohne Browser: zeichnet die Uhr und das Rand-Leuchten selbst in den Framebuffer (/dev/fb0, KMS-Emulation).
//! Farben und Takte folgen dem LED-Ring der Firmware (firmware/main/main.c).

use std::f32::consts::PI;

const FONT: &[u8] = include_bytes!("../assets/Roboto-Light.ttf");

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
            _ => Mode::Idle,
        }
    }
}

pub struct Renderer {
    pub w: usize,
    pub h: usize,
    /// 0x00RRGGBB
    pub buf: Vec<u32>,
    /// Pixel im Leuchtband: (Index, Stärke 0..255, Winkel 0..1 als u16)
    band: Vec<(u32, u8, u16)>,
    font: fontdue::Font,
    clock_text: String,
    hint_text: String,
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn tri(t_ms: u64, period: u64) -> f32 {
    let p = (t_ms % period) as f32 / period as f32;
    if p < 0.5 { p * 2.0 } else { 2.0 - p * 2.0 }
}

impl Renderer {
    pub fn new(w: usize, h: usize) -> Renderer {
        let font = fontdue::Font::from_bytes(FONT, fontdue::FontSettings::default()).expect("Schrift");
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
        Renderer { w, h, buf: vec![0; w * h], band, font, clock_text: String::new(), hint_text: String::new() }
    }

    fn text_width(&self, s: &str, px: f32, mono: bool) -> f32 {
        let digit = self.font.metrics('0', px).advance_width;
        s.chars().map(|c| if mono && c.is_ascii_digit() { digit } else { self.font.metrics(c, px).advance_width }).sum()
    }

    fn draw_text(&mut self, s: &str, px: f32, cx: f32, baseline: f32, gray: u8, mono: bool) {
        let digit = self.font.metrics('0', px).advance_width;
        let mut x = cx - self.text_width(s, px, mono) / 2.0;
        for c in s.chars() {
            let (m, bmp) = self.font.rasterize(c, px);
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

    /// Uhr (und kleine Hinweiszeile) neu in die Mitte zeichnen. Liefert true, wenn sich etwas geändert hat.
    pub fn set_clock(&mut self, hhmm: &str, hint: &str) -> bool {
        if self.clock_text == hhmm && self.hint_text == hint {
            return false;
        }
        self.clock_text = hhmm.to_string();
        self.hint_text = hint.to_string();
        // Mittelfläche löschen (das Leuchtband bleibt unberührt)
        let m = GLOW as usize + 6;
        for y in m..self.h - m {
            for x in m..self.w - m {
                self.buf[y * self.w + x] = 0;
            }
        }
        let px = self.h as f32 * 0.5; // große, dünne Uhrzeit
        let base = self.h as f32 * 0.5 + px * 0.36;
        let w = self.w as f32;
        self.draw_text(hhmm, px, w / 2.0, base, 255, true);
        if !hint.is_empty() {
            self.draw_text(hint, 24.0, w / 2.0, self.h as f32 - GLOW - 8.0, 110, false);
        }
        true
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
        let w = self.w;
        for &(i, a, ang) in &self.band {
            let ang = ang as f32 / 65535.0;
            let v = match kind {
                4 => {
                    let d = (think_pos - ang).rem_euclid(1.0);
                    let tail = if d < 0.3 { 1.0 - d / 0.3 } else { 0.0 };
                    0.08 + 0.92 * tail * tail
                }
                5 => {
                    let d = (conn_pos - ang).rem_euclid(1.0);
                    if d < 0.12 { (1.0 - d / 0.12) * 0.5 } else { 0.0 }
                }
                9 => {
                    let d = (arc_pos - ang).rem_euclid(1.0); // hinter dem Kopf
                    if d < arc_len { 1.0 } else { 0.0 }
                }
                8 => 0.0,
                _ => uniform,
            };
            let k = v * lvl * (a as f32 / 255.0);
            let (r, g, b) = ((col.0 * k) as u32, (col.1 * k) as u32, (col.2 * k) as u32);
            let _ = w;
            self.buf[i as usize] = r << 16 | g << 8 | b;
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
            let row = &mut self.map[y * stride..y * stride + ow * bytes];
            for x in 0..ow {
                let p = buf[y * w + x];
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

// ---- Zeit ----

pub fn local_hhmm() -> (String, u32) {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        (format!("{:02}:{:02}", tm.tm_hour, tm.tm_min), tm.tm_hour as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Schreibt Beispielbilder als PPM nach $PI_PREVIEW_DIR (zum Ansehen), prüft sonst nur, dass nichts abstürzt.
    #[test]
    fn render_all_modes() {
        let mut r = Renderer::new(800, 480);
        r.set_clock("14:07", "http://192.168.1.50:8081");
        for (i, m) in [Mode::Idle, Mode::Listening, Mode::Thinking, Mode::Talking, Mode::Ringing, Mode::Muted, Mode::Offline, Mode::Connecting].iter().enumerate() {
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

    fn dump(r: &Renderer, path: &str) {
        let mut out = format!("P6\n{} {}\n255\n", r.w, r.h).into_bytes();
        for &p in &r.buf {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        std::fs::write(path, out).unwrap();
    }
}
