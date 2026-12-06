//! Der USB-Port des Boards gehört genau einem Thread. Er liest ständig mit:
//! - Zeilen `IDA:{"type":"ring",…}` (Zustand des LED-Rings, ab Firmware 0.5) gehen an das Display,
//! - Antworten (`info`, `set`, `scan`, `error`, …) an die gerade wartende Anfrage (`ask`),
//! - alles andere sind Logs des Boards (die letzten Zeilen liegen für die Verwaltungsseite bereit),
//! - binäre Rahmen (Ton über den Pi, firmware/main/linkusb.h) gehen an das Gateway (`gateway.rs`).
//!
//! Gelesen wird hier, geschrieben in einem eigenen Thread (Rahmen werden nie halb geschrieben).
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
static HANDLES: AtomicBool = AtomicBool::new(false); // Dateigriffe auf den Port bestehen noch (erst nach drop false)
static OPENS: AtomicU64 = AtomicU64::new(0); // zählt jedes Öffnen und jeden Neustart des Boards ("ready")
static LAST_RX: AtomicU64 = AtomicU64::new(0); // ms seit Programmstart, letzte Zeile vom Board
static ASK: Mutex<()> = Mutex::new(()); // immer nur eine Anfrage zugleich
/// Ausgang zum Board, zwei Schlangen: Steuerung (Herzschlag, JSON, Befehle) geht immer vor Wiedergabe-PCM,
/// sonst stünde ein Herzschlag hinter Sekunden von Ton und das Board hielte die Verbindung für weg.
#[derive(Default)]
struct Out {
    ctrl: VecDeque<Vec<u8>>,
    pcm: VecDeque<Vec<u8>>,
    pcm_bytes: usize,
}
static OUT: Mutex<Out> = Mutex::new(Out { ctrl: VecDeque::new(), pcm: VecDeque::new(), pcm_bytes: 0 });
static OUT_CV: std::sync::Condvar = std::sync::Condvar::new();
const PCM_MAX_BYTES: usize = 32 * 1024; // ~1 s Wiedergabe (der Server schickt im Echtzeit-Takt)
static SINK: Mutex<Option<tokio::sync::mpsc::UnboundedSender<Event>>> = Mutex::new(None);

/// Für das Gateway: Rahmen vom Board und Öffnen/Schließen des Ports.
#[derive(Debug)]
pub enum Event {
    Opened,
    Closed,
    Frame(u8, Vec<u8>),
}

/// Empfänger für Rahmen und Port-Ereignisse festlegen (eins zur Zeit).
pub fn set_sink(tx: tokio::sync::mpsc::UnboundedSender<Event>) {
    *SINK.lock().unwrap() = Some(tx);
}
/// Nachricht der Station selbst an den Server (z. B. Tippen auf dem Spotify-Screen), als käme sie vom Board.
/// Geht nur, solange der Ton über den Pi läuft.
pub fn send_up(json: &Value) {
    emit(Event::Frame(frame::JSON_UP, json.to_string().into_bytes()));
}
fn emit(e: Event) {
    if let Some(tx) = SINK.lock().unwrap().as_ref() {
        let _ = tx.send(e);
    }
}

fn push_out(data: Vec<u8>, droppable: bool) {
    let mut q = OUT.lock().unwrap();
    if droppable {
        if q.pcm_bytes + data.len() > PCM_MAX_BYTES {
            return; // Board liest nicht schnell genug: Ton verwerfen statt zu stauen
        }
        q.pcm_bytes += data.len();
        q.pcm.push_back(data);
    } else {
        q.ctrl.push_back(data);
    }
    OUT_CV.notify_one();
}

fn pop_out() -> Option<Vec<u8>> {
    let mut q = OUT.lock().unwrap();
    if q.ctrl.is_empty() && q.pcm.is_empty() {
        q = OUT_CV.wait_timeout(q, Duration::from_millis(100)).unwrap().0;
    }
    if let Some(c) = q.ctrl.pop_front() {
        return Some(c);
    }
    let p = q.pcm.pop_front()?;
    q.pcm_bytes -= p.len();
    Some(p)
}

