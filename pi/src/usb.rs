//! Der USB-Port des Boards gehört genau einem Thread. Er liest ständig mit:
//! - Zeilen `IDA:{"type":"ring",…}` (Zustand des LED-Rings, ab Firmware 0.5) gehen an das Display,
//! - Antworten (`info`, `set`, `scan`, `error`, …) an die gerade wartende Anfrage (`ask`),
//! - alles andere sind Logs des Boards (die letzten Zeilen liegen für die Verwaltungsseite bereit).
//!
//! Der Port wird ohne DTR/RTS-Wechsel geöffnet, damit das Board nicht neu startet.
//! Beim Flashen gibt der Thread den Port frei (`release`), danach öffnet er ihn von selbst wieder.

use serde_json::Value;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const LOG_LINES: usize = 300;

static HOLD: AtomicBool = AtomicBool::new(false); // true: Port freigeben (Flashen)
static OPEN: AtomicBool = AtomicBool::new(false); // Port ist gerade offen
static OPENS: AtomicU64 = AtomicU64::new(0); // zählt jedes Öffnen und jeden Neustart des Boards ("ready")
static LAST_RX: AtomicU64 = AtomicU64::new(0); // ms seit Programmstart, letzte Zeile vom Board
static ASK: Mutex<()> = Mutex::new(()); // immer nur eine Anfrage zugleich
static OUT: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
static PENDING: Mutex<Option<(&'static str, mpsc::Sender<Value>)>> = Mutex::new(None);
static LOG: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static PORT_NAME: Mutex<Option<String>> = Mutex::new(None);

fn t0() -> Instant {
    static T0: OnceLock<Instant> = OnceLock::new();
    *T0.get_or_init(Instant::now)
}
fn now_ms() -> u64 {
    t0().elapsed().as_millis() as u64
}

/// Name des offenen Ports (oder None, wenn kein Board steckt).
pub fn port() -> Option<String> {
    if OPEN.load(Ordering::SeqCst) { PORT_NAME.lock().unwrap().clone() } else { None }
}

/// Steigt, wenn der Port neu geöffnet wurde oder das Board neu gestartet ist (Firmware meldet "ready").
/// Damit merkt das Einrichten auch schnelles Ab- und Wiederanstecken am selben Port.
pub fn opens() -> u64 {
    OPENS.load(Ordering::SeqCst)
}

/// Seit wann (ms) nichts mehr vom Board kam; None, wenn nie etwas kam.
pub fn silent_ms() -> Option<u64> {
    match LAST_RX.load(Ordering::SeqCst) {
        0 => None,
        t => Some(now_ms().saturating_sub(t)),
    }
}

/// Letzte Log-Zeilen des Boards.
pub fn log_lines() -> Vec<String> {
    LOG.lock().unwrap().iter().cloned().collect()
}

/// Port für das Flashen freigeben und warten, bis er wirklich zu ist. Danach `resume()`.
pub fn release() {
    HOLD.store(true, Ordering::SeqCst);
    let start = Instant::now();
    while OPEN.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
}
pub fn resume() {
    HOLD.store(false, Ordering::SeqCst);
}
pub fn held() -> bool {
    HOLD.load(Ordering::SeqCst)
}

/// Anfrage an das Board; Antwort ist die erste Zeile mit passendem `type` (oder `error`).
pub fn ask(req: Value, want: &'static str, timeout: Duration) -> Result<Value, String> {
    if held() {
        return Err("Das Board wird gerade geflasht".into());
    }
    let _one = ASK.lock().unwrap_or_else(|e| e.into_inner());
    if !OPEN.load(Ordering::SeqCst) {
        // Kurz warten: der Thread öffnet den Port nach dem Anstecken erst beim nächsten Durchlauf
        let start = Instant::now();
        while !OPEN.load(Ordering::SeqCst) && start.elapsed() < Duration::from_millis(1500) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !OPEN.load(Ordering::SeqCst) {
            return Err("Kein Board am USB gefunden".into());
        }
    }
    let (tx, rx) = mpsc::channel();
    *PENDING.lock().unwrap() = Some((want, tx));
    let mut line = req.to_string().into_bytes();
    line.push(b'\n');
    OUT.lock().unwrap().push_back(line);
    let r = rx.recv_timeout(timeout);
    *PENDING.lock().unwrap() = None;
    r.map_err(|_| "Keine Antwort vom Board (läuft die Firmware? Einstellungen per USB gibt es erst nach dem Start)".to_string())
}

/// Eine empfangene Zeile auswerten. `on_ring` bekommt die Ring-Ereignisse.
fn handle_line(line: &str, on_ring: &dyn Fn(&Value)) {
    let line = line.trim_matches(|c: char| c == '\r' || c == '\n' || c == '\0');
    if line.is_empty() {
        return;
    }
    LAST_RX.store(now_ms().max(1), Ordering::SeqCst);
    let json = line.strip_prefix("IDA:").or_else(|| line.find("IDA:{").map(|i| &line[i + 4..]));
    if let Some(v) = json.and_then(|j| serde_json::from_str::<Value>(j.trim()).ok()) {
        if v["type"] == "ring" {
            on_ring(&v);
            return;
        }
        if v["type"] == "ready" {
            OPENS.fetch_add(1, Ordering::SeqCst); // Board ist (neu) gestartet
        }
        let mut p = PENDING.lock().unwrap();
        if let Some((want, tx)) = p.as_ref() {
            if v["type"] == *want || v["type"] == "error" {
                let _ = tx.send(v);
                *p = None;
            }
        }
        return;
    }
    let mut log = LOG.lock().unwrap();
    if log.len() >= LOG_LINES {
        log.pop_front();
    }
    log.push_back(line.chars().take(400).collect());
}

/// Zeilen aus einem Byte-Strom zusammensetzen (Board-Logs kommen in beliebigen Stücken).
#[derive(Default)]
pub struct Lines {
    buf: Vec<u8>,
}
impl Lines {
    pub fn push(&mut self, data: &[u8], mut f: impl FnMut(&str)) {
        for &b in data {
            if b == b'\n' {
                let s = String::from_utf8_lossy(&self.buf).into_owned();
                self.buf.clear();
                f(&s);
            } else if self.buf.len() < 4096 {
                self.buf.push(b);
            }
        }
    }
    pub fn clear(&mut self) {
        self.buf.clear();
    }
}

/// Der Port-Thread. Läuft für immer; `find` liefert den Port des Boards (oder None).
pub fn spawn(find: fn() -> Option<String>, on_ring: impl Fn(&Value) + Send + 'static) {
    let _ = t0();
    std::thread::Builder::new()
        .name("usb".into())
        .spawn(move || {
            let mut lines = Lines::default();
            loop {
                if held() {
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                let Some(name) = find() else {
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                };
                let port = serialport::new(&name, 115_200).timeout(Duration::from_millis(50)).dtr_on_open(false).open();
                let mut port = match port {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::debug!("{name}: {e}");
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                };
                let _ = port.write_data_terminal_ready(false);
                let _ = port.write_request_to_send(false);
                *PORT_NAME.lock().unwrap() = Some(name.clone());
                OUT.lock().unwrap().clear();
                lines.clear();
                OPENS.fetch_add(1, Ordering::SeqCst);
                OPEN.store(true, Ordering::SeqCst);
                tracing::info!("Board am USB: {name}");
                let mut buf = [0u8; 512];
                let err = loop {
                    if held() {
                        break None;
                    }
                    let next = OUT.lock().unwrap().pop_front();
                    if let Some(out) = next {
                        if let Err(e) = port.write_all(&out).and_then(|_| port.flush()) {
                            break Some(e.to_string());
                        }
                    }
                    match port.read(&mut buf) {
                        Ok(0) => std::thread::sleep(Duration::from_millis(20)),
                        Ok(n) => lines.push(&buf[..n], |l| handle_line(l, &on_ring)),
                        Err(e) if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e) => break Some(e.to_string()),
                    }
                    // Abgesteckt? Der Port verschwindet aus /dev, read meldet das nicht immer.
                    if !std::path::Path::new(&name).exists() {
                        break Some("abgesteckt".into());
                    }
                };
                drop(port);
                OPEN.store(false, Ordering::SeqCst);
                if let Some(e) = err {
                    tracing::info!("Board-Port {name} zu: {e}");
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        })
        .expect("usb-Thread");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Die Tests teilen sich die globalen Zustände (PENDING, LOG): nacheinander laufen lassen
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn lines_and_routing() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let rings = RefCell::new(Vec::new());
        let on_ring = |v: &Value| rings.borrow_mut().push(v["mode"].as_str().unwrap_or("").to_string());
        let (tx, rx) = mpsc::channel();
        *PENDING.lock().unwrap() = Some(("info", tx));
        let mut l = Lines::default();
        let data = b"I (12) wifi: start\r\n\nIDA:{\"type\":\"ring\",\"mode\":\"thinking\"}\nW (13) x: IDA:{\"type\":\"in";
        l.push(data, |s| handle_line(s, &on_ring));
        l.push(b"fo\",\"fw\":\"0.5.0\"}\n", |s| handle_line(s, &on_ring));
        assert_eq!(rings.borrow().as_slice(), ["thinking"]);
        assert_eq!(rx.try_recv().unwrap()["fw"], "0.5.0");
        assert!(log_lines().iter().any(|s| s.contains("wifi: start")));
        assert!(PENDING.lock().unwrap().is_none());
    }

    static PTY: OnceLock<String> = OnceLock::new();

    /// Ganzer Weg mit einem simulierten Board an einem Pseudo-Terminal: Thread öffnet den Port, `ask` bekommt die
    /// Antwort zwischen Log-Zeilen, Ring-Ereignisse kommen an, Freigeben fürs Flashen schließt den Port.
    #[test]
    fn fake_board_over_pty() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let (mut master, mut slave) = (0, 0);
        let mut name = [0 as libc::c_char; 128];
        let r = unsafe { libc::openpty(&mut master, &mut slave, name.as_mut_ptr(), std::ptr::null(), std::ptr::null()) };
        assert_eq!(r, 0);
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned();
        PTY.set(path).unwrap();
        // Board-Seite: liest Befehle, antwortet mit Logs davor
        let board = std::thread::spawn(move || {
            use std::os::fd::FromRawFd;
            let mut f = unsafe { std::fs::File::from_raw_fd(master) };
            let mut lines = Lines::default();
            let mut buf = [0u8; 256];
            let mut cmds = Vec::new();
            while cmds.is_empty() {
                let n = f.read(&mut buf).unwrap_or(0);
                lines.push(&buf[..n], |l| cmds.push(l.to_string()));
            }
            f.write_all(b"I (1) wifi: connecting\r\nIDA:{\"type\":\"ring\",\"mode\":\"listening\"}\r\nI (2) x\r\nIDA:{\"type\":\"info\",\"fw\":\"0.5.0\"}\r\n").unwrap();
            std::thread::sleep(Duration::from_millis(300));
            (cmds, f)
        });
        let rings = std::sync::Arc::new(Mutex::new(Vec::new()));
        let r2 = rings.clone();
        spawn(|| PTY.get().cloned(), move |v| r2.lock().unwrap().push(v["mode"].as_str().unwrap_or("").to_string()));
        let v = ask(serde_json::json!({"cmd": "get"}), "info", Duration::from_secs(5)).expect("Antwort");
        assert_eq!(v["fw"], "0.5.0");
        let (cmds, _f) = board.join().unwrap();
        assert!(cmds[0].contains("\"cmd\":\"get\""));
        assert_eq!(rings.lock().unwrap().as_slice(), ["listening"]);
        assert!(port().is_some());
        release();
        assert!(port().is_none());
        assert!(ask(serde_json::json!({"cmd": "get"}), "info", Duration::from_millis(100)).is_err());
        resume();
        unsafe { libc::close(slave) };
    }
}
