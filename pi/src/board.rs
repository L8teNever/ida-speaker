//! Board am USB-Kabel: Einstellungen lesen/setzen (Zeilenprotokoll aus firmware/main/usbcfg.c)
//! und per espflash flashen (nur auf Knopfdruck).

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

const REPO: &str = "L8teNever/ida-speaker";
const BOARD_JSON: &str = "/etc/ida/board.json";
pub const DEFAULT_SERVER: &str = "wss://ida.kulbarts.com/api/v1/speaker/board";

/// Der USB-Port gehört immer nur einem: Einrichten, Verwaltungsseite und Flashen warten aufeinander.
static PORT: std::sync::Mutex<()> = std::sync::Mutex::new(());
static FLASHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Server und Schlüssel für Boards (aus /etc/ida/board.json, geschrieben von ida-setup oder der Verwaltungsseite).
pub fn config() -> (String, String) {
    let v: Value = std::fs::read_to_string(BOARD_JSON).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let server = v["server"].as_str().filter(|s| !s.is_empty()).unwrap_or(DEFAULT_SERVER).to_string();
    (server, v["token"].as_str().unwrap_or("").to_string())
}

pub fn save_config(server: &str, token: &str) -> Result<(), String> {
    let (old_server, old_token) = config();
    let server = if server.trim().is_empty() { old_server } else { server.trim().to_string() };
    let token = if token.trim().is_empty() { old_token } else { token.trim().to_string() };
    std::fs::create_dir_all("/etc/ida").map_err(|e| e.to_string())?;
    std::fs::write(BOARD_JSON, json!({"server": server, "token": token}).to_string()).map_err(|e| e.to_string())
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

/// Eine Anfrage an das Board, Antwort ist die erste Zeile "IDA:{json}" mit passendem `type`.
/// Der Port wird ohne DTR/RTS-Wechsel geöffnet, damit das Board nicht neu startet.
pub fn ask(req: Value, want: &'static str, timeout: Duration) -> Result<Value, String> {
    if FLASHING.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("Das Board wird gerade geflasht".into());
    }
    let _lock = PORT.lock().unwrap_or_else(|e| e.into_inner());
    let name = find_port().ok_or("Kein Board am USB gefunden")?;
    let mut port = serialport::new(&name, 115_200)
        .timeout(Duration::from_millis(300))
        .dtr_on_open(false)
        .open()
        .map_err(|e| format!("{name}: {e}"))?;
    let _ = port.write_data_terminal_ready(false);
    let _ = port.write_request_to_send(false);
    let mut line = req.to_string();
    line.push('\n');
    port.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(port);
    let start = Instant::now();
    let mut buf = String::new();
    while start.elapsed() < timeout {
        buf.clear();
        match reader.read_line(&mut buf) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => continue,
            Err(e) => return Err(e.to_string()),
        }
        let Some(rest) = buf.trim().strip_prefix("IDA:").or_else(|| buf.find("IDA:{").map(|i| &buf[i + 4..])) else {
            continue;
        };
        if let Ok(v) = serde_json::from_str::<Value>(rest.trim()) {
            if v["type"] == want || v["type"] == "error" {
                return Ok(v);
            }
        }
    }
    Err("Keine Antwort vom Board (läuft die Firmware? Einstellungen per USB gibt es erst nach dem Start)".into())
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

/// Firmware laden und flashen. `log` bekommt jede Meldung (für die Seite).
/// Normal: nur das Programm (`ida-board.bin`) an den App-Platz ota_0 (0x20000) – WLAN, Server und Raum (NVS) bleiben erhalten.
/// `erase`: erst alles löschen, dann das ganze Image ab 0x0 (Bootloader, Partitionen, Programm, Wake-Word-Modell).
pub async fn flash(tag: &str, erase: bool, log: impl Fn(String)) -> Result<(), String> {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            FLASHING.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    FLASHING.store(true, std::sync::atomic::Ordering::SeqCst);
    let _g = Guard;
    // Laufende Abfragen zu Ende kommen lassen, dann gehört der Port dem Flasher
    drop(tokio::task::spawn_blocking(|| drop(PORT.lock().unwrap_or_else(|e| e.into_inner()))).await);
    let list = releases().await?;
    let rel = list
        .as_array()
        .and_then(|a| a.iter().find(|r| r["tag"] == tag))
        .ok_or_else(|| format!("Release {tag} nicht gefunden"))?;
    let dir = "/var/lib/ida/firmware";
    tokio::fs::create_dir_all(dir).await.map_err(|e| e.to_string())?;
    let (key, offset, file) = if erase { ("url_full", "0x0", "full") } else { ("url_app", "0x20000", "app") };
    let url = rel[key].as_str().ok_or("keine Adresse")?.to_string();
    let path = format!("{dir}/{tag}-{file}.bin");
    download(&url, &path, &log).await?;
    let port = find_port().ok_or("Kein Board am USB gefunden (BOOT halten und RESET drücken hilft)")?;
    log(format!("Flashe auf {port} ab {offset} …"));
    if erase {
        log("Alles löschen …".into());
        crate::sys::run("espflash", &["erase-flash", "--port", &port, "--chip", "esp32s3"]).await?;
    }
    let out = crate::sys::run("espflash", &["write-bin", "--port", &port, "--chip", "esp32s3", offset, &path]).await?;
    log(out);
    log("Fertig. Das Board startet neu.".into());
    Ok(())
}