fn clear_out() {
    let mut q = OUT.lock().unwrap();
    *q = Out::default();
}

/// Wartende Wiedergabe verwerfen (Server sagt "stop")
pub fn clear_pcm() {
    let mut q = OUT.lock().unwrap();
    q.pcm.clear();
    q.pcm_bytes = 0;
}

/// Rahmen an das Board schicken (nur wenn der Port offen ist). PCM (`droppable`) darf bei Stau verloren gehen.
pub fn send_frame(typ: u8, payload: &[u8], droppable: bool) {
    if OPEN.load(Ordering::SeqCst) {
        push_out(frame::encode(typ, payload), droppable);
    }
}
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
    // Auf die echten Dateigriffe warten, nicht nur auf OPEN: sonst hält der Pi den Port noch (Lock), wenn espflash startet
    while (OPEN.load(Ordering::SeqCst) || HANDLES.load(Ordering::SeqCst)) && start.elapsed() < Duration::from_secs(10) {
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
    line.insert(0, b'\n'); // beendet eine evtl. halbe Zeile auf dem Board
    line.push(b'\n');
    push_out(line, false);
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

/// Rahmenformat (wie firmware/main/linkusb.h):
/// `0xA5 0x5A | Typ | Länge (2 B, LE) | Nutzdaten | CRC-8 (Polynom 0x07, über Typ, Länge, Nutzdaten)`
pub mod frame {
    pub const MAGIC0: u8 = 0xA5;
    pub const MAGIC1: u8 = 0x5A;
    pub const MAX: usize = 1100;
    pub const JSON_UP: u8 = 0x01;
    pub const JSON_DOWN: u8 = 0x02;
    pub const PCM_UP: u8 = 0x03;
    pub const PCM_DOWN: u8 = 0x04;
    pub const STATE: u8 = 0x05;

    pub fn crc8(data: &[u8], mut crc: u8) -> u8 {
        for &b in data {
            crc ^= b;
            for _ in 0..8 {
                crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
            }
        }
        crc
    }

    pub fn encode(typ: u8, payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() <= MAX);
        let mut v = Vec::with_capacity(payload.len() + 6);
        v.extend_from_slice(&[MAGIC0, MAGIC1, typ, payload.len() as u8, (payload.len() >> 8) as u8]);
        v.extend_from_slice(payload);
        let c = crc8(&v[2..], 0);
        v.push(c);
        v
    }
}

/// Teilt den Byte-Strom vom Board in Rahmen und Textzeilen. Erst nach Rahmen suchen (PCM enthält jedes Byte, auch
/// Zeilenenden). Kaputter Rahmen: nur das erste Byte gilt als Text, dahinter wird neu gesucht.
#[derive(Default)]
pub struct Parser {
    line: Vec<u8>,
    frame: Vec<u8>,
}

pub enum Item {
    Line(String),
    Frame(u8, Vec<u8>),
}

impl Parser {
    pub fn push(&mut self, data: &[u8], mut f: impl FnMut(Item)) {
        for &b in data {
            if self.frame.is_empty() && b != frame::MAGIC0 {
                self.text(b, &mut f);
                continue;
            }
            self.frame.push(b);
            while !self.frame.is_empty() {
                match self.check() {
                    0 => break,
                    n if n > 0 => {
                        let n = n as usize;
                        let fr = &self.frame;
                        f(Item::Frame(fr[2], fr[5..n - 1].to_vec()));
                        self.drop_front(n, &mut f);
                    }
                    _ => {
                        let first = self.frame[0];
                        self.text(first, &mut f);
                        self.drop_front(1, &mut f);
                    }
                }
            }
        }
    }

    pub fn clear(&mut self) {
        self.line.clear();
        self.frame.clear();
    }

    /// 0 = es fehlen Bytes, >0 = Länge des fertigen Rahmens, -1 = kein Rahmen
    fn check(&self) -> isize {
        let f = &self.frame;
        if f.len() >= 2 && f[1] != frame::MAGIC1 {
            return -1;
        }
        if f.len() < 5 {
            return 0;
        }
        let len = f[3] as usize | (f[4] as usize) << 8;
        if len > frame::MAX {
            return -1;
        }
        if f.len() < len + 6 {
            return 0;
        }
        if frame::crc8(&f[2..len + 5], 0) == f[len + 5] { (len + 6) as isize } else { -1 }
    }

