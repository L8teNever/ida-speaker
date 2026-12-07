//! Antwort-Karte: legt sich über die Seiten, solange man mit IDA redet, und zeigt Frage und Antwort
//! (`talk` vom Server) oder eine Karte mit großem Wert bzw. Liste (`card`, IDAs Werkzeug `karte_zeigen`).
//! Hier wird nur der Zustand gehalten; gezeichnet wird in screen.rs (`set_card`).

use serde_json::Value;
use std::time::{Duration, Instant};

/// So lange bleibt die Karte nach dem Gespräch stehen: mit großer Karte, mit Antwort, nur mit der Frage (Befehl)
const KEEP_CARD: Duration = Duration::from_secs(45);
const KEEP_ANSWER: Duration = Duration::from_secs(30);
const KEEP_HEARD: Duration = Duration::from_secs(4);
/// Ohne jede Nachricht verschwindet sie auf jeden Fall (Verbindung mitten im Gespräch weg)
const STALE: Duration = Duration::from_secs(4 * 60);

#[derive(Clone, Debug, Default)]
pub struct Card {
    pub heard: String,
    pub answer: String,
    pub waiting: bool,
    pub title: String,
    pub big: String,
    pub lines: Vec<String>,
    pub(crate) turn: u64,
    pub(crate) updated: Option<Instant>,
    pub(crate) ended: Option<Instant>,
    /// weggetippt (gilt bis zur nächsten Frage)
    pub(crate) hidden: bool,
}

impl Card {
    pub fn rich(&self) -> bool {
        !self.title.is_empty() || !self.big.is_empty() || !self.lines.is_empty()
    }

    pub fn apply(&mut self, v: &Value, now: Instant) {
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        if v["type"] == "card" {
            self.title = s("title");
            self.big = s("big");
            self.lines = v["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect();
            self.hidden = false;
        } else if v["start"] == true {
            *self = Card::default();
        } else if v["end"] == true {
            if self.updated.is_some() {
                self.ended = Some(now);
            }
            return;
        } else {
            let turn = v["turn"].as_u64().unwrap_or(0);
            if turn != self.turn {
                *self = Card { turn, ..Card::default() };
            }
            self.heard = s("heard");
            self.answer = s("answer");
            self.waiting = v["waiting"] == true;
        }
        self.updated = Some(now);
        self.ended = None;
    }

    /// Antippen (oder eine Seite, die IDA zeigen will): weg damit
    pub fn dismiss(&mut self) {
        self.hidden = true;
    }

    pub fn visible(&self, now: Instant) -> bool {
        if self.hidden || (self.heard.is_empty() && self.answer.is_empty() && !self.rich()) {
            return false;
        }
        match (self.ended, self.updated) {
            (Some(end), _) => {
                let keep = if self.rich() { KEEP_CARD } else if !self.answer.is_empty() { KEEP_ANSWER } else { KEEP_HEARD };
                now.saturating_duration_since(end) < keep
            }
            (None, Some(at)) => now.saturating_duration_since(at) < STALE,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn karte_kommt_und_geht() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut c = Card::default();
        c.apply(&json!({"type": "talk", "start": true}), at(0));
        c.apply(&json!({"type": "talk", "end": true}), at(0));
        assert!(!c.visible(at(0)), "ohne Inhalt keine Karte");
        c.apply(&json!({"type": "talk", "turn": 0, "heard": "Licht an", "answer": ""}), at(1));
        assert!(c.visible(at(2)));
        c.apply(&json!({"type": "talk", "end": true}), at(2));
        assert!(c.visible(at(5)) && !c.visible(at(7)), "nur ein Befehl: kurz");
        c.apply(&json!({"type": "talk", "turn": 1, "heard": "7 mal 8?", "answer": "56"}), at(10));
        c.apply(&json!({"type": "card", "title": "7 × 8", "big": "56", "lines": []}), at(10));
        c.apply(&json!({"type": "talk", "turn": 1, "heard": "7 mal 8?", "answer": "Das sind 56."}), at(11));
        assert!(c.rich(), "gleicher Zug: Karte bleibt");
        c.apply(&json!({"type": "talk", "end": true}), at(12));
        assert!(c.visible(at(50)) && !c.visible(at(60)));
        c.dismiss();
        assert!(!c.visible(at(13)), "weggetippt");
        c.apply(&json!({"type": "talk", "turn": 2, "heard": "Und morgen?", "answer": ""}), at(14));
        assert!(c.visible(at(14)) && !c.rich(), "neue Frage: alte Karte weg");
        assert!(!c.visible(at(14 + 300)), "hängt nie ewig");
    }
}
