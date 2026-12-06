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

const WIFI_KEEP: &str = include_str!("../image/rootfs/usr/local/sbin/ida-wifi-keep");
const WIFI_KEEP_UNIT: &str = include_str!("../image/rootfs/etc/systemd/system/ida-wifi-keep.service");

/// Auch auf schon laufenden Stationen (Selbst-Update): WLAN-Sicherung installieren, aktivieren und einmal laufen lassen.
pub async fn install_wifi_keep() {
    use std::os::unix::fs::PermissionsExt;
    let (sh, unit) = ("/usr/local/sbin/ida-wifi-keep", "/etc/systemd/system/ida-wifi-keep.service");
    if std::fs::read_to_string(sh).ok().as_deref() == Some(WIFI_KEEP) && std::fs::metadata(unit).is_ok() {
        return;
    }
    if std::fs::write(sh, WIFI_KEEP).is_err() || std::fs::write(unit, WIFI_KEEP_UNIT).is_err() {
        return;
    }
    let _ = std::fs::set_permissions(sh, std::fs::Permissions::from_mode(0o755));
    let _ = run("systemctl", &["daemon-reload"]).await;
    let _ = run("systemctl", &["enable", "ida-wifi-keep.service"]).await;
    let _ = run(sh, &[]).await;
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
