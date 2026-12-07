//! Antwort-Karten der Station: was der Nutzer gesagt hat und was IDA antwortet, laufend ans Display.
//! Die Mitschrift kommt in Stücken von IDA; hier wird daraus je Frage ein Zug (`talk`-Nachricht).

use std::time::{Duration, Instant};

/// Gemini schickt das Ende der Frage manchmal erst, wenn die Antwort schon läuft: so kurz danach ist es kein neuer Zug.
const LATE: Duration = Duration::from_millis(1500);
/// So viel passt höchstens aufs Display (Zeichen, es zählt das Ende)
const MAX: usize = 800;

#[derive(Default)]
pub struct Talk {
    heard: String,
    answer: String,
    /// IDA wurde gefragt und arbeitet noch
    waiting: bool,
    /// zählt die Fragen: ändert er sich, wirft das Display die alte Karte weg
    turn: u32,
    answered_at: Option<Instant>,
    interrupted: bool,
    dirty: bool,
}

fn push(to: &mut String, piece: &str) {
    to.push_str(piece);
    let over = to.chars().count().saturating_sub(MAX);
    if over > 0 {
        *to = to.chars().skip(over).collect();
    }
}

impl Talk {
    pub fn add(&mut self, who: &str, piece: &str, now: Instant) {
        match who {
            "user" => {
                let done = self.interrupted
                    || self
                        .answered_at
                        .is_some_and(|t| now.saturating_duration_since(t) > LATE);
                if done {
                    self.turn += 1;
                    self.heard.clear();
                    self.answer.clear();
                    self.waiting = false;
                    self.answered_at = None;
                }
                self.interrupted = false;
                push(&mut self.heard, piece);
            }
            "stella" => {
                self.waiting = false;
                self.answered_at = Some(now);
                push(&mut self.answer, piece);
            }
            "ida_frage" => {
                self.waiting = true;
                self.answer.clear();
            }
            // Idas lange Antwort nicht zeigen: Stella sagt sie gleich in kurz
            "ida" => {
                self.waiting = false;
                self.answer.clear();
            }
            _ => return,
        }
        self.dirty = true;
    }

    /// Der Nutzer ist Stella ins Wort gefallen: das nächste Gehörte ist eine neue Frage.
    pub fn interrupted(&mut self) {
        self.interrupted = true;
    }

    /// Nachricht fürs Display, wenn sich seit dem letzten Mal etwas geändert hat.
    pub fn take(&mut self) -> Option<serde_json::Value> {
        if !std::mem::take(&mut self.dirty) {
            return None;
        }
        Some(serde_json::json!({
            "type": "talk", "turn": self.turn, "heard": self.heard.trim(),
            "answer": self.answer.trim(), "waiting": self.waiting,
        }))
    }
}

/// Neues Gespräch: die alte Karte verschwindet.
pub fn start() -> serde_json::Value {
    serde_json::json!({ "type": "talk", "start": true })
}

/// Gespräch zu Ende: die Karte bleibt noch kurz stehen.
pub fn end() -> serde_json::Value {
    serde_json::json!({ "type": "talk", "end": true })
}

/// Karte aus IDAs Werkzeug (`karte_zeigen`) weiterreichen, nur mit den bekannten Feldern.
pub fn card(raw: &str) -> Option<serde_json::Value> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let s = |k: &str| {
        v[k].as_str()
            .unwrap_or("")
            .chars()
            .take(120)
            .collect::<String>()
    };
    let lines: Vec<String> = v["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str())
        .take(6)
        .map(|l| l.chars().take(120).collect())
        .collect();
    let (title, big) = (s("title"), s("big"));
    (!title.is_empty() || !big.is_empty() || !lines.is_empty())
        .then(|| serde_json::json!({ "type": "card", "title": title, "big": big, "lines": lines }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zuege() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut t = Talk::default();
        assert!(t.take().is_none());
        t.add("user", "Was ist ", at(0));
        t.add("user", "7 mal 8?", at(100));
        let m = t.take().unwrap();
        assert_eq!(
            (m["heard"].as_str(), m["turn"].as_u64()),
            (Some("Was ist 7 mal 8?"), Some(0))
        );
        assert!(t.take().is_none(), "nichts Neues");
        t.add("stella", "56.", at(500));
        // Nachzügler der Frage: gleicher Zug, Antwort bleibt
        t.add("user", " Bitte.", at(900));
        assert_eq!(t.take().unwrap()["answer"], "56.");
        // spätere Frage: neuer Zug
        t.add("user", "Und 9 mal 9?", at(5000));
        let m = t.take().unwrap();
        assert_eq!(
            (
                m["heard"].as_str(),
                m["answer"].as_str(),
                m["turn"].as_u64()
            ),
            (Some("Und 9 mal 9?"), Some(""), Some(1))
        );
        // ins Wort gefallen: sofort neuer Zug
        t.add("stella", "Das sind", at(5100));
        t.interrupted();
        t.add("user", "Stopp", at(5200));
        assert_eq!(t.take().unwrap()["turn"], 2);
        t.add("ida_frage", "Hausaufgaben?", at(5300));
        assert_eq!(t.take().unwrap()["waiting"], true);
        t.add("ida", "Lange Antwort", at(6000));
        let m = t.take().unwrap();
        assert_eq!(
            (m["answer"].as_str(), m["waiting"].as_bool()),
            (Some(""), Some(false))
        );
    }

    #[test]
    fn karte() {
        let c =
            card(r#"{"type":"card","title":"7 × 8","big":"56","lines":["a",1],"x":2}"#).unwrap();
        assert_eq!(
            c,
            serde_json::json!({"type":"card","title":"7 × 8","big":"56","lines":["a"]})
        );
        assert!(card(r#"{"type":"card"}"#).is_none());
    }
}