// ---- Automatisch einrichten ----

/// WLAN des Pi (Name, Passwort), damit das Board dasselbe bekommt. Braucht root (nmcli -s).
async fn pi_wifi() -> Option<(String, String)> {
    let act = crate::sys::run("nmcli", &["-t", "-f", "NAME,TYPE", "con", "show", "--active"]).await.ok()?;
    let name = act.lines().find_map(|l| l.strip_suffix(":802-11-wireless"))?.replace("\\:", ":");
    let ssid = crate::sys::run("nmcli", &["-g", "802-11-wireless.ssid", "con", "show", &name]).await.ok()?;
    let psk = crate::sys::run("nmcli", &["-s", "-g", "802-11-wireless-security.psk", "con", "show", &name]).await.unwrap_or_default();
    Some((ssid, psk))
}

/// Beobachtet den USB-Port. Taucht ein Board auf, fragt der Pi es einmal und gibt ihm WLAN, Server, Raum und Schlüssel,
/// wenn sie fehlen. Flasht nie von allein. `status` bekommt eine Meldung für Verwaltungsseite und Display.
pub async fn provision_loop(status: impl Fn(String) + Send + 'static, room: impl Fn() -> String + Send + 'static) {
    let mut handled: Option<String> = None;
    let mut tries = 0u32;
    let mut missing_since = 0u32;
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if FLASHING.load(std::sync::atomic::Ordering::SeqCst) {
            continue;
        }
        let Some(port) = find_port() else {
            // Board abgesteckt (oder startet gerade neu): erst nach ~30 s als „weg“ werten
            missing_since += 1;
            if missing_since > 10 {
                handled = None;
                tries = 0;
                status("Kein Board am USB".into());
            }
            continue;
        };
        missing_since = 0;
        if handled.as_deref() == Some(port.as_str()) && tries == 0 {
            continue; // schon eingerichtet
        }
        if tries >= 3 {
            continue; // aufgegeben, bis das Board neu angesteckt wird
        }
        tokio::time::sleep(Duration::from_secs(4)).await; // Firmware starten lassen
        let info = match tokio::task::spawn_blocking(|| ask(json!({"cmd": "get"}), "info", Duration::from_secs(6))).await {
            Ok(Ok(i)) => i,
            Ok(Err(e)) => {
                tries += 1;
                status(format!("Board antwortet nicht ({e}). Läuft die Firmware? Unter „Firmware flashen“ aufspielen."));
                continue;
            }
            Err(_) => continue,
        };
        let (server, token) = config();
        let room = room();
        let wifi = pi_wifi().await;
        let mut set = serde_json::Map::new();
        if info["server"] != server.as_str() {
            set.insert("server".into(), json!(server));
        }
        if !room.is_empty() && info["room"] != room.as_str() {
            set.insert("room".into(), json!(room));
        }
        if !token.is_empty() && info["has_token"] != true {
            set.insert("token".into(), json!(token));
        }
        if let Some((ssid, psk)) = &wifi {
            if info["ssid"] != ssid.as_str() || info["has_pass"] != !psk.is_empty() {
                set.insert("ssid".into(), json!(ssid));
                if psk.is_empty() {
                    set.insert("open".into(), json!(true));
                } else {
                    set.insert("pass".into(), json!(psk));
                }
            }
        } else if info["ssid"].as_str().unwrap_or("").is_empty() {
            status("Board hat kein WLAN und der Pi hängt an keinem WLAN (LAN-Kabel?). WLAN unter „Board am USB“ eintragen.".into());
            tries = 3;
            continue;
        }
        if set.is_empty() {
            handled = Some(port);
            tries = 0;
            let state = format!("Board {} (Firmware {}): WLAN {}, Server {}", info["id"].as_str().unwrap_or("?"), info["fw"].as_str().unwrap_or("?"), info["wifi_state"].as_str().unwrap_or("?"), info["server_state"].as_str().unwrap_or("?"));
            status(state);
            continue;
        }
        let keys: Vec<String> = set.keys().filter(|k| *k != "pass" && *k != "token" && *k != "open").cloned().collect();
        status(format!("Richte das Board ein ({}) …", keys.join(", ")));
        let mut m = Value::Object(set);
        m["cmd"] = json!("set");
        tries += 1;
        match tokio::task::spawn_blocking(move || ask(m, "set", Duration::from_secs(8))).await {
            Ok(Ok(r)) if r["ok"] == true => status("Board eingerichtet, startet neu …".into()),
            Ok(Ok(r)) => status(format!("Board lehnt die Einstellungen ab: {}", r["error"].as_str().unwrap_or("?"))),
            Ok(Err(e)) => status(format!("Einrichten fehlgeschlagen: {e}")),
            Err(_) => {}
        }
        // Nach dem Neustart des Boards (neuer Anlauf) erneut prüfen; passt dann alles, ist tries wieder 0
        handled = None;
    }
}
