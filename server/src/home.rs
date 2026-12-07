//! Kalender und Smart Home für den Bildschirm der IDA Station. Der Server fragt beide Dienste selbst:
//! den IDA-Kalender (`KALENDER_URL`, `KALENDER_TOKEN`) und Home Assistant (`HA_URL`, `HA_TOKEN`).
//! Die Station bekommt nur die Listen und darf nur wenige, feste Dinge schalten – Dienstnamen kommen nie von ihr.

use serde_json::{Value, json};
use std::time::Duration;

/// Was die Station sehen und schalten darf
const DOMAINS: [&str; 5] = ["light", "switch", "fan", "input_boolean", "cover"];
const MAX_DEVICES: usize = 150;
const MAX_EVENTS: usize = 200;

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("http client")
}

/// `YYYY-MM-DD`
fn is_date(s: &str) -> bool {
    s.len() == 10
        && s.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// Antwort auf `calendar`: Termine zwischen `from` und `to` (beide einschließlich).
pub async fn calendar(from: &str, to: &str) -> Value {
    let fail =
        |e: String| json!({"type": "calendar", "from": from, "to": to, "events": [], "error": e});
    let (Some(url), Some(token)) = (env("KALENDER_URL"), env("KALENDER_TOKEN")) else {
        return fail("Kalender ist am Server nicht eingerichtet".into());
    };
    if !is_date(from) || !is_date(to) {
        return fail("ungültiger Zeitraum".into());
    }
    let req = client()
        .get(format!("{}/api/v1/events", url.trim_end_matches('/')))
        .query(&[("from", from), ("to", to)])
        .bearer_auth(token)
        .header("x-kalender-by", "user");
    let body: Value = match req.send().await.and_then(|r| r.error_for_status()) {
        Ok(r) => match r.json().await {
            Ok(v) => v,
            Err(e) => return fail(format!("Kalender: {e}")),
        },
        Err(e) => return fail(format!("Kalender: {}", e.without_url())),
    };
    json!({"type": "calendar", "from": from, "to": to, "events": events(&body), "error": ""})
}

fn events(body: &Value) -> Vec<Value> {
    body["events"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|e| e["status"] != "cancelled")
                .take(MAX_EVENTS)
                .map(|e| {
                    json!({"title": e["title"], "start": e["start"], "end": e["end"],
                           "all_day": e["all_day"], "location": e["location"]})
                })
                .collect()
        })
        .unwrap_or_default()
}

fn domain_of(id: &str) -> Option<&str> {
    let (domain, name) = id.split_once('.')?;
    let ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    (ok && DOMAINS.contains(&domain)).then_some(domain)
}

/// Befehl der Station in (Dienst-Pfad, Daten) übersetzen. `None` = nicht erlaubt.
fn service(action: &str, id: &str, value: Option<i64>) -> Option<(String, Value)> {
    let domain = domain_of(id)?;
    match action {
        "toggle" => Some((format!("{domain}/toggle"), json!({"entity_id": id}))),
        "position" if domain == "cover" => Some((
            "cover/set_cover_position".into(),
            json!({"entity_id": id, "position": value?.clamp(0, 100)}),
        )),
        "position" if domain == "light" => Some((
            "light/turn_on".into(),
            json!({"entity_id": id, "brightness_pct": value?.clamp(1, 100)}),
        )),
        _ => None,
    }
}

fn devices(states: &Value) -> Vec<Value> {
    let mut out: Vec<(String, Value)> = states
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let id = s["entity_id"].as_str()?;
                    let domain = domain_of(id)?;
                    let a = &s["attributes"];
                    let name = a["friendly_name"].as_str().unwrap_or(id).to_string();
                    // Prozent: Rollladen-Stellung oder Helligkeit; null = lässt sich nicht stellen
                    let percent = match domain {
                        "cover" => a["current_position"].as_i64(),
                        "light" => a["brightness"].as_i64().map(|b| (b * 100 + 127) / 255),
                        _ => None,
                    };
                    let v = json!({"id": id, "name": name, "domain": domain, "state": s["state"], "percent": percent});
                    Some((name.to_lowercase(), v))
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.into_iter().take(MAX_DEVICES).map(|x| x.1).collect()
}

/// Antwort auf `home`: erst schalten (`toggle`, `position`), dann immer die aktuelle Geräteliste.
pub async fn home(action: &str, id: &str, value: Option<i64>) -> Value {
    let fail = |e: String| json!({"type": "home", "devices": [], "error": e});
    let (Some(url), Some(token)) = (env("HA_URL"), env("HA_TOKEN")) else {
        return fail("Home Assistant ist am Server nicht eingerichtet".into());
    };
    let url = url.trim_end_matches('/');
    let c = client();
    if action != "list" {
        let Some((path, data)) = service(action, id, value) else {
            return fail("das darf die Station nicht schalten".into());
        };
        let res = c
            .post(format!("{url}/api/services/{path}"))
            .bearer_auth(&token)
            .json(&data)
            .send()
            .await
            .and_then(|r| r.error_for_status());
        if let Err(e) = res {
            return fail(format!("Home Assistant: {}", e.without_url()));
        }
        // kurz warten, damit der neue Zustand schon gemeldet ist
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    let res = c
        .get(format!("{url}/api/states"))
        .bearer_auth(&token)
        .send()
        .await
        .and_then(|r| r.error_for_status());
    let states: Value = match res {
        Ok(r) => match r.json().await {
            Ok(v) => v,
            Err(e) => return fail(format!("Home Assistant: {e}")),
        },
        Err(e) => return fail(format!("Home Assistant: {}", e.without_url())),
    };
    json!({"type": "home", "devices": devices(&states), "error": ""})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nur_erlaubtes_schalten() {
        assert_eq!(
            service("toggle", "light.bett", None).unwrap().0,
            "light/toggle"
        );
        let (p, d) = service("position", "cover.fenster", Some(140)).unwrap();
        assert_eq!(
            (p.as_str(), d["position"].as_i64()),
            ("cover/set_cover_position", Some(100))
        );
        assert!(service("position", "switch.pc", Some(5)).is_none());
        assert!(
            service("toggle", "lock.haustuer", None).is_none(),
            "Schlösser nie"
        );
        assert!(service("toggle", "light.a/../../x", None).is_none());
        assert!(service("restart", "light.bett", None).is_none());
    }

    #[test]
    fn geraete_und_termine() {
        let states = json!([
            {"entity_id": "light.z", "state": "on", "attributes": {"friendly_name": "Zimmer", "brightness": 255}},
            {"entity_id": "cover.a", "state": "open", "attributes": {"friendly_name": "Abdunkler", "current_position": 40}},
            {"entity_id": "sensor.t", "state": "21", "attributes": {}}
        ]);
        let d = devices(&states);
        assert_eq!(d.len(), 2, "Sensoren fehlen");
        assert_eq!(d[0]["name"], "Abdunkler");
        assert_eq!(
            (d[0]["percent"].as_i64(), d[1]["percent"].as_i64()),
            (Some(40), Some(100))
        );
        let ev = events(
            &json!({"events": [{"title": "A", "start": "2026-12-07", "end": "2026-12-08", "all_day": true}, {"title": "B", "status": "cancelled"}]}),
        );
        assert_eq!(ev.len(), 1);
        assert!(is_date("2026-12-07") && !is_date("2026-12-7") && !is_date("x&to=1234"));
    }
}
