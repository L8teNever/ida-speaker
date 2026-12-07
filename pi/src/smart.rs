//! Smart Home auf der Station: Geräteliste (vom Server aus Home Assistant) und die Favoriten.
//! Die Favoriten gehören nur zu diesem Gerät und liegen in einer Datei auf dem Pi.

use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// So oft wird neu gefragt, solange die Geräte zu sehen sind
const FRESH: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub state: String,
    /// Rollladen-Stellung oder Helligkeit; None = nur an/aus
    pub percent: Option<i64>,
}

impl Device {
    /// Hat eine Prozent-Einstellung (langes Drücken)
    pub fn dimmable(&self) -> bool {
        self.id.starts_with("cover.") || (self.id.starts_with("light.") && (self.percent.is_some() || self.state == "off"))
    }

    pub fn is_on(&self) -> bool {
        matches!(self.state.as_str(), "on" | "open" | "opening")
    }

    pub fn label(&self) -> String {
        let s = match self.state.as_str() {
            "on" => "An",
            "off" => "Aus",
            "open" => "Offen",
            "closed" => "Zu",
            "opening" => "Öffnet …",
            "closing" => "Schließt …",
            "" => "–",
            _ => "Nicht erreichbar",
        };
        match self.percent {
            Some(p) if self.is_on() => format!("{s} · {p} %"),
            _ => s.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fav {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct Smart {
    pub devices: Vec<Device>,
    pub favorites: Vec<Fav>,
    pub error: String,
    pub loaded: bool,
    asked: Option<Instant>,
}

impl Smart {
    pub fn request(&mut self, now: Instant) -> Option<Value> {
        if self.asked.is_some_and(|t| now.saturating_duration_since(t) < FRESH) {
            return None;
        }
        self.asked = Some(now);
        Some(json!({"type": "home", "action": "list"}))
    }

    /// Antwort des Servers (`home`); bei Fehlern bleibt die alte Liste stehen
    pub fn apply(&mut self, v: &Value) {
        self.error = v["error"].as_str().unwrap_or("").to_string();
        if !self.error.is_empty() {
            return;
        }
        let s = |d: &Value, k: &str| d[k].as_str().unwrap_or("").to_string();
        self.devices = v["devices"]
            .as_array()
            .map(|a| a.iter().map(|d| Device { id: s(d, "id"), name: s(d, "name"), state: s(d, "state"), percent: d["percent"].as_i64() }).collect())
            .unwrap_or_default();
        self.loaded = true;
    }

    /// Gerät zu einem Favoriten (noch nicht geladen: nur Name, Zustand leer)
    pub fn device(&self, id: &str) -> Device {
        self.devices.iter().find(|d| d.id == id).cloned().unwrap_or_else(|| {
            let name = self.favorites.iter().find(|f| f.id == id).map(|f| f.name.clone()).unwrap_or_else(|| id.into());
            Device { id: id.into(), name, ..Default::default() }
        })
    }

    pub fn is_fav(&self, id: &str) -> bool {
        self.favorites.iter().any(|f| f.id == id)
    }

    pub fn toggle_fav(&mut self, id: &str) {
        if self.is_fav(id) {
            self.favorites.retain(|f| f.id != id);
        } else {
            let name = self.device(id).name;
            self.favorites.push(Fav { id: id.into(), name });
        }
    }

    /// Favorit um eine Stelle verschieben (-1 nach vorne, 1 nach hinten)
    pub fn move_fav(&mut self, i: usize, dir: i32) {
        let j = i as i64 + dir as i64;
        if i < self.favorites.len() && j >= 0 && (j as usize) < self.favorites.len() {
            self.favorites.swap(i, j as usize);
        }
    }

    pub fn remove_fav(&mut self, i: usize) {
        if i < self.favorites.len() {
            self.favorites.remove(i);
        }
    }

    pub fn favorites_json(&self) -> String {
        Value::Array(self.favorites.iter().map(|f| json!({"id": f.id, "name": f.name})).collect()).to_string()
    }

    pub fn load_favorites(&mut self, text: &str) {
        if let Ok(Value::Array(a)) = serde_json::from_str(text) {
            self.favorites = a.iter().filter_map(|f| Some(Fav { id: f["id"].as_str()?.into(), name: f["name"].as_str()?.into() })).collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favoriten_ordnen_und_speichern() {
        let mut s = Smart::default();
        s.apply(&json!({"devices": [{"id": "light.a", "name": "A", "state": "on", "percent": 50}, {"id": "cover.b", "name": "B", "state": "closed"}, {"id": "switch.c", "name": "C", "state": "off"}], "error": ""}));
        assert_eq!(s.devices[0].label(), "An · 50 %");
        assert!(s.devices[0].dimmable() && s.devices[1].dimmable() && !s.devices[2].dimmable());
        for id in ["light.a", "cover.b", "switch.c"] {
            s.toggle_fav(id);
        }
        s.move_fav(2, -1);
        s.move_fav(0, -1);
        assert_eq!(s.favorites.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["A", "C", "B"]);
        s.remove_fav(0);
        s.toggle_fav("cover.b");
        let mut t = Smart::default();
        t.load_favorites(&s.favorites_json());
        assert_eq!(t.favorites, vec![Fav { id: "switch.c".into(), name: "C".into() }]);
        assert_eq!(t.device("switch.c").label(), "–", "vor dem Laden");
        t.load_favorites("kaputt");
        assert_eq!(t.favorites.len(), 1);
    }

    #[test]
    fn fragen_und_fehler() {
        let now = Instant::now();
        let mut s = Smart::default();
        assert!(s.request(now).is_some());
        assert!(s.request(now).is_none());
        assert!(s.request(now + FRESH).is_some());
        s.apply(&json!({"devices": [{"id": "light.a", "name": "A", "state": "on"}], "error": ""}));
        s.apply(&json!({"devices": [], "error": "weg"}));
        assert_eq!((s.devices.len(), s.error.as_str()), (1, "weg"));
    }
}
