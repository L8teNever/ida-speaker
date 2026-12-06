//! Pi-Zustand, WLAN (nmcli) und ida-connect (Kopplung mit IDA Health).

use serde_json::{Value, json};
use tokio::process::Command;

/// Befehl ausführen, Ausgabe (stdout) zurück oder Fehlertext.
pub async fn run(prog: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(prog)
        .args(args)
        .output()
        .await
        .map_err(|e| format!("{prog}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let out = String::from_utf8_lossy(&out.stdout);
        Err(format!("{prog}: {}", if err.trim().is_empty() { out.trim() } else { err.trim() }))
    }
}

async fn read(path: &str) -> Option<String> {
    tokio::fs::read_to_string(path).await.ok().map(|s| s.trim().to_string())
}

/// Die Raspberry-Pi-Unterspannung aus `vcgencmd get_throttled` (Bit 0 = jetzt, Bit 16 = seit Start).
fn throttled(raw: &str) -> Value {
    let v = raw.trim().strip_prefix("throttled=0x").and_then(|h| u32::from_str_radix(h, 16).ok());
    match v {
        Some(v) => json!({"undervoltage": v & 1 != 0, "undervoltage_seen": v & (1 << 16) != 0, "raw": raw.trim()}),
        None => Value::Null,
    }
}

pub async fn status(room: &str) -> Value {
    let temp = read("/sys/class/thermal/thermal_zone0/temp")
        .await
        .and_then(|t| t.parse::<f64>().ok())
        .map(|t| t / 1000.0);
    let uptime = read("/proc/uptime")
        .await
        .and_then(|u| u.split_whitespace().next().and_then(|s| s.parse::<f64>().ok()))
        .unwrap_or(0.0);
    let hostname = read("/etc/hostname").await.unwrap_or_default();
    let ip = run("hostname", &["-I"]).await.unwrap_or_default();
    let wifi = run("nmcli", &["-t", "-f", "active,ssid,signal", "dev", "wifi"]).await.unwrap_or_default();
    let (ssid, signal) = wifi
        .lines()
        .find_map(|l| l.strip_prefix("yes:"))
        .map(|r| {
            let (s, sig) = r.rsplit_once(':').unwrap_or((r, "0"));
            (s.replace("\\:", ":"), sig.parse::<u32>().unwrap_or(0))
        })
        .unzip();
    let power = match run("vcgencmd", &["get_throttled"]).await {
        Ok(r) => throttled(&r),
        Err(_) => Value::Null,
    };
    json!({
        "room": room,
        "hostname": hostname,
        "ip": ip.split_whitespace().collect::<Vec<_>>(),
        "wifi": {"ssid": ssid, "signal": signal},
        "temp_c": temp,
        "uptime_s": uptime as u64,
        "power": power,
        "connect": connect_status().await,
        "version": env!("CARGO_PKG_VERSION"),
    })
}

// ---- WLAN ----

pub async fn wifi_scan() -> Result<Value, String> {
    let _ = run("nmcli", &["dev", "wifi", "rescan"]).await; // darf scheitern (zu oft hintereinander)
    let out = run("nmcli", &["-t", "-f", "ssid,signal,security", "dev", "wifi", "list"]).await?;
    let mut nets: Vec<Value> = Vec::new();
    for l in out.lines() {
        // Felder sind mit ":" getrennt, ":" im Namen als "\:" – von hinten trennen
        let Some((rest, sec)) = l.rsplit_once(':') else { continue };
        let Some((ssid, sig)) = rest.rsplit_once(':') else { continue };
        let ssid = ssid.replace("\\:", ":");
        if ssid.is_empty() || nets.iter().any(|n| n["ssid"] == ssid) {
            continue;
        }
        nets.push(json!({"ssid": ssid, "signal": sig.parse::<u32>().unwrap_or(0), "secure": !sec.is_empty()}));
    }
    nets.sort_by_key(|n| std::cmp::Reverse(n["signal"].as_u64().unwrap_or(0)));
    Ok(Value::Array(nets))
}

pub async fn wifi_connect(ssid: &str, pass: &str) -> Result<String, String> {
    if ssid.is_empty() {
        return Err("Netzname fehlt".into());
    }
    let mut args = vec!["dev", "wifi", "connect", ssid];
    if !pass.is_empty() {
        args.extend(["password", pass]);
    }
    let r = run("nmcli", &args).await;
    if r.is_ok() {
        let _ = run("/usr/local/sbin/ida-wifi-keep", &["save"]).await; // WLAN sofort sichern + sync
    }
    r
}

/// Ist der Pi im Cloudflare-Netz (WARP/Mesh über ida-connect)? Dann gibt es die Schnittstelle CloudflareWARP.
pub fn mesh_up() -> bool {
    std::path::Path::new("/sys/class/net/CloudflareWARP").exists()
}

/// Datei nur für root lesbar schreiben (Passwörter, Schlüssel), danach sync.
pub fn write_secret(path: &str, content: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = format!("{path}.tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| format!("{tmp}: {e}"))?;
    f.write_all(content.as_bytes()).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    unsafe { libc::sync() };
    Ok(())
}

/// Systemdateien, die zur Station gehören. Stehen auch im Image (image/rootfs); hier landen sie zusätzlich auf schon
/// laufenden Stationen (nach dem Selbst-Update), ohne neue SD-Karte.
const SYSTEM_FILES: &[(&str, &str, u32)] = &[
    ("/usr/local/sbin/ida-wifi-keep", include_str!("../image/rootfs/usr/local/sbin/ida-wifi-keep"), 0o755),
    ("/etc/systemd/system/ida-wifi-keep.service", include_str!("../image/rootfs/etc/systemd/system/ida-wifi-keep.service"), 0o644),
    ("/etc/NetworkManager/conf.d/ida-wifi.conf", include_str!("../image/rootfs/etc/NetworkManager/conf.d/ida-wifi.conf"), 0o644),
    ("/etc/systemd/journald.conf.d/ida.conf", include_str!("../image/rootfs/etc/systemd/journald.conf.d/ida.conf"), 0o644),
];

/// Fehlende oder veraltete Systemdateien schreiben und die betroffenen Dienste anstoßen. Danach: WLAN-Profile
/// geben nie auf (autoconnect-retries 0), Stromsparen aus, WLAN-Zugang gesichert.
pub async fn install_system() {
    use std::os::unix::fs::PermissionsExt;
    let mut changed = Vec::new();
    for (path, content, mode) in SYSTEM_FILES {
        if std::fs::read_to_string(path).ok().as_deref() == Some(*content) {
            continue;
        }
        if let Some(dir) = std::path::Path::new(path).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match std::fs::write(path, content) {
            Ok(()) => {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(*mode));
                changed.push(*path);
            }
            Err(e) => tracing::warn!("{path}: {e}"),
        }
    }
    if !changed.is_empty() {
        tracing::info!("Systemdateien aktualisiert: {}", changed.join(", "));
        let _ = run("systemctl", &["daemon-reload"]).await;
        let _ = run("systemctl", &["enable", "ida-wifi-keep.service"]).await;
    }
    if changed.iter().any(|p| p.contains("journald")) {
        let _ = std::fs::create_dir_all("/var/log/journal");
        let _ = run("systemd-tmpfiles", &["--create", "--prefix", "/var/log/journal"]).await;
        let _ = run("systemctl", &["restart", "systemd-journald"]).await;
        let _ = run("journalctl", &["--flush"]).await;
    }
    if changed.iter().any(|p| p.contains("NetworkManager")) {
        // Neu laden, ohne die Verbindung zu trennen (gilt beim nächsten Verbinden)
        let _ = run("nmcli", &["general", "reload", "conf"]).await;
    }
    let _ = run("iw", &["dev", "wlan0", "set", "power_save", "off"]).await;
    for name in wifi_profiles().await {
        let _ = run("nmcli", &["con", "modify", &name, "connection.autoconnect", "yes", "connection.autoconnect-retries", "0", "802-11-wireless.powersave", "2"]).await;
    }
    let _ = run("/usr/local/sbin/ida-wifi-keep", &[]).await;
}

/// Namen aller gespeicherten WLAN-Profile
async fn wifi_profiles() -> Vec<String> {
    run("nmcli", &["-t", "-f", "NAME,TYPE", "con", "show"])
        .await
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_suffix(":802-11-wireless"))
        .map(|n| n.replace("\\:", ":"))
        .collect()
}

