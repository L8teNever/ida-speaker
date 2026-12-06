//! Einstellungen: global (IDA, Gesprächsdauer) und pro Raum. Liegen als JSON im Datenordner.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Ida {
    /// Adresse des IDA-Voice-Dienstes, z. B. `http://192.168.178.3:8086`.
    pub url: String,
    /// Schlüssel, den alle Räume verwenden (pro Raum überschreibbar).
    pub device_key: String,
    pub access_client_id: String,
    pub access_client_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub ida: Ida,
    /// Anweisungen an Stella für alle Räume (zusätzlich zum Raum-Text).
    pub prompt: String,
    /// Licht & Co. ohne Nachfrage schalten.
    pub smart_home: bool,
    /// Gespräch endet nach so vielen Sekunden ohne Sprache.
    pub silence_end_s: u32,
    /// Spätestens nach so vielen Minuten wird aufgelegt.
    pub max_minutes: u32,
    /// Pegel (RMS, 0–32767), ab dem das Mikrofon als „jemand spricht“ gilt.
    pub speech_rms: u32,
    /// Signaltöne (Zuhören, Ende, Fehler).
    pub tones: bool,
    /// Empfindlichkeit des Wake-Words am Board: 0 = Standard des Modells, 1–10 = immer empfindlicher (hört auch von weiter weg,
    /// löst aber leichter aus Versehen aus).
    pub wake_level: u32,
    /// Nachtmodus: LED-Ring zwischen `night_from` und `night_to` (volle Stunde, Europe/Berlin) auf `night_level` Prozent dimmen.
    pub night_led: bool,
    pub night_from: u32,
    pub night_to: u32,
    pub night_level: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ida: Ida::default(),
            prompt: String::new(),
            smart_home: false,
            silence_end_s: 10,
            max_minutes: 15,
            speech_rms: 600,
            tones: true,
            wake_level: 0,
            night_led: true,
            night_from: 22,
            night_to: 7,
            night_level: 10,
        }
    }
}

impl Settings {
    /// Lädt `settings.json`; leere IDA-Felder füllen sich aus der Umgebung (praktisch für docker-compose).
    pub fn load(dir: &Path) -> Self {
        let mut s: Settings = read_json(&dir.join("settings.json")).unwrap_or_default();
        let env = |k: &str| std::env::var(k).unwrap_or_default().trim().to_string();
        let fill = |field: &mut String, key: &str| {
            if field.is_empty() {
                *field = env(key);
            }
        };
        fill(&mut s.ida.url, "IDA_URL");
        fill(&mut s.ida.device_key, "IDA_DEVICE_KEY");
        fill(&mut s.ida.access_client_id, "IDA_ACCESS_CLIENT_ID");
        fill(&mut s.ida.access_client_secret, "IDA_ACCESS_CLIENT_SECRET");
        s.clean();
        s
    }

    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        write_json(&dir.join("settings.json"), self)
    }

    /// Werte in sinnvolle Grenzen bringen.
    pub fn clean(&mut self) {
        self.ida.url = self.ida.url.trim().trim_end_matches('/').to_string();
        self.ida.device_key = self.ida.device_key.trim().to_string();
        self.ida.access_client_id = self.ida.access_client_id.trim().to_string();
        self.ida.access_client_secret = self.ida.access_client_secret.trim().to_string();
        self.prompt = self.prompt.chars().take(4000).collect();
        self.silence_end_s = self.silence_end_s.clamp(3, 120);
        self.max_minutes = self.max_minutes.clamp(1, 120);
        self.speech_rms = self.speech_rms.clamp(50, 20000);
        self.wake_level = self.wake_level.min(10);
        self.night_from = self.night_from.min(23);
        self.night_to = self.night_to.min(23);
        self.night_level = self.night_level.clamp(1, 100);
    }
}

