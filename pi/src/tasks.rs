//! Aufgaben-Seite: was heute in IDA Tasks dran ist, über den Server geholt. Abhaken und Neues anlegen geht direkt.
//! Abgehakte bleiben kurz ausgegraut stehen (nochmal tippen = zurückholen), danach verschwinden sie.
//! Hier wird nur gerechnet (Liste, eigene Häkchen gegen ältere Antworten, wann neu fragen).

use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// So alt darf die Liste werden, solange die Seite zu sehen ist
const FRESH: Duration = Duration::from_secs(30);
/// Ohne Antwort frühestens nach dieser Zeit noch einmal
const RETRY: Duration = Duration::from_secs(10);
/// So lange bleibt eine abgehakte Aufgabe ausgegraut stehen
const KEEP: Duration = Duration::from_secs(12);
/// Eigene Häkchen gelten so lange vor dem, was der Server meldet (eine ältere Antwort holt sie sonst zurück)
const HOLD: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Task {
    pub id: String,
    pub title: String,
    /// 0 = keine, 3 = hoch
    pub priority: i64,
    /// Frist (YYYY-MM-DD) oder leer
    pub due: String,
    pub overdue: bool,
    pub done: bool,
}

impl Task {
    /// Zweite Zeile: Frist, Priorität
    pub fn sub(&self) -> String {
        let mut v = Vec::new();
        if self.overdue {
            v.push("überfällig".to_string());
        } else if let Some((_, m, d)) = parse(&self.due) {
            v.push(format!("bis {d}.{m}."));
        }
        if self.priority >= 3 {
            v.push("wichtig".into());
        }
        v.join(" · ")
    }
}

fn parse(s: &str) -> Option<(i64, u32, u32)> {
    let mut p = s.get(..10)?.split('-').map(|x| x.parse::<i64>().ok());
    Some((p.next()??, p.next()?? as u32, p.next()?? as u32))
}

/// Eigenes Häkchen: Aufgabe (Kopie), abgehakt oder zurückgeholt, wann
#[derive(Clone, Debug)]
struct Mark {
    task: Task,
    done: bool,
    at: Instant,
    /// Zeile beim Antippen: dort bleibt sie stehen (sonst rutscht beim zweiten Tippen eine andere drunter)
    row: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Tasks {
    /// Wie der Server sie zuletzt gemeldet hat
    items: Vec<Task>,
    marks: Vec<Mark>,
    pub error: String,
    pub loaded: bool,
    asked: Option<Instant>,
    answered: Option<Instant>,
}

impl Tasks {
    /// Anfrage an den Server, wenn die Liste alt ist (nur fragen, solange die Seite zu sehen ist)
    pub fn request(&mut self, now: Instant) -> Option<Value> {
        if self.answered.is_some_and(|t| now.saturating_duration_since(t) < FRESH) {
            return None;
        }
        if self.asked.is_some_and(|t| now.saturating_duration_since(t) < RETRY) {
            return None;
        }
        self.asked = Some(now);
        Some(json!({"type": "tasks", "action": "list"}))
    }

    /// Beim nächsten Mal sofort neu fragen (z. B. nach einem Gespräch mit IDA)
    pub fn stale(&mut self) {
        self.answered = None;
        self.asked = None;
    }