    /// n Bytes vorn weg; was danach bis zum nächsten Magic-Byte kommt, ist Text
    fn drop_front(&mut self, n: usize, f: &mut impl FnMut(Item)) {
        let mut i = n;
        while i < self.frame.len() && self.frame[i] != frame::MAGIC0 {
            let b = self.frame[i];
            self.text(b, f);
            i += 1;
        }
        self.frame.drain(..i);
    }

    fn text(&mut self, b: u8, f: &mut impl FnMut(Item)) {
        if b == b'\n' {
            let s = String::from_utf8_lossy(&self.line).into_owned();
            self.line.clear();
            f(Item::Line(s));
        } else if self.line.len() < 4096 {
            self.line.push(b);
        }
    }
}

/// Schreib-Thread für einen offenen Port: schreibt jeden Eintrag ganz (oder meldet den Fehler).
fn writer(mut port: Box<dyn serialport::SerialPort>, stop: std::sync::Arc<AtomicBool>, failed: std::sync::Arc<AtomicBool>) {
    let _ = port.set_timeout(Duration::from_secs(3));
    while !stop.load(Ordering::SeqCst) {
        let Some(data) = pop_out() else { continue };
        // Kein flush(): das ist tcdrain und wartet ewig, wenn das Board nicht liest (Absturzschleife) – dann bliebe der Port fürs Flashen belegt
        if let Err(e) = port.write_all(&data) {
            tracing::info!("Schreiben zum Board: {e}");
            failed.store(true, Ordering::SeqCst);
            return;
        }
    }
}

