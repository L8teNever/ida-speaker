//! Board am USB-Kabel: Einstellungen lesen/setzen (Zeilenprotokoll aus firmware/main/usbcfg.c)
//! und per espflash flashen (nur auf Knopfdruck). Den Port selbst hält `usb.rs`.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const REPO: &str = "L8teNever/ida-speaker";
const BOARD_JSON: &str = "/etc/ida/board.json";
pub const DEFAULT_SERVER: &str = "wss://ida.kulbarts.com/api/v1/speaker/board";
/// Voice-Server im Cloudflare-Netz (private Route 10.7.0.1 über den Tunnel L8teHost, erreichbar mit WARP/Mesh)
pub const DEFAULT_MESH_SERVER: &str = "ws://10.7.0.1:8460/board";

/// Steigt bei jeder Änderung, nach der ein Board neu eingerichtet werden muss (Raum, Server, Schlüssel, Flashen).
static GEN: AtomicU64 = AtomicU64::new(1);
pub fn reprovision() {
    GEN.fetch_add(1, Ordering::SeqCst);
}

/// Einstellungen für Boards (aus /etc/ida/board.json, geschrieben von ida-setup oder der Verwaltungsseite).
pub struct BoardConfig {
    pub server: String,
    pub token: String,
    /// Ton über den Pi (USB) statt über das WLAN des Boards; Standard an
    pub via_pi: bool,
    /// Adresse im Cloudflare-Netz, die der Pi zuerst nimmt, wenn er im Mesh ist (leer = nie)
    pub mesh_server: String,
}

pub fn config_full() -> BoardConfig {
    let v: Value = std::fs::read_to_string(BOARD_JSON).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    BoardConfig {
        server: v["server"].as_str().filter(|s| !s.is_empty()).unwrap_or(DEFAULT_SERVER).to_string(),
        token: v["token"].as_str().unwrap_or("").to_string(),
        via_pi: v["via_pi"].as_bool().unwrap_or(true),
        mesh_server: v["mesh_server"].as_str().unwrap_or(DEFAULT_MESH_SERVER).trim().to_string(),
    }
}

/// Leere Felder bleiben, wie sie sind; `via_pi` und `mesh_server` None = unverändert (mesh_server "" = Mesh aus).
pub fn save_config(server: &str, token: &str, via_pi: Option<bool>, mesh_server: Option<&str>) -> Result<(), String> {
    let old = config_full();
    let server = if server.trim().is_empty() { old.server } else { server.trim().to_string() };
    let token = if token.trim().is_empty() { old.token } else { token.trim().to_string() };
    let via_pi = via_pi.unwrap_or(old.via_pi);
    let mesh_server = mesh_server.map(|m| m.trim().to_string()).unwrap_or(old.mesh_server);
    std::fs::create_dir_all("/etc/ida").map_err(|e| e.to_string())?;
    let v = json!({"server": server, "token": token, "via_pi": via_pi, "mesh_server": mesh_server});
    crate::sys::write_secret(BOARD_JSON, &v.to_string())?;
    reprovision();
    Ok(())
}

/// Erster passender Port des Boards (Espressif USB-Serial-JTAG: 303a:1001).
pub fn find_port() -> Option<String> {
    if let Ok(ports) = serialport::available_ports() {
        for p in ports {
            if let serialport::SerialPortType::UsbPort(u) = &p.port_type {
                if u.vid == 0x303a {
                    return Some(p.port_name);
                }
            }
        }
    }
    // Ohne libudev kommt die VID evtl. nicht mit: über /dev/serial/by-id und ttyACM suchen
    if let Ok(rd) = std::fs::read_dir("/dev/serial/by-id") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            if n.contains("espressif") || n.contains("303a") {
                if let Ok(p) = std::fs::canonicalize(e.path()) {
                    return Some(p.to_string_lossy().into_owned());
                }
            }
        }
    }
    let mut acm: Vec<String> = std::fs::read_dir("/dev")
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("ttyACM"))
        .collect();
    acm.sort();
    acm.first().map(|n| format!("/dev/{n}"))
}

/// Eine Anfrage an das Board (über den Port-Thread in `usb.rs`).
pub fn ask(req: Value, want: &'static str, timeout: Duration) -> Result<Value, String> {
    crate::usb::ask(req, want, timeout)
}

// ---- Firmware ----