    /// Antwort des Servers (`tasks`); bei Fehlern bleibt die alte Liste stehen
    pub fn apply(&mut self, v: &Value, now: Instant) {
        self.answered = Some(now);
        self.error = v["error"].as_str().unwrap_or("").to_string();
        if !self.error.is_empty() {
            return;
        }
        let s = |t: &Value, k: &str| t[k].as_str().unwrap_or("").to_string();
        self.items = v["tasks"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|t| t["id"].is_string())
                    .map(|t| Task { id: s(t, "id"), title: s(t, "title"), priority: t["priority"].as_i64().unwrap_or(0), due: s(t, "due"), overdue: t["overdue"] == true, done: t["done"] == true })
                    .collect()
            })
            .unwrap_or_default();
        self.loaded = true;
    }

    /// Was die Seite zeigt: Liste vom Server, darüber die eigenen Häkchen
    pub fn view(&self, now: Instant) -> Vec<Task> {
        let mut out: Vec<Task> = self.items.iter().filter(|t| !t.done).cloned().collect();
        for m in &self.marks {
            let age = now.saturating_duration_since(m.at);
            if age >= HOLD {
                continue;
            }
            let pos = out.iter().position(|t| t.id == m.task.id);
            match (m.done, pos) {
                (true, Some(i)) if age >= KEEP => {
                    out.remove(i);
                }
                (true, Some(i)) => out[i].done = true,
                (true, None) if age < KEEP => out.insert(m.row.min(out.len()), Task { done: true, ..m.task.clone() }),
                (false, None) => out.insert(m.row.min(out.len()), Task { done: false, ..m.task.clone() }),
                (false, Some(i)) => out[i].done = false,
                _ => {}
            }
        }
        out
    }

    /// Antippen einer Zeile (wie in `view`): abhaken oder zurückholen. → Befehl an den Server
    pub fn tap(&mut self, i: usize, now: Instant) -> Option<Value> {
        let t = self.view(now).into_iter().nth(i)?;
        let done = !t.done;
        self.marks.retain(|m| m.task.id != t.id && now.saturating_duration_since(m.at) < HOLD);
        self.marks.push(Mark { task: t.clone(), done, at: now, row: i });
        Some(json!({"type": "tasks", "action": if done { "done" } else { "undo" }, "id": t.id}))
    }

    /// Neue Aufgabe (getippt) → Befehl an den Server; leer = nichts
    pub fn add(&mut self, title: &str) -> Option<Value> {
        let t = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() {
            return None;
        }
        Some(json!({"type": "tasks", "action": "add", "q": t}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(ids: &[&str]) -> Value {
        json!({"tasks": ids.iter().map(|i| json!({"id": i, "title": format!("T{i}"), "priority": 0})).collect::<Vec<_>>(), "error": ""})
    }

    #[test]
    fn fragen_und_antwort() {
        let now = Instant::now();
        let mut t = Tasks::default();
        assert_eq!(t.request(now).unwrap()["action"], "list");
        assert!(t.request(now).is_none(), "nicht ständig fragen");
        assert!(t.request(now + RETRY).is_some(), "ohne Antwort nach RETRY nochmal");
        t.apply(&list(&["a", "b"]), now);
        assert!(t.loaded && t.view(now).len() == 2);
        assert!(t.request(now + RETRY).is_none(), "frisch genug");
        t.stale();
        assert!(t.request(now).is_some(), "nach einem Gespräch sofort");
        t.apply(&json!({"tasks": [], "error": "weg"}), now);
        assert_eq!((t.view(now).len(), t.error.as_str()), (2, "weg"), "Fehler: alte Liste bleibt");
    }

    #[test]
    fn abhaken_gegen_alte_antwort() {
        let now = Instant::now();
        let mut t = Tasks::default();
        t.apply(&list(&["a", "b"]), now);
        let q = t.tap(0, now).unwrap();
        assert_eq!((q["action"].as_str(), q["id"].as_str()), (Some("done"), Some("a")));
        assert!(t.view(now)[0].done, "sofort abgehakt");
        // eine ältere Antwort (vor dem Abhaken losgeschickt) kommt noch mit „a“ offen
        t.apply(&list(&["a", "b"]), now + Duration::from_secs(1));
        assert!(t.view(now + Duration::from_secs(1))[0].done, "eigenes Häkchen zählt");
        // Antwort auf das Abhaken: „a“ ist weg, bleibt aber kurz ausgegraut stehen
        t.apply(&list(&["b"]), now + Duration::from_secs(2));
        let v = t.view(now + Duration::from_secs(2));
        assert_eq!(v.iter().map(|x| (x.id.as_str(), x.done)).collect::<Vec<_>>(), [("a", true), ("b", false)], "bleibt an ihrer Stelle");
        // nochmal tippen (gleiche Zeile) holt sie zurück
        let q = t.tap(0, now + Duration::from_secs(3)).unwrap();
        assert_eq!(q["action"], "undo");
        assert!(t.view(now + Duration::from_secs(3)).iter().any(|x| x.id == "a" && !x.done));
        // abhaken und warten: verschwindet
        t.apply(&list(&["a", "b"]), now + Duration::from_secs(4));
        t.tap(0, now + Duration::from_secs(4));
        t.apply(&list(&["b"]), now + Duration::from_secs(5));
        assert_eq!(t.view(now + Duration::from_secs(4) + KEEP).len(), 1);
        assert!(t.tap(9, now).is_none());
    }

    #[test]
    fn neu_und_text() {
        let mut t = Tasks::default();
        assert_eq!(t.add("  Milch   kaufen ").unwrap()["q"], "Milch kaufen");
        assert!(t.add("   ").is_none());
        let x = Task { due: "2026-12-11".into(), priority: 3, ..Task::default() };
        assert_eq!(x.sub(), "bis 11.12. · wichtig");
        assert_eq!(Task { overdue: true, due: "2026-12-01".into(), ..Task::default() }.sub(), "überfällig");
    }
}
