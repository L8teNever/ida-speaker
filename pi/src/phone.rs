//! Handy in der Nähe? Einmal mit der Station koppeln (Bluetooth), danach klopft der Pi regelmäßig per `l2ping` an
//! und liest dabei die Signalstärke (`hcitool rssi`, nur solange die Verbindung steht).
//! Die wechselnden Bluetooth-Adressen des Handys stören nicht: Gekoppelt kennt der Pi seine feste Adresse.
//! Die Reichweite stellt man im Menü ein („Grenze hier“, näher/weiter); ohne Grenze zählt nur, ob es antwortet.
//! Jede Änderung (und nach jedem Verbinden der aktuelle Stand) geht an den Server: Dort laufen die Routinen
//! („wenn ich gehe: Display aus“), eingestellt in IDA unter Einstellungen → Lautsprecher → Routinen.
//!
//! Akku am Handy: Nur solange es da ist, wird es angepingt (alle 12 s, 2 kurze Pakete). Bleibt eine Antwort aus,
//! wird nach 3 s einmal nachgefragt (nach 2 Fehlschlägen gilt es als weg). Ist es weg, klopft der Pi alle 3 s an
//! (kostet das Handy nichts, es ist ja nicht da) – so wird „kommt“ nach wenigen Sekunden erkannt.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Gekoppeltes Handy und Grenze (JSON)
const FILE: &str = "/var/lib/ida/phone";
/// So lange ist die Station zum Koppeln sichtbar
pub const PAIR_WINDOW: Duration = Duration::from_secs(120);
/// Weg erst, wenn es so oft in Folge nicht antwortet …
const MISSES_AWAY: u32 = 4;
/// … und seit der letzten Antwort so viel Zeit vergangen ist. Android lässt im Stromsparen gern mal ein paar
/// Anklopfer hintereinander unbeantwortet, auch aus 2 m Entfernung (vorher reichten 2 Aussetzer, dann ging alles aus).
pub const AWAY_AFTER: Duration = Duration::from_secs(75);
/// „Grenze hier“: so viel schwächer darf das Signal noch sein
const MARGIN: i32 = 2;
/// Näher/weiter: so viel pro Tipp
pub const STEP: i32 = 2;
/// Name, unter dem die Station am Handy erscheint
const ALIAS: &str = "IDA Station";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub mac: String,
    pub name: String,
    /// schwächstes Signal, das noch als „da“ zählt; None = so weit Bluetooth reicht
    #[serde(default)]
    pub limit: Option<i32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub saved: Option<Saved>,
    /// None = noch nicht geprüft
    pub present: Option<bool>,
    /// letzte Signalstärke (nur, wenn es geantwortet hat)
    pub rssi: Option<i32>,
    /// hat beim letzten Anklopfen geantwortet
    pub answers: bool,
    pub last_seen: Option<Instant>,
    /// Koppeln läuft bis
    pub pairing: Option<Instant>,
}

pub static STATE: Mutex<Status> = Mutex::new(Status { saved: None, present: None, rssi: None, answers: false, last_seen: None, pairing: None });

type ChangeFn = Box<dyn Fn(Option<bool>, &str) + Send + Sync>;
static ON_CHANGE: std::sync::OnceLock<ChangeFn> = std::sync::OnceLock::new();

/// Empfänger für „da/weg/unbekannt“ (Name des Handys): meldet es an den Server
pub fn on_change(f: impl Fn(Option<bool>, &str) + Send + Sync + 'static) {
    let _ = ON_CHANGE.set(Box::new(f));
}

fn changed(present: Option<bool>, name: &str) {
    if let Some(f) = ON_CHANGE.get() {
        f(present, name);
    }
}

/// Aktuellen Stand noch einmal melden (nach dem Verbinden mit dem Server). Noch nicht geprüft: nichts.
pub fn report() {
    let s = state();
    match s.saved {
        Some(p) if s.present.is_some() => changed(s.present, &p.name),
        Some(_) => {}
        None => changed(None, ""),
    }
}

pub fn state() -> Status {
    STATE.lock().unwrap().clone()
}

/// Ist das Handy da? (für Anzeige, Verwaltungsseite und alles, was später darauf reagiert)
#[allow(dead_code)]
pub fn present() -> bool {
    STATE.lock().unwrap().present == Some(true)
}