/// Releases der Firmware (Tag fw-v*) mit `ida-board.bin` (nur das Programm) und `ida-board-full.bin` (alles ab 0x0).
pub async fn releases() -> Result<Value, String> {
    let cl = client()?;
    let v: Value = cl
        .get(format!("https://api.github.com/repos/{REPO}/releases?per_page=20"))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for r in v.as_array().cloned().unwrap_or_default() {
        let tag = r["tag_name"].as_str().unwrap_or("");
        if !tag.starts_with("fw-v") {
            continue;
        }
        let assets = r["assets"].as_array().cloned().unwrap_or_default();
        let find = |n: &str| assets.iter().find(|x| x["name"] == n).map(|a| a["browser_download_url"].clone());
        if let (Some(full), Some(app)) = (find("ida-board-full.bin"), find("ida-board.bin")) {
            out.push(json!({"tag": tag, "version": tag.trim_start_matches("fw-v"), "url_full": full, "url_app": app, "date": r["published_at"]}));
        }
    }
    Ok(Value::Array(out))
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent("pi-station")
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())
}

async fn download(url: &str, path: &str, log: &impl Fn(String)) -> Result<(), String> {
    log(format!("Lade {} …", url.rsplit('/').next().unwrap_or(url)));
    let bytes = client()?
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    log(format!("{} KB geladen, SHA-256 {}", bytes.len() / 1024, &format!("{:x}", Sha256::digest(&bytes))[..16]));
    if bytes.len() < 100_000 {
        return Err("Datei zu klein, das ist keine Firmware".into());
    }
    tokio::fs::write(path, &bytes).await.map_err(|e| e.to_string())
}

/// NVS (WLAN, Server, Raum, Schlüssel) liegt bei 0x9000..0xF000 (firmware/partitions.csv).
const NVS_START: usize = 0x9000;
const NVS_END: usize = 0xF000;

/// Teilt das ganze Image (ab 0x0, Lücken mit 0xFF) in die Stücke, die geschrieben werden: alles außer dem NVS.
/// Ergebnis: (Adresse, Bytes). Folgende 0xFF am Ende fallen weg (spart Zeit beim Schreiben).
pub fn split_keep_nvs(full: &[u8]) -> Result<Vec<(usize, Vec<u8>)>, String> {
    if full.len() <= NVS_END + 0x10000 {
        return Err("Image zu klein, das ist kein ganzes Board-Image".into());
    }
    // Partitionstabelle (0x8000) beginnt mit 0xAA 0x50
    if full[0x8000] != 0xAA || full[0x8001] != 0x50 {
        return Err("Keine Partitionstabelle bei 0x8000, falsches Image".into());
    }
    if full[NVS_START..NVS_END].iter().any(|&b| b != 0xFF) {
        return Err("Image enthält Daten im Einstellungs-Bereich (NVS), so nicht flashbar".into());
    }
    let tail = &full[NVS_END..];
    let end = tail.iter().rposition(|&b| b != 0xFF).map(|i| i + 1).unwrap_or(0);
    // Auf 4 Byte auffüllen (Flash-Schreiben in Wörtern)
    let end = (end + 3) & !3;
    let end = end.min(tail.len());
    Ok(vec![(NVS_END, tail[..end].to_vec()), (0, full[..NVS_START].to_vec())])
}

