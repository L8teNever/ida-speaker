//! Fotorahmen: Ist er an und das Display eine Weile unberührt, laufen die Fotos vom Server durch (Uhr in der Ecke).
//! Hier wird nur gerechnet: was beim Server holen und wann weiterblättern.

use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// So lange ohne Antippen, bis die Fotos kommen
pub const IDLE: Duration = Duration::from_secs(120);
/// So lange steht ein Foto
const EACH: Duration = Duration::from_secs(15);
/// So oft wird die Liste neu geholt, und so lange wird auf eine Antwort gewartet
const LIST_EVERY: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Photos {
    ids: Vec<String>,
    /// Nummer des nächsten Fotos
    next: usize,
    /// das Foto zum Zeigen (Name, JPEG) und seit wann
    pub current: Option<(String, Arc<Vec<u8>>)>,
    since: Option<Instant>,
    listed: Option<Instant>,
    asked: Option<Instant>,
}

pub fn decode_base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6 | v as u32) & 0xff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

impl Photos {
    /// Solange der Rahmen dran wäre: was jetzt beim Server zu holen ist
    pub fn request(&mut self, now: Instant) -> Option<Value> {
        let old = |t: Option<Instant>, max: Duration| t.is_none_or(|t| now.saturating_duration_since(t) >= max);
        if !old(self.asked, RETRY) {
            return None;
        }
        if old(self.listed, LIST_EVERY) {
            self.asked = Some(now);
            return Some(json!({"type": "photo", "action": "list"}));
        }
        let due = self.current.is_none() || old(self.since, EACH);
        // nur ein Foto und es ist schon da: nichts nachladen
        let same = self.ids.len() == 1 && self.current.as_ref().is_some_and(|c| c.0 == self.ids[0]);
        if !due || self.ids.is_empty() || same {
            return None;
        }
        self.asked = Some(now);
        Some(json!({"type": "photo", "action": "get", "id": self.ids[self.next % self.ids.len()]}))
    }

    /// `photos` (Liste) oder `photo` (Bild) vom Server
    pub fn apply(&mut self, v: &Value, now: Instant) {
        if v["type"] == "photos" {
            self.ids = v["ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            self.listed = Some(now);
            self.asked = None;
            if self.current.as_ref().is_some_and(|c| !self.ids.contains(&c.0)) {
                self.current = None; // gelöscht
            }
            return;
        }
        let id = v["id"].as_str().unwrap_or("");
        let Some(pos) = self.ids.iter().position(|x| x == id) else { return };
        self.next = pos + 1;
        self.asked = None;
        if let Some(bytes) = v["data"].as_str().and_then(decode_base64).filter(|b| !b.is_empty()) {
            self.current = Some((id.to_string(), Arc::new(bytes)));
            self.since = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_lesen() {
        assert_eq!(decode_base64("TWFu").unwrap(), b"Man");
        assert_eq!(decode_base64("TWE=").unwrap(), b"Ma");
        assert_eq!(decode_base64("/9j/AQ==").unwrap(), [0xff, 0xd8, 0xff, 1]);
        assert!(decode_base64("!!").is_none());
    }

    #[test]
    fn blaettern() {
        let t = Instant::now();
        let mut p = Photos::default();
        assert_eq!(p.request(t).unwrap()["action"], "list");
        assert!(p.request(t).is_none(), "auf Antwort warten");
        p.apply(&json!({"type": "photos", "ids": ["1", "2"]}), t);
        assert_eq!(p.request(t).unwrap()["id"], "1");
        p.apply(&json!({"type": "photo", "id": "1", "data": "TWFu"}), t);
        assert_eq!(p.current.as_ref().unwrap().0, "1");
        assert!(p.request(t + Duration::from_secs(5)).is_none());
        assert_eq!(p.request(t + EACH).unwrap()["id"], "2");
        p.apply(&json!({"type": "photo", "id": "2", "data": "TWFu"}), t + EACH);
        assert_eq!(p.request(t + EACH * 2).unwrap()["id"], "1", "von vorn");
        p.apply(&json!({"type": "photos", "ids": []}), t + LIST_EVERY);
        assert!(p.current.is_none(), "gelöschte verschwinden");
    }
}
