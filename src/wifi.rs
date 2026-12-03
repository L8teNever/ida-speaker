//! WLAN des Pi über NetworkManager (nmcli über den D-Bus des Hosts, siehe docker-compose.yml).
//! Ohne Netz öffnet der Lautsprecher ein Einrichtungs-WLAN; darüber erreicht man die Website und wählt das richtige WLAN.

use crate::state::App;
use serde::Serialize;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;

/// Solange ein Verbindungsversuch über die Website läuft, lässt der Wächter den Hotspot in Ruhe.
pub static CONNECTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Name der Hotspot-Verbindung in NetworkManager.
pub const HOTSPOT: &str = "ida-speaker-setup";

fn host_bus() -> Option<String> {
    let path = std::env::var("HOST_DBUS_SOCKET")
        .unwrap_or_else(|_| "/run/host-dbus/system_bus_socket".into());
    std::path::Path::new(&path)
        .exists()
        .then(|| format!("unix:path={path}"))
}

pub fn available() -> bool {
    host_bus().is_some() && which("nmcli")
}

fn which(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

/// Führt nmcli gegen den NetworkManager des Hosts aus.
pub async fn nmcli(args: &[&str]) -> anyhow::Result<String> {
    let bus = host_bus().ok_or_else(|| {
        anyhow::anyhow!("Kein Zugriff auf das Netzwerk des Pi (D-Bus des Hosts nicht eingebunden)")
    })?;
    let out = tokio::time::timeout(
        Duration::from_secs(45),
        Command::new("nmcli")
            .env("DBUS_SYSTEM_BUS_ADDRESS", bus)
            .args(args)
            .output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("nmcli antwortet nicht"))??;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() {
        Ok(text)
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!("{}", if err.is_empty() { text } else { err })
    }
}

/// Zerlegt eine Zeile von `nmcli -t` (Trenner `:`, maskiert als `\:`).
pub fn split_terse(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for c in line.chars() {
        match (esc, c) {
            (true, c) => {
                out.last_mut().unwrap().push(c);
                esc = false;
            }
            (false, '\\') => esc = true,
            (false, ':') => out.push(String::new()),
            (false, c) => out.last_mut().unwrap().push(c),
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Network {
    pub ssid: String,
    pub signal: u32,
    pub security: String,
    pub in_use: bool,
    pub saved: bool,
    /// Gerade in Reichweite (gespeicherte Netze, die weg sind, stehen trotzdem in der Liste).
    pub in_range: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Status {
    pub available: bool,
    pub ssid: String,
    pub hotspot: bool,
    pub ethernet: bool,
    pub ip: String,
    pub hostname: String,
    pub error: String,
}

/// Netze in Reichweite, stärkstes zuerst, jedes nur einmal.
pub fn parse_networks(list: &str, saved: &[String]) -> Vec<Network> {
    let mut nets: Vec<Network> = Vec::new();
    for line in list.lines() {
        let f = split_terse(line);
        if f.len() < 4 || f[1].is_empty() {
            continue;
        }
        let n = Network {
            in_use: f[0].trim() == "*",
            ssid: f[1].clone(),
            signal: f[2].trim().parse().unwrap_or(0),
            security: f[3].trim().to_string(),
            saved: saved.contains(&f[1]),
            in_range: true,
        };
        match nets.iter_mut().find(|x| x.ssid == n.ssid) {
            Some(x) => {
                x.in_use |= n.in_use;
                x.signal = x.signal.max(n.signal);
            }
            None => nets.push(n),
        }
    }
    nets.sort_by(|a, b| b.in_use.cmp(&a.in_use).then(b.signal.cmp(&a.signal)));
    nets
}

/// Gespeicherte WLAN-Verbindungen: (Name, SSID). Der Hotspot zählt nicht.
async fn saved_wifi() -> Vec<(String, String)> {
    let Ok(list) = nmcli(&["-t", "-f", "NAME,TYPE", "connection", "show"]).await else {
        return vec![];
    };
    let mut out = Vec::new();
    for line in list.lines() {
        let f = split_terse(line);
        if f.len() >= 2 && f[1].contains("wireless") && f[0] != HOTSPOT {
            let ssid = nmcli(&["-g", "802-11-wireless.ssid", "connection", "show", &f[0]])
                .await
                .unwrap_or_else(|_| f[0].clone());
            out.push((f[0].clone(), ssid));
        }
    }
    out
}

pub async fn status() -> Status {
    let mut st = Status {
        available: available(),
        hostname: hostname(),
        ..Default::default()
    };
    if !st.available {
        st.error = "WLAN-Steuerung nicht verfügbar – Container ohne D-Bus des Pi gestartet (siehe install.sh)".into();
        return st;
    }
    match nmcli(&[
        "-t",
        "-f",
        "NAME,TYPE,DEVICE",
        "connection",
        "show",
        "--active",
    ])
    .await
    {
        Ok(list) => {
            for line in list.lines() {
                let f = split_terse(line);
                if f.len() < 3 {
                    continue;
                }
                if f[0] == HOTSPOT {
                    st.hotspot = true;
                } else if f[1].contains("wireless") {
                    st.ssid = nmcli(&["-g", "802-11-wireless.ssid", "connection", "show", &f[0]])
                        .await
                        .unwrap_or_else(|_| f[0].clone());
                } else if f[1].contains("ethernet") {
                    st.ethernet = true;
                }
            }
        }
        Err(e) => st.error = e.to_string(),
    }
    if let Ok(ips) = nmcli(&["-g", "IP4.ADDRESS", "device", "show"]).await {
        st.ip = ips
            .split(['\n', '|'])
            .map(str::trim)
            .find(|a| !a.is_empty() && !a.starts_with("127."))
            .unwrap_or("")
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
    }
    st
}

pub async fn scan() -> anyhow::Result<Vec<Network>> {
    let saved: Vec<String> = saved_wifi().await.into_iter().map(|(_, s)| s).collect();
    let list = nmcli(&[
        "-t",
        "-f",
        "IN-USE,SSID,SIGNAL,SECURITY",
        "device",
        "wifi",
        "list",
        "--rescan",
        "auto",
    ])
    .await?;
    let mut nets = parse_networks(&list, &saved);
    // Gespeicherte WLANs, die gerade nicht in Reichweite sind, trotzdem zeigen (zum Vergessen)
    for ssid in saved {
        if !nets.iter().any(|n| n.ssid == ssid) {
            nets.push(Network {
                ssid,
                signal: 0,
                security: String::new(),
                in_use: false,
                saved: true,
                in_range: false,
            });
        }
    }
    Ok(nets)
}

/// Kommt der Pi wirklich ins Internet? (TCP-Verbindung zu bekannten Diensten, ohne DNS.)
pub async fn has_internet() -> bool {
    for addr in ["1.1.1.1:443", "8.8.8.8:443", "9.9.9.9:443"] {
        let t = tokio::time::timeout(Duration::from_secs(4), tokio::net::TcpStream::connect(addr))
            .await;
        if matches!(t, Ok(Ok(_))) {
            return true;
        }
    }
    false
}

/// Verbunden, aber ohne Internet: andere gespeicherte WLANs in Reichweite der Reihe nach probieren.
/// Klappt keins, geht es zurück zum bisherigen. Gibt den Namen des WLANs zurück, mit dem es klappt.
async fn try_other_saved(current_ssid: &str) -> Option<String> {
    let in_range: Vec<String> = nmcli(&[
        "-t", "-f", "SSID", "device", "wifi", "list", "--rescan", "yes",
    ])
    .await
    .ok()?
    .lines()
    .map(|l| split_terse(l).into_iter().next().unwrap_or_default())
    .collect();
    for (name, ssid) in saved_wifi().await {
        if ssid == current_ssid || !in_range.contains(&ssid) {
            continue;
        }
        if nmcli(&["connection", "up", &name]).await.is_ok() {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if has_internet().await {
                return Some(ssid);
            }
        }
    }
    // Nichts ging: zurück zum alten Netz
    for (name, ssid) in saved_wifi().await {
        if ssid == current_ssid {
            let _ = nmcli(&["connection", "up", &name]).await;
        }
    }
    None
}

/// Fehlertext, wenn für ein gesichertes WLAN kein (gültiges) Passwort da ist. Die Website fragt dann danach.
pub const NEED_PASSWORD: &str =
    "Passwort fehlt oder ist falsch – bitte das WLAN-Passwort eingeben.";

/// Meldet NetworkManager, dass ihm das Passwort fehlt oder es nicht passt?
pub fn is_secret_error(e: &str) -> bool {
    let e = e.to_lowercase();
    e.contains("secrets were required")
        || e.contains("no secrets")
        || e.contains("psk")
        || e.contains("802-1x")
        || e.contains("key-mgmt")
        || e.contains("password")
}

/// Verbindet mit einem WLAN. Läuft die Seite gerade über den Hotspot, bricht die Verbindung dabei ab (gleiches Funkmodul).
///
/// Ohne Passwort wird ein gespeichertes Profil benutzt. Fehlt dort das Passwort (z. B. nach einem
/// abgebrochenen Versuch), kommt [`NEED_PASSWORD`]. Mit Passwort werden alte Profile des Netzes
/// vorher gelöscht und das Profil fest mit Passwort angelegt; schlägt es fehl, wird es wieder entfernt,
/// damit kein halbes Profil ohne Passwort zurückbleibt.
pub async fn connect(ssid: &str, password: &str) -> anyhow::Result<String> {
    let saved: Vec<String> = saved_wifi()
        .await
        .into_iter()
        .filter(|(_, s)| s == ssid)
        .map(|(n, _)| n)
        .collect();
    if password.is_empty() {
        let Some(name) = saved.first() else {
            // Offenes Netz (oder die Website weiß die Sicherung nicht): einfach probieren
            return match nmcli(&["device", "wifi", "connect", ssid]).await {
                Ok(t) => Ok(t),
                Err(e) if is_secret_error(&e.to_string()) => {
                    remove_profiles(ssid).await;
                    anyhow::bail!(NEED_PASSWORD)
                }
                Err(e) => Err(e),
            };
        };
        return match nmcli(&["connection", "up", name]).await {
            Ok(t) => Ok(t),
            Err(e) if is_secret_error(&e.to_string()) => anyhow::bail!(NEED_PASSWORD),
            Err(e) => Err(e),
        };
    }
    if password.len() < 8 || password.len() > 64 {
        anyhow::bail!("Ein WLAN-Passwort hat 8 bis 63 Zeichen.");
    }
    for name in &saved {
        let _ = nmcli(&["connection", "delete", name]).await;
    }
    let res = match nmcli(&["device", "wifi", "connect", ssid, "password", password]).await {
        // Ältere nmcli legen das Profil manchmal ohne Sicherungsart an – dann von Hand
        Err(e) if e.to_string().contains("key-mgmt") => {
            remove_profiles(ssid).await;
            add_psk_profile(ssid, password).await
        }
        r => r,
    };
    match res {
        Ok(t) => {
            keep_profile(ssid).await;
            Ok(t)
        }
        Err(e) => {
            remove_profiles(ssid).await;
            if is_secret_error(&e.to_string()) {
                anyhow::bail!("Das Passwort passt nicht zu „{ssid}“.")
            }
            Err(e)
        }
    }
}

/// Speichert ein WLAN vorab, ohne zu verbinden (auch wenn es gerade nicht in Reichweite ist).
/// Der Pi verbindet sich später von selbst, sobald es da ist.
pub async fn add_only(ssid: &str, password: &str) -> anyhow::Result<()> {
    if !password.is_empty() && !(8..=64).contains(&password.len()) {
        anyhow::bail!("Ein WLAN-Passwort hat 8 bis 63 Zeichen.");
    }
    remove_profiles(ssid).await;
    let mut args = vec![
        "connection",
        "add",
        "type",
        "wifi",
        "con-name",
        ssid,
        "ssid",
        ssid,
        "connection.autoconnect",
        "yes",
    ];
    if !password.is_empty() {
        args.extend([
            "wifi-sec.key-mgmt",
            "wpa-psk",
            "wifi-sec.psk",
            password,
            "wifi-sec.psk-flags",
            "0",
        ]);
    }
    nmcli(&args).await?;
    Ok(())
}

/// Legt ein WPA-Profil mit fest gespeichertem Passwort an und verbindet.
async fn add_psk_profile(ssid: &str, password: &str) -> anyhow::Result<String> {
    nmcli(&[
        "connection",
        "add",
        "type",
        "wifi",
        "con-name",
        ssid,
        "ssid",
        ssid,
        "wifi-sec.key-mgmt",
        "wpa-psk",
        "wifi-sec.psk",
        password,
        "wifi-sec.psk-flags",
        "0",
        "connection.autoconnect",
        "yes",
    ])
    .await?;
    nmcli(&["connection", "up", ssid]).await
}

/// Passwort fest im Profil speichern und automatisch verbinden – so ist das WLAN auch nach einem Neustart wieder da.
/// (Ohne Schlüsselbund im Container legt nmcli das Passwort sonst unter Umständen nur für diese Sitzung ab.)
async fn keep_profile(ssid: &str) {
    for (name, s) in saved_wifi().await {
        if s == ssid {
            let _ = nmcli(&[
                "connection",
                "modify",
                &name,
                "wifi-sec.psk-flags",
                "0",
                "connection.autoconnect",
                "yes",
            ])
            .await;
        }
    }
}

async fn remove_profiles(ssid: &str) {
    for (name, s) in saved_wifi().await {
        if s == ssid {
            let _ = nmcli(&["connection", "delete", &name]).await;
        }
    }
}

pub async fn forget(ssid: &str) -> anyhow::Result<()> {
    for (name, s) in saved_wifi().await {
        if s == ssid {
            nmcli(&["connection", "delete", &name]).await?;
        }
    }
    Ok(())
}

pub async fn hotspot_up(ssid: &str, password: &str) -> anyhow::Result<()> {
    let _ = nmcli(&["connection", "delete", HOTSPOT]).await;
    nmcli(&[
        "device", "wifi", "hotspot", "con-name", HOTSPOT, "ssid", ssid, "password", password,
    ])
    .await?;
    Ok(())
}

async fn hotspot_down() {
    let _ = nmcli(&["connection", "down", HOTSPOT]).await;
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/host-hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Wächter: ohne LAN und WLAN öffnet er nach einer Weile den Hotspot. Gibt es gespeicherte WLANs, macht er ihn
/// alle 5 Minuten kurz zu, damit der Pi sich wieder mit ihnen verbinden kann.
pub async fn run(app: Arc<App>) {
    if !available() {
        app.log("WLAN-Steuerung nicht verfügbar (D-Bus des Pi nicht eingebunden)");
        return;
    }
    let mut offline_since: Option<Instant> = None;
    let mut hotspot_since: Option<Instant> = None;
    let mut was_maintenance = false;
    let mut noinet_since: Option<Instant> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(15)).await;
        if CONNECTING.load(std::sync::atomic::Ordering::Relaxed) {
            continue;
        }
        let cfg = app.cfg().wifi;
        let grace = Duration::from_secs(cfg.hotspot_after_s.clamp(30, 3600));
        let st = status().await;
        {
            let mut s = app.status.lock().unwrap();
            s.wifi = st.clone();
        }
        if !st.error.is_empty() {
            continue;
        }
        let online = st.ethernet || !st.ssid.is_empty();
        // Wartungsmodus: Hotspot immer an (auch nach Neustart), nie von selbst zu
        if cfg.maintenance {
            was_maintenance = true;
            if !st.hotspot {
                app.log(format!(
                    "Wartungsmodus – öffne Einrichtungs-WLAN „{}“ (Website: http://10.42.0.1:8080)",
                    cfg.hotspot_ssid
                ));
                if let Err(e) = hotspot_up(&cfg.hotspot_ssid, &cfg.hotspot_password).await {
                    app.log(format!("Einrichtungs-WLAN geht nicht: {e}"));
                }
            }
            offline_since = None;
            hotspot_since = None;
            continue;
        }
        if was_maintenance {
            // Wartungsmodus gerade beendet: Hotspot zu, der Pi verbindet sich wieder mit bekannten WLANs
            was_maintenance = false;
            if st.hotspot {
                app.log("Wartungsmodus aus – Einrichtungs-WLAN geht zu");
                hotspot_down().await;
                hotspot_since = None;
                continue;
            }
        }
        if st.hotspot {
            let since = *hotspot_since.get_or_insert_with(Instant::now);
            if !cfg.hotspot || online {
                hotspot_down().await;
                hotspot_since = None;
            } else if since.elapsed() > Duration::from_secs(300)
                && !saved_wifi().await.is_empty()
                && !app.web_active()
            {
                app.log("Einrichtungs-WLAN kurz aus – suche bekannte WLANs");
                hotspot_down().await;
                hotspot_since = None;
                offline_since = Some(Instant::now());
            }
            continue;
        }
        hotspot_since = None;
        if online {
            offline_since = None;
            // Per WLAN verbunden, aber kein Internet: nach der Wartezeit andere gespeicherte WLANs probieren
            if st.ethernet || st.ssid.is_empty() || has_internet().await {
                noinet_since = None;
            } else {
                let t = *noinet_since.get_or_insert_with(Instant::now);
                if t.elapsed() > grace && !app.web_active() {
                    app.log(format!(
                        "„{}“ hat kein Internet – probiere andere gespeicherte WLANs",
                        st.ssid
                    ));
                    match try_other_saved(&st.ssid).await {
                        Some(n) => app.log(format!("Jetzt mit „{n}“ verbunden")),
                        None => app.log("Kein gespeichertes WLAN mit Internet gefunden"),
                    }
                    noinet_since = Some(Instant::now());
                }
            }
            continue;
        }
        noinet_since = None;
        let since = *offline_since.get_or_insert_with(Instant::now);
        if cfg.hotspot && since.elapsed() > grace {
            app.log(format!(
                "Kein Netz – öffne Einrichtungs-WLAN „{}“ (Website: http://10.42.0.1:8080)",
                cfg.hotspot_ssid
            ));
            if let Err(e) = hotspot_up(&cfg.hotspot_ssid, &cfg.hotspot_password).await {
                app.log(format!("Einrichtungs-WLAN geht nicht: {e}"));
            }
            offline_since = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terse_split_handles_escapes() {
        assert_eq!(
            split_terse(r"*:Mein\:WLAN:72:WPA2"),
            vec!["*", "Mein:WLAN", "72", "WPA2"]
        );
        assert_eq!(split_terse("a::b"), vec!["a", "", "b"]);
    }

    #[test]
    fn networks_dedup_and_sort() {
        let list =
            " :Nachbar:40:WPA2\n*:Zuhause:70:WPA2\n :Zuhause:80:WPA2\n ::30:WPA2\n :Offen:90:";
        let n = parse_networks(list, &["Nachbar".to_string()]);
        assert_eq!(
            n.iter().map(|x| x.ssid.as_str()).collect::<Vec<_>>(),
            vec!["Zuhause", "Offen", "Nachbar"]
        );
        assert!(n[0].in_use);
        assert!(n.iter().all(|x| x.in_range));
        assert_eq!(n[0].signal, 80);
        assert!(n[2].saved);
        assert_eq!(n[1].security, "");
    }
}