/// Ein Raum = ein Board.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RoomCfg {
    /// Kennung des Boards (MAC-Adresse o. Ä., bereinigt).
    pub id: String,
    /// Anzeigename, z. B. „Küche“.
    pub name: String,
    /// Gerätename bei IDA (Kleinbuchstaben); muss dort in `VOICE_DEVICES` stehen.
    pub device_name: String,
    /// Eigener Schlüssel nur für diesen Raum (leer = der allgemeine).
    pub device_key: String,
    /// Anweisungen an Stella nur für diesen Raum, z. B. „Licht heißt light.kueche.“
    pub prompt: String,
    /// Lautstärke am Board in Prozent.
    pub volume: u32,
    /// Wo der Lautsprecher steht (Breite/Länge); beide 0 = unbekannt. Nur damit meldet sich IDA hier von sich aus,
    /// und nur, wenn das Handy des Nutzers im Umkreis `radius_m` ist.
    pub lat: f64,
    pub lon: f64,
    pub radius_m: u32,
}

impl Default for RoomCfg {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            device_name: String::new(),
            device_key: String::new(),
            prompt: String::new(),
            volume: 70,
            lat: 0.0,
            lon: 0.0,
            radius_m: 150,
        }
    }
}

impl RoomCfg {
    pub fn new(id: &str, name: &str) -> Self {
        let name = if name.trim().is_empty() {
            id
        } else {
            name.trim()
        };
        Self {
            id: id.into(),
            name: name.chars().take(40).collect(),
            device_name: slug(name),
            ..Self::default()
        }
    }

    pub fn clean(&mut self) {
        self.name = self.name.trim().chars().take(40).collect();
        if self.name.is_empty() {
            self.name = self.id.clone();
        }
        self.device_name = slug(&self.device_name);
        if self.device_name.is_empty() {
            self.device_name = slug(&self.name);
        }
        self.device_key = self.device_key.trim().to_string();
        self.prompt = self.prompt.chars().take(4000).collect();
        self.volume = self.volume.min(100);
        if !(self.lat.is_finite()
            && self.lon.is_finite()
            && self.lat.abs() <= 90.0
            && self.lon.abs() <= 180.0)
        {
            self.lat = 0.0;
            self.lon = 0.0;
        }
        self.radius_m = self.radius_m.clamp(20, 5000);
    }
}

/// Kennung bereinigen: Kleinbuchstaben, Ziffern, `-` und `_`; `:` und Leerzeichen werden zu `-`.
pub fn clean_id(raw: &str) -> String {
    let s: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '-' | '_' => c,
            _ => '-',
        })
        .collect();
    s.trim_matches('-').chars().take(40).collect()
}

/// Gerätename für IDA: Kleinbuchstaben ohne Umlaute und Sonderzeichen.
pub fn slug(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.trim().to_lowercase().chars() {
        match c {
            'a'..='z' | '0'..='9' => out.push(c),
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            _ if !out.ends_with('-') && !out.is_empty() => out.push('-'),
            _ => {}
        }
    }
    out.trim_end_matches('-').chars().take(40).collect()
}

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Schreibt erst in eine Nebendatei, damit nie eine halbe Datei liegen bleibt.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_und_namen() {
        assert_eq!(clean_id(" AA:BB:cc:01 "), "aa-bb-cc-01");
        assert_eq!(slug("Küche Süd"), "kueche-sued");
        assert_eq!(slug("  "), "");
        let r = RoomCfg::new("aa-bb", "Wohn zimmer!");
        assert_eq!(r.device_name, "wohn-zimmer");
        assert_eq!(RoomCfg::new("aa-bb", "").name, "aa-bb");
    }

    #[test]
    fn grenzen() {
        let mut s = Settings {
            silence_end_s: 0,
            max_minutes: 9999,
            ..Settings::default()
        };
        s.ida.url = " http://x:1/ ".into();
        s.clean();
        assert_eq!((s.silence_end_s, s.max_minutes), (3, 120));
        assert_eq!(s.ida.url, "http://x:1");
    }
}