async fn wait_port(log: &impl Fn(String)) -> Result<String, String> {
    for _ in 0..40 {
        if let Some(p) = find_port() {
            return Ok(p);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    log("Board nicht gefunden".into());
    Err("Kein Board am USB gefunden (BOOT halten und RESET drücken hilft)".into())
}

async fn espflash_write(port: &str, offset: usize, path: &str) -> Result<String, String> {
    let off = format!("{offset:#x}");
    let args = ["write-bin", "--skip-update-check", "--port", port, "--chip", "esp32s3", &off, path];
    // Port kurz noch belegt (Lock)? Dann ein paar Mal nachfassen statt gleich abzubrechen.
    let mut tries = 0;
    loop {
        match crate::sys::run("espflash", &args).await {
            Err(e) if tries < 5 && (e.contains("exclusive lock") || e.contains("Failed to open serial port")) => {
                tries += 1;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            r => return r,
        }
    }
}

/// Firmware laden und flashen. `log` bekommt jede Meldung (für die Seite).
/// Immer das ganze Image (Bootloader, Partitionen, Programm, Wake-Word-Modell), damit alte Boards mit anderer
/// Aufteilung nicht abstürzen. Normal ohne den NVS-Bereich: WLAN, Server, Raum und Schlüssel bleiben erhalten.
/// `erase` („Alles neu“): auch der NVS wird überschrieben, das Board ist danach unkonfiguriert (der Pi richtet es neu ein).
pub async fn flash(tag: &str, erase: bool, log: impl Fn(String)) -> Result<(), String> {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            crate::usb::resume();
            reprovision();
        }
    }
    let list = releases().await?;
    let rel = list
        .as_array()
        .and_then(|a| a.iter().find(|r| r["tag"] == tag))
        .ok_or_else(|| format!("Release {tag} nicht gefunden"))?;
    let dir = "/var/lib/ida/firmware";
    tokio::fs::create_dir_all(dir).await.map_err(|e| e.to_string())?;
    let url = rel["url_full"].as_str().ok_or("keine Adresse")?.to_string();
    let path = format!("{dir}/{tag}-full.bin");
    download(&url, &path, &log).await?;
    let full = tokio::fs::read(&path).await.map_err(|e| e.to_string())?;
    let parts = if erase { vec![(0usize, full)] } else { split_keep_nvs(&full)? };
    let mut files = Vec::new();
    for (i, (off, data)) in parts.iter().enumerate() {
        let p = format!("{dir}/{tag}-part{i}.bin");
        tokio::fs::write(&p, data).await.map_err(|e| e.to_string())?;
        files.push((*off, p, data.len()));
    }
    log("Gebe den USB-Port frei …".into());
    tokio::task::spawn_blocking(crate::usb::release).await.map_err(|e| e.to_string())?;
    let _g = Guard;
    log(if erase { "Alles neu: ganzes Image, Einstellungen werden gelöscht".into() } else { "Ganzes Image, Einstellungen (WLAN, Server, Raum) bleiben".into() });
    for (off, p, len) in &files {
        let port = wait_port(&log).await?;
        log(format!("Schreibe {} KB ab {off:#x} auf {port} …", len / 1024));
        let out = espflash_write(&port, *off, p).await?;
        log(out.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("ok").to_string());
        tokio::time::sleep(Duration::from_millis(800)).await; // Board startet neu, USB meldet sich neu an
    }
    for (_, p, _) in &files {
        let _ = tokio::fs::remove_file(p).await;
    }
    log("Fertig. Das Board startet neu.".into());
    Ok(())
}

// ---- Automatisch einrichten ----

/// WLAN des Pi (Name, Passwort), damit das Board dasselbe bekommt. Braucht root (nmcli -s).
async fn pi_wifi() -> Option<(String, String)> {
    let act = crate::sys::run("nmcli", &["-t", "-f", "NAME,TYPE", "con", "show", "--active"]).await.ok()?;
    let name = act.lines().find_map(|l| l.strip_suffix(":802-11-wireless"))?.replace("\\:", ":");
    let ssid = crate::sys::run("nmcli", &["-e", "no", "-g", "802-11-wireless.ssid", "con", "show", &name]).await.ok()?;
    let psk = crate::sys::run("nmcli", &["-e", "no", "-s", "-g", "802-11-wireless-security.psk", "con", "show", &name]).await.unwrap_or_default();
    Some((ssid, psk))
}

/// Beobachtet den USB-Port. Taucht ein Board auf, fragt der Pi es und gibt ihm WLAN, Server, Raum und Schlüssel,
/// wenn sie fehlen oder anders sind. Erneut nach jeder Änderung (Raum, Server, Flashen) und nach dem Wiederanstecken.
/// Flasht nie von allein. Antwortet das Board nicht, versucht er es mit wachsender Pause weiter (höchstens alle 5 Min.).
/// `status` bekommt eine Meldung für die Verwaltungsseite.
pub async fn provision_loop(status: impl Fn(String) + Send + 'static, room: impl Fn() -> String + Send + 'static) {
    // (Port-Öffnung, Generation), für die alles passt
    let mut done: Option<(u64, u64)> = None;
    let mut fails = 0u32; // Fehlversuche in Folge (Pause wächst)
    let mut sets = 0u32; // "set" geschickt, ohne dass danach alles passte
    let mut next_try = tokio::time::Instant::now();
    let mut seen: Option<u64> = None;
    let mut absent = 0u32;
    let mut last_gen = 0u64;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if crate::usb::held() {
            continue;
        }
        if crate::usb::port().is_none() {
            // Beim Neustart des Boards ist der Port kurz weg; erst nach 10 s gilt es als abgesteckt
            absent += 1;
            if absent == 5 {
                status("Kein Board am USB".into());
                fails = 0;
                sets = 0;
            }
            done = None;
            continue;
        };
        absent = 0;
        let opened = crate::usb::opens();
        if seen != Some(opened) {
            // Neu angesteckt, Board neu gestartet oder Pi frisch gestartet: Firmware erst starten lassen.
            // `fails` bleibt: übernimmt ein Board die Werte nie, startet es sonst endlos neu.
            seen = Some(opened);
            done = None;
            next_try = next_try.max(tokio::time::Instant::now() + Duration::from_secs(4));
        }
        let generation = GEN.load(Ordering::SeqCst);
        if last_gen != generation {
            last_gen = generation; // neue Einstellungen: neue Chance
            fails = 0;
            sets = 0;
        }
        if done == Some((opened, generation)) {
            continue;
        }
        if tokio::time::Instant::now() < next_try {
            continue;
        }
        let backoff = |fails: u32| Duration::from_secs((10u64 << fails.min(5)).min(300));
        let info = match tokio::task::spawn_blocking(|| ask(json!({"cmd": "get"}), "info", Duration::from_secs(6))).await {
            Ok(Ok(i)) if i["type"] == "info" => i,
            Ok(Ok(i)) => {
                fails += 1;
                next_try = tokio::time::Instant::now() + backoff(fails);
                status(format!("Board antwortet mit Fehler: {}", i["error"].as_str().unwrap_or("?")));
                continue;
            }
            Ok(Err(e)) => {
                fails += 1;
                next_try = tokio::time::Instant::now() + backoff(fails);
                status(format!("Board antwortet nicht ({e}). Läuft die Firmware? Sonst unter „Firmware flashen“ aufspielen."));
                continue;
            }
            Err(_) => continue,
        };
        let cfg = config_full();
        let room = room();
        let wifi = pi_wifi().await;
        let set = wanted_changes(&info, &cfg.server, &cfg.token, &room, wifi.as_ref(), cfg.via_pi);
        if set.is_empty() {
            done = Some((opened, generation));
            fails = 0;
            sets = 0;
            let mic = if info["mic"] == false { ", ohne Mikrofon (Start hing, siehe Board-Log)" } else { "" };
            let way = match info["transport"].as_str() {
                Some("usb") => "Ton über den Pi",
                Some(_) if info["via_pi"] == true => "WLAN-Notbetrieb (Pi kam nicht)",
                _ => "Ton über eigenes WLAN",
            };
            status(format!(
                "Board {} (Firmware {}, Raum {}{mic}, {way}): WLAN {}, Server {}",
                info["id"].as_str().unwrap_or("?"),
                info["fw"].as_str().unwrap_or("?"),
                info["room"].as_str().filter(|r| !r.is_empty()).unwrap_or("–"),
                info["wifi_state"].as_str().unwrap_or("?"),
                info["server_state"].as_str().unwrap_or("?")
            ));
            continue;
        }
        if !set.contains_key("ssid") && info["ssid"].as_str().unwrap_or("").is_empty() {
            status("Board hat kein WLAN und der Pi hängt an keinem WLAN (LAN-Kabel?). WLAN unter „Board am USB“ eintragen.".into());
            done = Some((opened, generation)); // nicht ständig wiederholen; neuer Versuch nach einer Änderung
            continue;
        }
        let keys: Vec<String> = set.keys().filter(|k| *k != "pass" && *k != "token" && *k != "open").cloned().collect();
        status(format!("Richte das Board ein ({}) …", keys.join(", ")));
        let mut m = Value::Object(set);
        m["cmd"] = json!("set");
        fails += 1;
        sets += 1;
        next_try = tokio::time::Instant::now() + Duration::from_secs(12); // Board startet nach "set" neu
        match tokio::task::spawn_blocking(move || ask(m, "set", Duration::from_secs(8))).await {
            Ok(Ok(r)) if r["ok"] == true => status("Board eingerichtet, startet neu …".into()),
            Ok(Ok(r)) => {
                next_try = tokio::time::Instant::now() + backoff(fails);
                status(format!("Board lehnt die Einstellungen ab: {}", r["error"].as_str().unwrap_or("?")))
            }
            Ok(Err(e)) => {
                next_try = tokio::time::Instant::now() + backoff(fails);
                status(format!("Einrichten fehlgeschlagen: {e}"))
            }
            Err(_) => {}
        }
        if sets >= 4 {
            // Übernimmt das Board die Werte nicht (z. B. alte Firmware), nicht endlos neu starten lassen
            status("Board übernimmt die Einstellungen nicht. Bitte neue Firmware flashen.".into());
            done = Some((opened, generation));
        }
    }
}

