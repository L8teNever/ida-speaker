//! Wetter für die Uhr-mit-Wetter-Seite und die Wetter-Seite. Die Werte holt der Server (Wohnort aus Home Assistant).

use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// So alt darf das Wetter werden
const FRESH: Duration = Duration::from_secs(600);
/// Ohne Antwort oder nach einem Fehler frühestens dann noch einmal
const RETRY: Duration = Duration::from_secs(30);

/// Welches Bildchen
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Icon {
    Sun,
    Moon,
    Partly,
    #[default]
    Cloud,
    Fog,
    Rain,
    Snow,
    Storm,
}

/// Wettercode (WMO) → Bildchen und Wort
pub fn describe(code: i64, day: bool) -> (Icon, &'static str) {
    match code {
        0 => (if day { Icon::Sun } else { Icon::Moon }, if day { "Sonnig" } else { "Klar" }),
        1 | 2 => (if day { Icon::Partly } else { Icon::Moon }, "Leicht bewölkt"),
        3 => (Icon::Cloud, "Bewölkt"),
        45 | 48 => (Icon::Fog, "Nebel"),
        51..=57 => (Icon::Rain, "Nieselregen"),
        61..=67 => (Icon::Rain, "Regen"),
        71..=77 => (Icon::Snow, "Schnee"),
        80..=82 => (Icon::Rain, "Regenschauer"),
        85 | 86 => (Icon::Snow, "Schneeschauer"),
        95..=99 => (Icon::Storm, "Gewitter"),
        _ => (Icon::Cloud, "–"),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slot {
    /// Stunde („14“) oder Datum („2026-12-08“)
    pub when: String,
    pub icon: Icon,
    pub temp: i64,
    /// Tiefstwert (nur bei Tagen)
    pub min: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    pub temp: i64,
    pub feels: i64,
    pub wind: i64,
    pub icon: Icon,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct Weather {
    pub now: Option<Now>,
    pub hours: Vec<Slot>,
    pub days: Vec<Slot>,
    pub error: String,
    asked: Option<Instant>,
    answered: Option<Instant>,
}

impl Weather {
    pub fn request(&mut self, now: Instant) -> Option<Value> {
        let age = |t: Option<Instant>| t.map(|t| now.saturating_duration_since(t));
        if age(self.answered).is_some_and(|a| a < FRESH) || age(self.asked).is_some_and(|a| a < RETRY) {
            return None;
        }
        self.asked = Some(now);
        Some(json!({"type": "weather"}))
    }

    /// Antwort des Servers (`weather`); bei Fehlern bleiben die alten Werte stehen
    pub fn apply(&mut self, v: &Value, now: Instant) {
        self.error = v["error"].as_str().unwrap_or("").to_string();
        if !self.error.is_empty() || !v["now"]["temp"].is_number() {
            return;
        }
        let num = |v: &Value| v.as_f64().map(|f| f.round() as i64).unwrap_or(0);
        let code = |v: &Value| v.as_i64().unwrap_or(-1);
        let n = &v["now"];
        let (icon, text) = describe(code(&n["code"]), n["day"] != false);
        self.now = Some(Now { temp: num(&n["temp"]), feels: num(&n["feels"]), wind: num(&n["wind"]), icon, text: text.into() });
        let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
        self.hours = list("hours").iter().map(|h| Slot { when: h["hour"].as_str().unwrap_or("").into(), icon: describe(code(&h["code"]), h["day"] != false).0, temp: num(&h["temp"]), min: 0 }).collect();
        self.days = list("days").iter().map(|d| Slot { when: d["date"].as_str().unwrap_or("").into(), icon: describe(code(&d["code"]), true).0, temp: num(&d["max"]), min: num(&d["min"]) }).collect();
        self.answered = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragen_und_antwort() {
        let t = Instant::now();
        let mut w = Weather::default();
        assert!(w.request(t).is_some());
        assert!(w.request(t).is_none());
        w.apply(&json!({"error": "weg"}), t);
        assert!(w.now.is_none());
        assert!(w.request(t + RETRY).is_some());
        w.apply(&json!({"error": "", "now": {"temp": 3.6, "feels": -0.4, "code": 61, "wind": 12.2, "day": true}, "hours": [{"hour": "11", "temp": 4.2, "code": 0, "day": false}], "days": [{"date": "2026-12-07", "code": 71, "max": 5, "min": -2}]}), t);
        let n = w.now.clone().unwrap();
        assert_eq!((n.temp, n.feels, n.icon, n.text.as_str()), (4, 0, Icon::Rain, "Regen"));
        assert_eq!(w.hours[0].icon, Icon::Moon, "nachts Mond statt Sonne");
        assert_eq!((w.days[0].icon, w.days[0].min), (Icon::Snow, -2));
        assert!(w.request(t + RETRY * 2).is_none(), "frisch genug");
        assert!(w.request(t + FRESH + RETRY).is_some());
    }
}
