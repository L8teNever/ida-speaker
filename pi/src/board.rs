//! Board am USB-Kabel: Einstellungen lesen/setzen (Zeilenprotokoll aus firmware/main/usbcfg.c)
//! und per espflash flashen (nur auf Knopfdruck).

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

const REPO: &str = "L8teNever/ida-speaker";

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