fn save(s: &Option<Saved>) {
    let _ = std::fs::create_dir_all("/var/lib/ida");
    let r = match s {
        Some(s) => std::fs::write(FILE, serde_json::to_string(s).unwrap_or_default()),
        None => std::fs::remove_file(FILE).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
    };
    if let Err(e) = r {
        tracing::warn!("Handy speichern: {e}");
    }
}

pub fn load() {
    let saved = std::fs::read_to_string(FILE).ok().and_then(|t| serde_json::from_str::<Saved>(&t).ok()).filter(|s| valid_mac(&s.mac));
    STATE.lock().unwrap().saved = saved;
}

/// Für die Verwaltungsseite (`/api/status`)
pub fn json() -> Value {
    let s = state();
    json!({
        "paired": s.saved.as_ref().map(|p| json!({"mac": p.mac, "name": p.name, "limit": p.limit})),
        "present": s.present,
        "answers": s.answers,
        "rssi": s.rssi,
        "seen_s_ago": s.last_seen.map(|t| t.elapsed().as_secs()),
        "pairing": s.pairing.is_some(),
    })
}

// ---- Reichweite (vom Menü) ----

/// Grenze ändern: `d` > 0 = das Handy muss näher sein (strenger), < 0 = weiter weg reicht
pub fn step_limit(d: i32) {
    let mut s = STATE.lock().unwrap();
    let rssi = s.rssi;
    if let Some(p) = s.saved.as_mut() {
        p.limit = Some(p.limit.or(rssi).unwrap_or(0) + d);
        let saved = s.saved.clone();
        save(&saved);
    }
}

/// „Grenze hier“: wo das Handy jetzt ist, zählt es gerade noch als da. Ohne Messwert: Fehlermeldung.
pub fn limit_here() -> Result<i32, String> {
    let mut s = STATE.lock().unwrap();
    let rssi = s.rssi.filter(|_| s.answers).ok_or("Kein Signal gemessen – das Handy antwortet gerade nicht")?;
    let p = s.saved.as_mut().ok_or("Kein Handy gekoppelt")?;
    p.limit = Some(rssi - MARGIN);
    let saved = s.saved.clone();
    save(&saved);
    Ok(rssi - MARGIN)
}

/// Grenze aus: so weit Bluetooth reicht
pub fn limit_off() {
    let mut s = STATE.lock().unwrap();
    if let Some(p) = s.saved.as_mut() {
        p.limit = None;
        let saved = s.saved.clone();
        save(&saved);
    }
}

// ---- Entscheidung ----

/// Nah genug? Ohne Grenze oder ohne Messwert zählt, dass es antwortet.
pub fn near(answers: bool, rssi: Option<i32>, limit: Option<i32>) -> bool {
    answers && match (rssi, limit) {
        (Some(r), Some(l)) => r >= l,
        _ => true,
    }
}

/// Da oder weg, mit Nachlauf: „da“ sofort, „weg“ erst nach `MISSES_AWAY` Fehlschlägen in Folge
/// und wenn es seit `AWAY_AFTER` nicht mehr (nah genug) geantwortet hat. `quiet` = Zeit seit der letzten Antwort.
pub fn decide(was: Option<bool>, near: bool, misses: &mut u32, quiet: Duration) -> bool {
    if near {
        *misses = 0;
        return true;
    }
    *misses += 1;
    was == Some(true) && (*misses < MISSES_AWAY || quiet < AWAY_AFTER)
}

/// Wann wieder anklopfen? Da: alle 12 s (schont Akku und WLAN), nach einem Aussetzer alle 5 s nachfragen;
/// weg: alle 3 s (kostet das Handy nichts, es ist ja nicht da).
pub fn next_probe(present: bool, misses: u32) -> Duration {
    Duration::from_secs(match (present, misses) {
        (true, 0) => 12,
        (true, _) => 5,
        (false, _) => 3,
    })
}

// ---- Bluetooth ----