/// Der Port-Thread. Läuft für immer; `find` liefert den Port des Boards (oder None).
pub fn spawn(find: fn() -> Option<String>, on_ring: impl Fn(&Value) + Send + 'static) {
    let _ = t0();
    std::thread::Builder::new()
        .name("usb".into())
        .spawn(move || {
            let mut parser = Parser::default();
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
                let wport = match port.try_clone() {
                    Ok(w) => w,
                    Err(e) => {
                        tracing::warn!("{name}: {e}");
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                };
                *PORT_NAME.lock().unwrap() = Some(name.clone());
                clear_out();
                parser.clear();
                let stop = std::sync::Arc::new(AtomicBool::new(false));
                let failed = std::sync::Arc::new(AtomicBool::new(false));
                let w = {
                    let (stop, failed) = (stop.clone(), failed.clone());
                    std::thread::Builder::new().name("usb-tx".into()).spawn(move || writer(wport, stop, failed)).expect("usb-tx")
                };
                HANDLES.store(true, Ordering::SeqCst);
                OPENS.fetch_add(1, Ordering::SeqCst);
                OPEN.store(true, Ordering::SeqCst);
                emit(Event::Opened);
                tracing::info!("Board am USB: {name}");
                let mut buf = [0u8; 2048];
                let err = loop {
                    if held() {
                        break None;
                    }
                    if failed.load(Ordering::SeqCst) {
                        break Some("Schreiben fehlgeschlagen".to_string());
                    }
                    match port.read(&mut buf) {
                        Ok(0) => std::thread::sleep(Duration::from_millis(20)),
                        Ok(n) => parser.push(&buf[..n], |it| match it {
                            Item::Line(l) => handle_line(&l, &on_ring),
                            Item::Frame(t, p) => {
                                LAST_RX.store(now_ms().max(1), Ordering::SeqCst);
                                emit(Event::Frame(t, p))
                            }
                        }),
                        Err(e) if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e) => break Some(e.to_string()),
                    }
                    // Abgesteckt? Der Port verschwindet aus /dev, read meldet das nicht immer.
                    if !std::path::Path::new(&name).exists() {
                        break Some("abgesteckt".into());
                    }
                };
                OPEN.store(false, Ordering::SeqCst);
                stop.store(true, Ordering::SeqCst);
                OUT_CV.notify_all();
                let _ = w.join();
                drop(port);
                HANDLES.store(false, Ordering::SeqCst);
                clear_out();
                emit(Event::Closed);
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

    /// Die Tests teilen sich die globalen Zustände (PENDING, LOG, OUT): nacheinander laufen lassen
    static SERIAL: Mutex<()> = Mutex::new(());

    fn collect(p: &mut Parser, data: &[u8], out: &mut Vec<String>, frames: &mut Vec<(u8, Vec<u8>)>) {
        p.push(data, |it| match it {
            Item::Line(l) => out.push(l),
            Item::Frame(t, d) => frames.push((t, d)),
        });
    }

    #[test]
    fn parser_frames_text_and_garbage() {
        let pcm: Vec<u8> = (0..640u32).map(|i| (i * 7) as u8).collect(); // enthält \n, 0xA5, 0x5A …
        let mut stream = b"I (1) boot\r\n".to_vec();
        stream.extend(frame::encode(frame::PCM_UP, &pcm));
        stream.extend(b"log mitten\n");
        let mut bad = frame::encode(frame::JSON_UP, b"{\"type\":\"wake\"}");
        let last = bad.len() - 1;
        bad[last] ^= 0xff; // CRC kaputt
        stream.extend(&bad);
        stream.extend([0xA5, 0xA5, 0x5A]); // falscher Anfang, dann echter Rahmen direkt dahinter
        stream.truncate(stream.len() - 2);
        stream.extend(frame::encode(frame::JSON_UP, b"{\"type\":\"hello\"}"));
        stream.extend(b"ende\n");
        // in kleinen, ungeraden Stücken füttern
        let (mut p, mut lines, mut frames) = (Parser::default(), Vec::new(), Vec::new());
        for chunk in stream.chunks(13) {
            collect(&mut p, chunk, &mut lines, &mut frames);
        }
        assert_eq!(frames.len(), 2, "{frames:?}");
        assert_eq!(frames[0], (frame::PCM_UP, pcm));
        assert_eq!(frames[1], (frame::JSON_UP, b"{\"type\":\"hello\"}".to_vec()));
        assert_eq!(lines.first().unwrap(), "I (1) boot\r");
        assert!(lines.iter().any(|l| l == "log mitten"));
        assert!(lines.last().unwrap().ends_with("ende"));
    }

    #[test]
    fn control_before_pcm() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        clear_out();
        for _ in 0..40 {
            push_out(vec![4u8; 1024], true); // mehr als 1 s: der Rest wird verworfen
        }
        assert!(OUT.lock().unwrap().pcm_bytes <= PCM_MAX_BYTES);
        push_out(b"herzschlag".to_vec(), false);
        assert_eq!(pop_out().unwrap(), b"herzschlag");
        assert_eq!(pop_out().unwrap().len(), 1024);
        clear_pcm();
        assert!(pop_out().is_none());
    }

    #[test]
    fn crc_matches_firmware() {
        // CRC-8/Polynom 0x07, Startwert 0 ("123456789" → 0xF4)
        assert_eq!(frame::crc8(b"123456789", 0), 0xF4);
    }

    #[test]
    fn lines_and_routing() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let rings = RefCell::new(Vec::new());
        let on_ring = |v: &Value| rings.borrow_mut().push(v["mode"].as_str().unwrap_or("").to_string());
        let (tx, rx) = mpsc::channel();
        *PENDING.lock().unwrap() = Some(("info", tx));
        let mut p = Parser::default();
        let data = b"I (12) wifi: start\r\n\nIDA:{\"type\":\"ring\",\"mode\":\"thinking\"}\nW (13) x: IDA:{\"type\":\"in";
        let mut h = |it: Item| {
            if let Item::Line(l) = it {
                handle_line(&l, &on_ring)
            }
        };
        p.push(data, &mut h);
        p.push(b"fo\",\"fw\":\"0.5.0\"}\n", &mut h);
        assert_eq!(rings.borrow().as_slice(), ["thinking"]);
        assert_eq!(rx.try_recv().unwrap()["fw"], "0.5.0");
        assert!(log_lines().iter().any(|s| s.contains("wifi: start")));
        assert!(PENDING.lock().unwrap().is_none());
    }

    static PTY: OnceLock<String> = OnceLock::new();

    /// Ganzer Weg mit einem simulierten Board an einem Pseudo-Terminal: `ask` zwischen Logs, Ring-Ereignisse,
    /// Rahmen in beide Richtungen (500 PCM-Rahmen je Richtung = 10 s Ton), Freigeben fürs Flashen.
    #[test]
    fn fake_board_over_pty() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let (mut master, mut slave) = (0, 0);
        let mut name = [0 as libc::c_char; 128];
        let r = unsafe { libc::openpty(&mut master, &mut slave, name.as_mut_ptr(), std::ptr::null(), std::ptr::null()) };
        assert_eq!(r, 0);
        // Rohmodus: das Terminal darf nichts umschreiben (\n → \r\n, Echo)
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(master, &mut t);
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(master, libc::TCSANOW, &t);
        }
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned();
        PTY.set(path).unwrap();
        let (etx, mut erx) = tokio::sync::mpsc::unbounded_channel();
        set_sink(etx);
        const N: usize = 500;
        let pcm = |i: usize| -> Vec<u8> { (0..640).map(|k| (k * 31 + i) as u8).collect() };
        // Board-Seite: beantwortet "get", schickt danach 500 Mikrofon-Rahmen mit Logs dazwischen, zählt Wiedergabe-Rahmen
        let board = std::thread::spawn(move || {
            use std::os::fd::FromRawFd;
            let mut f = unsafe { std::fs::File::from_raw_fd(master) };
            let mut p = Parser::default();
            let mut buf = [0u8; 4096];
            let (mut cmds, mut down) = (Vec::new(), 0usize);
            while cmds.is_empty() {
                let n = f.read(&mut buf).unwrap_or(0);
                p.push(&buf[..n], |it| if let Item::Line(l) = it { if !l.is_empty() { cmds.push(l) } });
            }
            f.write_all(b"I (1) wifi: connecting\r\nIDA:{\"type\":\"ring\",\"mode\":\"listening\"}\r\nI (2) x\r\nIDA:{\"type\":\"info\",\"fw\":\"0.6.0\"}\r\n").unwrap();
            let mut f2 = f.try_clone().unwrap();
            let up = std::thread::spawn(move || {
                for i in 0..N {
                    f2.write_all(&frame::encode(frame::PCM_UP, &pcm(i))).unwrap();
                    if i % 50 == 0 {
                        f2.write_all(b"I (3) audio_in: log zwischendurch\n").unwrap();
                    }
                }
            });
            while down < N {
                let n = f.read(&mut buf).unwrap_or(0);
                p.push(&buf[..n], |it| if let Item::Frame(t, d) = it { if t == frame::PCM_DOWN && d.len() == 1024 { down += 1 } });
            }
            up.join().unwrap();
            (cmds, down, f)
        });
        let rings = std::sync::Arc::new(Mutex::new(Vec::new()));
        let r2 = rings.clone();
        spawn(|| PTY.get().cloned(), move |v| r2.lock().unwrap().push(v["mode"].as_str().unwrap_or("").to_string()));
        let v = ask(serde_json::json!({"cmd": "get"}), "info", Duration::from_secs(5)).expect("Antwort");
        assert_eq!(v["fw"], "0.6.0");
        // Wiedergabe zum Board
        for _ in 0..N {
            send_frame(frame::PCM_DOWN, &[7u8; 1024], false);
        }
        // Mikrofon vom Board: alle 500 in Reihenfolge, unverändert
        let mut got = 0usize;
        let deadline = Instant::now() + Duration::from_secs(20);
        while got < N && Instant::now() < deadline {
            match erx.try_recv() {
                Ok(Event::Frame(t, d)) => {
                    assert_eq!(t, frame::PCM_UP);
                    assert_eq!(d, pcm(got));
                    got += 1;
                }
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        assert_eq!(got, N);
        let (cmds, down, _f) = board.join().unwrap();
        assert_eq!(down, N);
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