/// Ist der Pi im Netz (WLAN oder Kabel)?
async fn online() -> bool {
    run("nmcli", &["-t", "-f", "TYPE,STATE", "dev"])
        .await
        .unwrap_or_default()
        .lines()
        .any(|l| (l.starts_with("wifi:") || l.starts_with("ethernet:")) && l.ends_with(":connected"))
}

/// SSID eines gespeicherten Profils
async fn profile_ssid(name: &str) -> String {
    run("nmcli", &["-g", "802-11-wireless.ssid", "con", "show", name]).await.unwrap_or_default().trim().to_string()
}

/// Gerade sichtbare WLAN-Namen (nach frischem Scan)
async fn visible_ssids() -> Vec<String> {
    let _ = run("nmcli", &["dev", "wifi", "rescan"]).await; // darf scheitern (zu oft hintereinander)
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    run("nmcli", &["-t", "-f", "SSID", "dev", "wifi", "list"])
        .await
        .unwrap_or_default()
        .lines()
        .map(|l| l.replace("\\:", ":"))
        .filter(|l| !l.is_empty())
        .collect()
}

/// Wächter: Ohne Netz baut er die Verbindung selbst wieder auf, statt zu warten, bis jemand den Pi neu startet.
/// Jede Minute ohne Netz: WLAN neu suchen und jedes gespeicherte WLAN, das in Reichweite ist, verbinden
/// (fehlen alle Profile, aus der Sicherung wiederherstellen). Nach 5 Min.: zusätzlich WLAN aus und an.
/// Nach 10 Min.: NetworkManager neu starten. Danach von vorn, die Minutenversuche laufen immer weiter.
pub async fn wifi_watchdog() {
    let mut down_since: Option<std::time::Instant> = None;
    let mut last_try: Option<std::time::Instant> = None;
    let mut step = 0u8;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        if online().await {
            if down_since.take().is_some() {
                tracing::info!("Netz wieder da");
                let _ = run("/usr/local/sbin/ida-wifi-keep", &["save"]).await;
            }
            last_try = None;
            step = 0;
            continue;
        }
        let since = *down_since.get_or_insert_with(std::time::Instant::now);
        let mins = since.elapsed().as_secs() / 60;
        if mins >= 5 && step == 0 {
            step = 1;
            tracing::warn!("Kein Netz seit 5 Min., WLAN aus und an");
            let _ = run("nmcli", &["radio", "wifi", "off"]).await;
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            let _ = run("rfkill", &["unblock", "wifi"]).await;
            let _ = run("nmcli", &["radio", "wifi", "on"]).await;
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        } else if mins >= 10 && step == 1 {
            tracing::warn!("Kein Netz seit 10 Min., starte NetworkManager neu");
            let _ = run("systemctl", &["restart", "NetworkManager"]).await;
            down_since = Some(std::time::Instant::now());
            last_try = Some(std::time::Instant::now()); // NM erst mal selbst verbinden lassen
            step = 0;
            continue;
        }
        // Jede Minute: suchen und verbinden
        if since.elapsed().as_secs() < 60 || last_try.is_some_and(|t| t.elapsed().as_secs() < 60) {
            continue;
        }
        last_try = Some(std::time::Instant::now());
        let profiles = wifi_profiles().await;
        if profiles.is_empty() {
            tracing::warn!("Kein Netz und keine WLAN-Profile, stelle aus der Sicherung wieder her");
            let _ = run("/usr/local/sbin/ida-wifi-keep", &[]).await;
            continue;
        }
        let visible = visible_ssids().await;
        let mut tried = false;
        for p in &profiles {
            let ssid = profile_ssid(p).await;
            let ssid = if ssid.is_empty() { p.clone() } else { ssid };
            if !visible.iter().any(|v| *v == ssid) {
                continue;
            }
            tried = true;
            tracing::info!("Kein Netz seit {} Min., verbinde mit „{ssid}“", mins.max(1));
            if run("nmcli", &["--wait", "30", "con", "up", p]).await.is_ok() {
                break;
            }
        }
        if !tried {
            tracing::info!("Kein Netz seit {} Min., kein gespeichertes WLAN in Reichweite ({} sichtbar)", mins.max(1), visible.len());
        }
    }
}