pub fn valid_mac(mac: &str) -> bool {
    let parts: Vec<&str> = mac.split(':').collect();
    parts.len() == 6 && parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Farbcodes und Prompt-Reste aus der Ausgabe von bluetoothctl entfernen
fn clean(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for d in chars.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else if c != '\u{1}' && c != '\u{2}' && c != '\r' {
            out.push(c);
        }
    }
    out.trim().to_string()
}

async fn ctl(args: &[&str]) -> String {
    let out = tokio::time::timeout(Duration::from_secs(10), Command::new("bluetoothctl").args(args).stdin(Stdio::null()).output()).await;
    match out {
        Ok(Ok(o)) => String::from_utf8_lossy(&o.stdout).lines().map(clean).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// `Device AA:BB:… Name` → MACs
pub fn parse_devices(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("Device ")?;
            let (mac, name) = rest.split_once(' ').unwrap_or((rest, ""));
            valid_mac(mac).then(|| (mac.to_uppercase(), name.trim().to_string()))
        })
        .collect()
}

async fn paired() -> Vec<(String, String)> {
    parse_devices(&ctl(&["devices", "Paired"]).await)
}

/// Wie oft fragt bluetoothctl nach (yes/no)?
fn count_questions(text: &str) -> usize {
    text.matches("(yes/no)").count()
}

/// „RSSI return value: -4“ → -4
pub fn parse_rssi(text: &str) -> Option<i32> {
    text.lines().find_map(|l| l.trim().strip_prefix("RSSI return value:").and_then(|v| v.trim().parse().ok()))
}