/// Was dem Board fehlt oder anders ist als beim Pi. Leer = alles passt.
pub fn wanted_changes(info: &Value, server: &str, token: &str, room: &str, wifi: Option<&(String, String)>, via_pi: bool) -> serde_json::Map<String, Value> {
    let mut set = serde_json::Map::new();
    // Ton über den Pi kennt erst Firmware 0.6 (Feld "via_pi" in info); ältere Boards nicht danach fragen
    if info.get("via_pi").is_some() && info["via_pi"] != via_pi {
        set.insert("via_pi".into(), json!(via_pi));
    }
    if info["server"] != server {
        set.insert("server".into(), json!(server));
    }
    if !room.is_empty() && info["room"] != room {
        set.insert("room".into(), json!(room));
    }
    if !token.is_empty() && info["has_token"] != true {
        set.insert("token".into(), json!(token));
    }
    if let Some((ssid, psk)) = wifi {
        if !ssid.is_empty() && (info["ssid"] != ssid.as_str() || info["has_pass"] != !psk.is_empty()) {
            set.insert("ssid".into(), json!(ssid));
            if psk.is_empty() {
                set.insert("open".into(), json!(true));
            } else {
                set.insert("pass".into(), json!(psk));
            }
        }
    }
    // "set" verlangt WLAN und Server zusammen: fehlt eins, den Stand des Boards mitschicken
    if !set.is_empty() && !set.contains_key("ssid") {
        if let Some(s) = info["ssid"].as_str().filter(|s| !s.is_empty()) {
            set.insert("ssid".into(), json!(s));
        }
    }
    if !set.is_empty() && !set.contains_key("server") {
        set.insert("server".into(), json!(server));
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_keeps_nvs() {
        let mut full = vec![0xFFu8; 0x40000];
        full[0] = 0xE9;
        full[0x8000] = 0xAA;
        full[0x8001] = 0x50;
        full[0x20000] = 0xE9;
        full[0x30001] = 0x12;
        let parts = split_keep_nvs(&full).unwrap();
        assert_eq!(parts[0].0, 0xF000);
        assert_eq!(parts[0].1.len(), 0x30004 - 0xF000);
        assert_eq!(parts[1].0, 0);
        assert_eq!(parts[1].1.len(), 0x9000);
        full[0x9100] = 0;
        assert!(split_keep_nvs(&full).is_err());
    }

    #[test]
    fn changes() {
        let info = json!({"ssid": "Netz", "has_pass": true, "server": "wss://a/b", "has_token": true, "room": ""});
        let wifi = ("Netz".to_string(), "geheim".to_string());
        let c = wanted_changes(&info, "wss://a/b", "t", "simon", Some(&wifi), true);
        assert_eq!(c.get("room").unwrap(), "simon");
        assert_eq!(c.get("ssid").unwrap(), "Netz"); // mitgeschickt, sonst lehnt das Board ab
        assert!(!c.contains_key("pass")); // Passwort bleibt auf dem Board
        let info = json!({"ssid": "Netz", "has_pass": true, "server": "wss://a/b", "has_token": true, "room": "simon"});
        assert!(wanted_changes(&info, "wss://a/b", "t", "simon", Some(&wifi), true).is_empty());
        // alte Firmware ohne "via_pi": nichts verlangen, sonst endloses "set"
        assert!(!wanted_changes(&info, "wss://a/b", "t", "simon", Some(&wifi), true).contains_key("via_pi"));
        let mut new = info.clone();
        new["via_pi"] = json!(false);
        assert_eq!(wanted_changes(&new, "wss://a/b", "t", "simon", Some(&wifi), true).get("via_pi").unwrap(), true);
    }
}
