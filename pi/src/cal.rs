//! Kalender-Seite: eine Woche (Montag bis Sonntag) aus dem IDA-Kalender, über den Server geholt.
//! Hier wird nur gerechnet (Datum, welche Termine an welchem Tag, wann neu fragen).

use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// So alt darf die Liste werden, bevor neu gefragt wird
const FRESH: Duration = Duration::from_secs(300);
/// Ohne Antwort frühestens nach dieser Zeit noch einmal
const RETRY: Duration = Duration::from_secs(15);

pub const WEEKDAYS: [&str; 7] = ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "März", "Apr", "Mai", "Juni", "Juli", "Aug", "Sep", "Okt", "Nov", "Dez"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub title: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub location: String,
}

#[derive(Clone, Debug, Default)]
pub struct Cal {
    /// 0 = diese Woche, 1 = nächste, -1 = letzte
    pub week: i32,
    pub events: Vec<Event>,
    pub error: String,
    pub loaded: bool,
    /// Montag der Woche, zu der `events` gehört bzw. nach der gefragt wurde
    from: String,
    asked: Option<Instant>,
    answered: Option<Instant>,
}

/// Tage seit 1.1.1970 (Gregorianisch)
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub fn iso(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// „7. Dez“
pub fn short(day: i64) -> String {
    let (_, m, d) = civil_from_days(day);
    format!("{d}. {}", MONTHS[m as usize - 1])
}

/// Montag der gewählten Woche (1.1.1970 war ein Donnerstag)
pub fn monday(today: i64, week: i32) -> i64 {
    today - (today + 3).rem_euclid(7) + 7 * week as i64
}

fn date_of(s: &str) -> &str {
    s.get(..10).unwrap_or(s)
}

fn hhmm(s: &str) -> &str {
    s.get(11..16).unwrap_or("")
}

/// Findet der Termin an diesem Tag statt? Ganztägige enden am Folgetag (ausschließlich).
pub fn on_day(e: &Event, day: &str) -> bool {
    let (a, b) = (date_of(&e.start), date_of(&e.end));
    if day < a {
        return false;
    }
    if day == a {
        return true;
    }
    if e.all_day || hhmm(&e.end) == "00:00" { day < b } else { day <= b }
}

/// Termine eines Tages: ganztägige zuerst, dann nach Beginn
pub fn day_events<'a>(events: &'a [Event], day: &str) -> Vec<&'a Event> {
    let mut v: Vec<&Event> = events.iter().filter(|e| on_day(e, day)).collect();
    v.sort_by(|a, b| (!a.all_day, &a.start).cmp(&(!b.all_day, &b.start)));
    v
}

/// „09:55–11:25“ bzw. „ganztägig“
pub fn time_label(e: &Event) -> String {
    if e.all_day { "ganztägig".into() } else { format!("{}–{}", hhmm(&e.start), hhmm(&e.end)) }
}

/// Schulstunden in der Übersicht nur mit dem Kürzel: „Schule: AT (Angewandte Technik)“ → „AT“
fn brief(title: &str) -> &str {
    match title.strip_prefix("Schule: ") {
        Some(t) => t.split_once(" (").map_or(t, |(short, _)| short),
        None => title,
    }
}

/// Eine Zeile der Wochenübersicht: alle Termine des Tages hintereinander
pub fn summary(events: &[Event], day: &str) -> String {
    day_events(events, day)
        .iter()
        .map(|e| if e.all_day { brief(&e.title).to_string() } else { format!("{} {}", hhmm(&e.start), brief(&e.title)) })
        .collect::<Vec<_>>()
        .join("  ·  ")
}

impl Cal {
    /// Anfrage an den Server, wenn die Woche neu ist oder die Liste alt
    pub fn request(&mut self, today: i64, now: Instant) -> Option<Value> {
        let mon = monday(today, self.week);
        let from = iso(mon);
        if from != self.from {
            self.from = from.clone();
            self.events.clear();
            self.error.clear();
            self.loaded = false;
            self.asked = None;
            self.answered = None;
        }
        if self.answered.is_some_and(|t| now.saturating_duration_since(t) < FRESH) {
            return None;
        }
        if self.asked.is_some_and(|t| now.saturating_duration_since(t) < RETRY) {
            return None;
        }
        self.asked = Some(now);
        Some(json!({"type": "calendar", "action": "range", "from": from, "to": iso(mon + 6)}))
    }

    /// Antwort des Servers (`calendar`)
    pub fn apply(&mut self, v: &Value, now: Instant) {
        if v["from"].as_str() != Some(self.from.as_str()) {
            return; // inzwischen eine andere Woche
        }
        self.error = v["error"].as_str().unwrap_or("").to_string();
        if !self.error.is_empty() {
            return;
        }
        let s = |e: &Value, k: &str| e[k].as_str().unwrap_or("").to_string();
        self.events = v["events"]
            .as_array()
            .map(|a| a.iter().map(|e| Event { title: s(e, "title"), start: s(e, "start"), end: s(e, "end"), all_day: e["all_day"] == true, location: s(e, "location") }).collect())
            .unwrap_or_default();
        self.loaded = true;
        self.answered = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datum_rechnen() {
        let d = days_from_civil(2026, 12, 7);
        assert_eq!(iso(d), "2026-12-07");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(monday(d, 0), d, "der 7.12.2026 ist ein Montag");
        assert_eq!(monday(d + 6, 0), d);
        assert_eq!(iso(monday(d, 4)), "2027-01-04");
        assert_eq!(short(d), "7. Dez");
    }

    #[test]
    fn termine_je_tag() {
        let e = |t: &str, a: &str, b: &str, all: bool| Event { title: t.into(), start: a.into(), end: b.into(), all_day: all, location: String::new() };
        let ev = vec![
            e("AT", "2026-12-07T09:55:00+01:00", "2026-12-07T11:25:00+01:00", false),
            e("Ferien", "2026-12-07", "2026-12-09", true),
        ];
        assert_eq!(summary(&ev, "2026-12-07"), "Ferien  ·  09:55 AT");
        assert_eq!(summary(&ev, "2026-12-08"), "Ferien");
        assert_eq!(summary(&ev, "2026-12-09"), "", "Ende ausschließlich");
        assert_eq!(time_label(&ev[0]), "09:55–11:25");
        assert_eq!(brief("Schule: AT (Angewandte Technik)"), "AT");
        assert_eq!(brief("Essen (Ludwigsburg)"), "Essen (Ludwigsburg)");
    }

    #[test]
    fn fragen_und_antwort() {
        let now = Instant::now();
        let today = days_from_civil(2026, 12, 9);
        let mut c = Cal::default();
        let q = c.request(today, now).unwrap();
        assert_eq!((q["from"].as_str(), q["to"].as_str()), (Some("2026-12-07"), Some("2026-12-13")));
        assert!(c.request(today, now).is_none(), "nicht ständig fragen");
        c.apply(&json!({"from": "2026-11-30", "events": [], "error": ""}), now);
        assert!(!c.loaded, "fremde Woche zählt nicht");
        c.apply(&json!({"from": "2026-12-07", "events": [{"title": "A", "start": "2026-12-07", "end": "2026-12-08", "all_day": true}], "error": ""}), now);
        assert!(c.loaded && c.events.len() == 1);
        assert!(c.request(today, now + RETRY * 2).is_none(), "frisch genug");
        assert!(c.request(today, now + FRESH + RETRY).is_some());
        c.week = 1;
        assert_eq!(c.request(today, now).unwrap()["from"], "2026-12-14");
        assert!(c.events.is_empty());
    }
}