/// Anklopfen: antwortet es auf l2ping, und wie stark ist das Signal dabei?
/// Zwei Pakete reichen, damit die Verbindung kurz offen steht und `hcitool rssi` den Pegel lesen kann.
async fn probe(mac: &str) -> (bool, Option<i32>) {
    let Ok(mut child) = Command::new("l2ping").args(["-c", "2", "-t", "3", mac]).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn() else {
        return (false, None);
    };
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut answers = false;
    let mut best: Option<i32> = None;
    let read = async {
        while let Ok(Some(l)) = lines.next_line().await {
            if l.contains("bytes from") {
                answers = true;
                // Die Verbindung steht gerade: jetzt lässt sich die Signalstärke lesen
                if let Ok(Ok(o)) = tokio::time::timeout(Duration::from_secs(2), Command::new("hcitool").args(["rssi", mac]).output()).await
                    && let Some(r) = parse_rssi(&String::from_utf8_lossy(&o.stdout))
                {
                    best = Some(best.map_or(r, |b: i32| b.max(r)));
                }
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(10), read).await;
    let _ = child.kill().await;
    (answers, best)
}

/// Anwesenheit laufend prüfen (Takt über `next_probe`).
pub async fn run() {
    load();
    let mut misses = 0u32;
    // letzte Antwort (nah genug); beim Start „jetzt“, damit ein kurzer Aussetzer gleich danach nichts ausschaltet
    let mut last_near = Instant::now();
    loop {
        let s = state();
        let Some(p) = s.saved.clone().filter(|_| s.pairing.is_none()) else {
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        };
        let (answers, rssi) = probe(&p.mac).await;
        let now_present = {
            let mut st = STATE.lock().unwrap();
            if st.saved.as_ref().map(|x| &x.mac) != Some(&p.mac) || st.pairing.is_some() {
                continue; // inzwischen entfernt oder neu gekoppelt
            }
            let limit = st.saved.as_ref().and_then(|x| x.limit);
            let is_near = near(answers, rssi, limit);
            if is_near {
                last_near = Instant::now();
            }
            let present = decide(st.present, is_near, &mut misses, last_near.elapsed());
            if !is_near && present {
                tracing::info!("Handy „{}“ antwortet nicht ({misses}×, seit {} s), gilt noch als da", p.name, last_near.elapsed().as_secs());
            }
            let flipped = st.present != Some(present);
            if flipped {
                tracing::info!("Handy „{}“ ist {}", p.name, if present { "da" } else { "weg" });
            }
            st.present = Some(present);
            st.answers = answers;
            if answers {
                st.last_seen = Some(Instant::now());
                st.rssi = rssi.or(st.rssi);
            }
            (present, flipped)
        };
        let (now_present, flipped) = now_present;
        if flipped {
            changed(Some(now_present), &p.name);
        }
        tokio::time::sleep(next_probe(now_present, misses)).await;
    }
}

/// Koppeln: Die Station ist zwei Minuten sichtbar, das Handy koppelt in seinen Bluetooth-Einstellungen,
/// der Pi nimmt ohne Code an. Das neu gekoppelte Gerät wird das Handy (ein vorheriges wird entfernt).
pub async fn pair(msg: impl Fn(String)) -> Result<Saved, String> {
    {
        let mut s = STATE.lock().unwrap();
        if s.pairing.is_some() {
            return Err("Koppeln läuft schon".into());
        }
        s.pairing = Some(Instant::now() + PAIR_WINDOW);
    }
    let r = pair_inner(&msg).await;
    STATE.lock().unwrap().pairing = None;
    r
}

async fn pair_inner(msg: &impl Fn(String)) -> Result<Saved, String> {
    let old = state().saved;
    let before: Vec<String> = paired().await.into_iter().map(|(m, _)| m).collect();
    let mut child = Command::new("bluetoothctl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("bluetoothctl: {e}"))?;
    let mut stdin = child.stdin.take().expect("stdin");
    let mut out = child.stdout.take().expect("stdout");
    // Rückfragen des Agents („Accept pairing (yes/no): “, „Authorize service“) bestätigen. Die Frage endet ohne
    // Zeilenumbruch, darum stückweise lesen statt zeilenweise.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let reader = tokio::spawn(async move {
        let mut buf = [0u8; 512];
        let mut tail = String::new();
        while let Ok(n) = out.read(&mut buf).await {
            if n == 0 {
                break;
            }
            tail.push_str(&String::from_utf8_lossy(&buf[..n]));
            let asks = count_questions(&tail);
            for _ in 0..asks {
                let _ = tx.send(());
            }
            // nur das Ende behalten (eine angefangene Frage)
            let cut = if asks > 0 { tail.rfind("(yes/no)").map(|i| i + 8).unwrap_or(0) } else { tail.len().saturating_sub(16) };
            let cut = (0..=cut).rev().find(|&i| tail.is_char_boundary(i)).unwrap_or(0);
            tail.drain(..cut);
        }
    });
    for cmd in ["power on", "agent NoInputNoOutput", "default-agent", &format!("system-alias {ALIAS}"), "pairable on", "discoverable-timeout 0", "discoverable on"] {
        stdin.write_all(format!("{cmd}\n").as_bytes()).await.map_err(|e| e.to_string())?;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    msg(format!("Am Handy: Bluetooth > neues Gerät > „{ALIAS}“"));
    let end = Instant::now() + PAIR_WINDOW;
    let mut found: Option<(String, String)> = None;
    while Instant::now() < end && found.is_none() {
        tokio::select! {
            Some(()) = rx.recv() => {
                let _ = stdin.write_all(b"yes\n").await;
            }
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                found = paired().await.into_iter().find(|(m, _)| !before.contains(m));
            }
        }
    }
    // Nachfragen direkt nach dem Koppeln (Dienste) noch kurz bestätigen
    if found.is_some() {
        let until = Instant::now() + Duration::from_secs(3);
        while let Ok(Some(())) = tokio::time::timeout(until.saturating_duration_since(Instant::now()), rx.recv()).await {
            let _ = stdin.write_all(b"yes\n").await;
        }
    }
    for cmd in ["discoverable off", "pairable off", "quit"] {
        let _ = stdin.write_all(format!("{cmd}\n").as_bytes()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    reader.abort();
    let (mac, name) = found.ok_or("Kein Handy gekoppelt (Zeit abgelaufen)")?;
    ctl(&["trust", &mac]).await;
    let info = ctl(&["info", &mac]).await;
    let name = info.lines().find_map(|l| l.trim().strip_prefix("Alias:").or_else(|| l.trim().strip_prefix("Name:")).map(|n| n.trim().to_string())).filter(|n| !n.is_empty()).unwrap_or(if name.is_empty() { mac.clone() } else { name });
    if let Some(o) = old.filter(|o| o.mac != mac) {
        ctl(&["remove", &o.mac]).await;
    }
    let saved = Saved { mac: mac.clone(), name, limit: None };
    {
        let mut s = STATE.lock().unwrap();
        s.saved = Some(saved.clone());
        s.present = None;
        s.rssi = None;
        s.answers = false;
        s.last_seen = None;
    }
    save(&Some(saved.clone()));
    // Antwortet es unter dieser Adresse? Sonst wurde nur über Bluetooth LE gekoppelt, und das Anklopfen geht nicht.
    let (answers, rssi) = probe(&mac).await;
    if !answers {
        return Err(format!("„{}“ gekoppelt, antwortet aber nicht – Bluetooth am Handy an lassen und neu koppeln", saved.name));
    }
    {
        let mut s = STATE.lock().unwrap();
        s.present = Some(true);
        s.answers = true;
        s.rssi = rssi;
        s.last_seen = Some(Instant::now());
    }
    Ok(saved)
}

/// Handy vergessen (auch die Kopplung im Pi)
pub async fn remove() {
    let old = STATE.lock().unwrap().saved.take();
    if let Some(o) = old {
        ctl(&["remove", &o.mac]).await;
    }
    {
        let mut s = STATE.lock().unwrap();
        s.present = None;
        s.rssi = None;
        s.answers = false;
        s.last_seen = None;
    }
    save(&None);
    changed(None, "");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reichweite() {
        assert!(near(true, None, None));
        assert!(near(true, None, Some(-5)), "ohne Messwert zählt die Antwort");
        assert!(near(true, Some(-3), Some(-5)));
        assert!(!near(true, Some(-8), Some(-5)), "zu schwach = zu weit weg");
        assert!(!near(false, Some(0), None));
    }

    #[test]
    fn da_sofort_weg_mit_nachlauf() {
        let s = Duration::from_secs;
        let mut misses = 0;
        assert!(decide(None, true, &mut misses, s(0)));
        // So sah es am 10.12. aus: ein paar Aussetzer hintereinander, 2 m vor der Station
        for k in 1..=6 {
            assert!(decide(Some(true), false, &mut misses, s(5 * k)), "Aussetzer {k} nach {} s: noch da", 5 * k);
        }
        assert!(decide(Some(true), true, &mut misses, s(0)), "antwortet wieder");
        assert_eq!(misses, 0);
        // wirklich weg: erst wenn es oft genug UND lange genug nicht antwortet
        for k in 1..MISSES_AWAY {
            assert!(decide(Some(true), false, &mut misses, AWAY_AFTER + s(k as u64)), "zu wenige Fehlschläge");
        }
        assert!(!decide(Some(true), false, &mut misses, AWAY_AFTER), "lange still und oft genug: weg");
        assert!(!decide(Some(false), false, &mut misses, AWAY_AFTER));
        assert!(decide(Some(false), true, &mut misses, s(0)), "wieder da: sofort");
        assert!(!decide(None, false, &mut misses, s(0)), "unbekannt und keine Antwort: weg");
    }

    #[test]
    fn akku_schonend_anklopfen() {
        assert_eq!(next_probe(true, 0), Duration::from_secs(12), "da: ruhig");
        assert_eq!(next_probe(true, 1), Duration::from_secs(5), "Aussetzer: öfter nachfragen");
        assert_eq!(next_probe(false, 2), Duration::from_secs(3), "weg: schnell merken, wenn es wiederkommt");
    }

    #[test]
    fn ausgaben_lesen() {
        assert_eq!(parse_rssi("RSSI return value: -4\n"), Some(-4));
        assert_eq!(parse_rssi("RSSI return value: 0"), Some(0));
        assert_eq!(parse_rssi("Not connected."), None);
        let d = parse_devices("Device 44:BD:8D:78:D5:20 Nothing Phone (3a)\nDevice xx Kaputt\n");
        assert_eq!(d, vec![("44:BD:8D:78:D5:20".to_string(), "Nothing Phone (3a)".to_string())]);
        assert_eq!(count_questions("[agent] Accept pairing (yes/no): "), 1);
        assert_eq!(count_questions("[NEW] Device"), 0);
        assert_eq!(clean("\u{1b}[0;94m[bluetooth]\u{1b}[0m# Accept pairing (yes/no): "), "[bluetooth]# Accept pairing (yes/no):");
    }
}