// ---- ida-connect ----

pub async fn connect_status() -> Value {
    let installed = tokio::fs::metadata("/usr/local/bin/ida-connect").await.is_ok();
    let active = run("systemctl", &["is-active", "ida-connect"]).await.unwrap_or_default() == "active";
    let pin = if installed { run("ida-connect", &["pin"]).await.ok() } else { None };
    json!({"installed": installed, "running": active, "port": 1111, "pin": pin})
}

/// Koppeln: Adresse von Health setzen und den Einmal-Code ablegen (so macht es auch install.sh).
pub async fn connect_pair(server: &str, code: &str) -> Result<String, String> {
    let code = code.trim();
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("Code ungültig (nur Buchstaben, Zahlen, Bindestrich)".into());
    }
    if tokio::fs::metadata("/usr/local/bin/ida-connect").await.is_err() {
        return Err("ida-connect ist nicht installiert".into());
    }
    let server = server.trim();
    if !server.is_empty() {
        if !server.starts_with("https://") && !server.starts_with("http://") {
            return Err("Adresse von Health muss mit https:// beginnen".into());
        }
        run("ida-connect", &["server", server]).await?;
    }
    tokio::fs::create_dir_all("/etc/ida-connect").await.map_err(|e| e.to_string())?;
    tokio::fs::write("/etc/ida-connect/pair-code", code).await.map_err(|e| e.to_string())?;
    run("systemctl", &["restart", "ida-connect"]).await?;
    Ok("Code abgelegt, ida-connect neu gestartet. In Health sollte das Gerät gleich auftauchen.".into())
}
