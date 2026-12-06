//! Songtext zum laufenden Lied: kommt von LRCLIB (lrclib.net, ohne Schlüssel) über Titel, Künstler und Dauer.
//! Mit Zeitmarken (`syncedLyrics`) läuft die Zeile mit; ohne bleibt nur der ganze Text. Der Pi holt ihn selbst.

use serde_json::Value;
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lyrics {
    /// woher der Text ist (Künstler|Titel|Dauer), damit er zum richtigen Lied gehört
    pub key: String,
    /// (Zeit in ms, Zeile); ohne Zeitmarken alle Zeiten 0
    pub lines: Vec<(u64, String)>,
    pub synced: bool,
}

/// Gesuchter Zustand: noch nichts, lädt, gefunden oder „gibt es nicht“
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Lookup {
    #[default]
    None,
    Loading(String),
    Found(Lyrics),
    Missing(String),
}

pub fn key(artist: &str, track: &str, duration_ms: u64) -> String {
    format!("{artist}|{track}|{}", duration_ms / 1000)
}

/// LRC lesen: `[mm:ss.xx] Text`; mehrere Zeitmarken je Zeile möglich, Kopfzeilen wie `[ar:…]` fallen weg.
pub fn parse_lrc(s: &str) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    for line in s.lines() {
        let mut rest = line.trim();
        let mut times = Vec::new();
        while let Some(r) = rest.strip_prefix('[') {
            let Some(end) = r.find(']') else { break };
            let tag = &r[..end];
            let ms = tag.split_once(':').and_then(|(m, sec)| {
                let m: u64 = m.parse().ok()?;
                let sec: f64 = sec.parse().ok()?;
                Some(m * 60_000 + (sec * 1000.0).round() as u64)
            });
            match ms {
                Some(ms) => times.push(ms),
                None => break,
            }
            rest = r[end + 1..].trim_start();
        }
        for t in times {
            out.push((t, rest.trim().to_string()));
        }
    }
    out.sort_by_key(|(t, _)| *t);
    out
}

/// Aus der Antwort von LRCLIB den Text machen (synchron bevorzugt)
pub fn from_reply(key: &str, v: &Value) -> Option<Lyrics> {
    if let Some(l) = v["syncedLyrics"].as_str().map(parse_lrc).filter(|l| !l.is_empty()) {
        return Some(Lyrics { key: key.into(), lines: l, synced: true });
    }
    let plain = v["plainLyrics"].as_str()?;
    let lines: Vec<(u64, String)> = plain.lines().map(|l| (0, l.trim().to_string())).collect();
    (lines.iter().any(|(_, l)| !l.is_empty())).then(|| Lyrics { key: key.into(), lines, synced: false })
}

/// Zeile, die zur Position (ms) gehört: die letzte, deren Zeit schon vorbei ist
pub fn current(lines: &[(u64, String)], pos_ms: u64) -> Option<usize> {
    lines.iter().rposition(|(t, _)| *t <= pos_ms)
}

pub async fn fetch(artist: &str, track: &str, duration_ms: u64) -> Result<Option<Lyrics>, String> {
    let key = key(artist, track, duration_ms);
    let c = reqwest::Client::builder().user_agent("ida-station (github.com/L8teNever/ida-speaker)").timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?;
    let mut q = vec![("track_name", track.to_string()), ("artist_name", artist.to_string())];
    if duration_ms > 0 {
        q.push(("duration", (duration_ms / 1000).to_string()));
    }
    let r = c.get("https://lrclib.net/api/get").query(&q).send().await.map_err(|e| e.to_string())?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let v: Value = r.error_for_status().map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
    Ok(from_reply(&key, &v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lrc_lesen() {
        let l = parse_lrc("[ar:Band]\n[00:12.50] Erste Zeile\n[01:02.00][00:30.25]Refrain\n[00:05.00]\n");
        assert_eq!(l, vec![(5000, "".into()), (12_500, "Erste Zeile".into()), (30_250, "Refrain".into()), (62_000, "Refrain".into())]);
    }

    #[test]
    fn aktuelle_zeile() {
        let l = parse_lrc("[00:10.00]a\n[00:20.00]b\n[00:30.00]c");
        assert_eq!(current(&l, 5_000), None, "vor der ersten Zeile");
        assert_eq!(current(&l, 10_000), Some(0));
        assert_eq!(current(&l, 25_000), Some(1));
        assert_eq!(current(&l, 99_000), Some(2));
    }

    #[test]
    fn antwort_synchron_sonst_einfach() {
        let k = key("A", "T", 200_000);
        assert_eq!(k, "A|T|200");
        let s = from_reply(&k, &json!({"syncedLyrics": "[00:01.00]hi", "plainLyrics": "hi"})).unwrap();
        assert!(s.synced && s.lines.len() == 1);
        let p = from_reply(&k, &json!({"syncedLyrics": null, "plainLyrics": "eins\nzwei"})).unwrap();
        assert!(!p.synced && p.lines.len() == 2);
        assert!(from_reply(&k, &json!({"syncedLyrics": null, "plainLyrics": null})).is_none());
        assert!(from_reply(&k, &json!({"plainLyrics": "  \n "})).is_none());
    }
}
