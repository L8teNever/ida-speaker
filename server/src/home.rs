//! Kalender, Aufgaben und Smart Home für den Bildschirm der IDA Station. Der Server fragt die Dienste selbst:
//! den IDA-Kalender (`KALENDER_URL`, `KALENDER_TOKEN`), IDA Tasks (`TASKS_URL`, `TASKS_TOKEN`) und Home Assistant
//! (`HA_URL`, `HA_TOKEN`).
//! Die Station bekommt nur die Listen und darf nur wenige, feste Dinge schalten – Dienstnamen kommen nie von ihr.

use serde_json::{Value, json};
use std::time::Duration;

/// Was die Station sehen und schalten darf
const DOMAINS: [&str; 5] = ["light", "switch", "fan", "input_boolean", "cover"];
const MAX_DEVICES: usize = 150;
const MAX_EVENTS: usize = 200;
const MAX_TASKS: usize = 60;
const MAX_TITLE: usize = 200;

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

/// Aufgaben-ID aus IDA Tasks (kurz, nur Buchstaben, Ziffern, `-`, `_`) – sie landet im Pfad
fn task_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 24
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Befehl der Station in (Methode, Pfad, Daten) für IDA Tasks übersetzen. `None` = nicht erlaubt.
fn task_request(action: &str, id: &str, title: &str) -> Option<(reqwest::Method, String, Value)> {
    use reqwest::Method;
    match action {
        "add" => {
            let t: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
            let t: String = t.chars().take(MAX_TITLE).collect();
            (!t.is_empty()).then(|| (Method::POST, "/api/v1/tasks".into(), json!({"title": t})))
        }
        "done" | "undo" if task_id_ok(id) => Some((
            Method::PATCH,
            format!("/api/v1/tasks/{id}"),
            json!({"done": action == "done"}),
        )),
        _ => None,
    }
}

fn tasks_list(body: &Value) -> Vec<Value> {
    body["tasks"]
        .as_array()
        .map(|a| {
            a.iter()
                .take(MAX_TASKS)
                .map(|t| {
                    json!({"id": t["id"], "title": t["title"], "priority": t["priority"],
                           "due": t["due"], "overdue": t["overdue"], "done": t["done"]})
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Antwort auf `tasks`: erst ändern (`add` mit Titel, `done`/`undo` mit ID), dann immer die Liste von heute.
pub async fn tasks(action: &str, id: &str, title: &str) -> Value {
    let fail = |e: String| json!({"type": "tasks", "tasks": [], "error": e});
    let (Some(url), Some(token)) = (env("TASKS_URL"), env("TASKS_TOKEN")) else {
        return fail("Aufgaben sind am Server nicht eingerichtet".into());
    };
    let url = url.trim_end_matches('/');
    let c = client();
    if action != "list" {
        let Some((method, path, data)) = task_request(action, id, title) else {
            return fail("das darf die Station nicht".into());
        };
        let res = c
            .request(method, format!("{url}{path}"))
            .bearer_auth(&token)
            .header("x-tasks-by", "user")
            .json(&data)
            .send()
            .await
            .and_then(|r| r.error_for_status());
        if let Err(e) = res {
            return fail(format!("Aufgaben: {}", e.without_url()));
        }
    }
    let res = c
        .get(format!("{url}/api/v1/tasks"))
        .query(&[("view", "heute"), ("limit", "100")])
        .bearer_auth(&token)
        .header("x-tasks-by", "user")
        .send()
        .await
        .and_then(|r| r.error_for_status());
    let body: Value = match res {
        Ok(r) => match r.json().await {
            Ok(v) => v,
            Err(e) => return fail(format!("Aufgaben: {e}")),
        },
        Err(e) => return fail(format!("Aufgaben: {}", e.without_url())),
    };
    json!({"type": "tasks", "tasks": tasks_list(&body), "error": ""})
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
        // Routinen: fest an oder aus (Rollladen: auf oder zu)
        "on" if domain == "cover" => Some(("cover/open_cover".into(), json!({"entity_id": id}))),
        "off" if domain == "cover" => Some(("cover/close_cover".into(), json!({"entity_id": id}))),
        "on" => Some((format!("{domain}/turn_on"), json!({"entity_id": id}))),
        "off" => Some((format!("{domain}/turn_off"), json!({"entity_id": id}))),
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

/// Ein Gerät schalten (`toggle`, `on`, `off`, `position`), nur aus der festen Liste oben.
pub async fn switch(action: &str, id: &str, value: Option<i64>) -> Result<(), String> {
    let (Some(url), Some(token)) = (env("HA_URL"), env("HA_TOKEN")) else {
        return Err("Home Assistant ist am Server nicht eingerichtet".into());
    };
    let Some((path, data)) = service(action, id, value) else {
        return Err("das darf die Station nicht schalten".into());
    };
    client()
        .post(format!("{}/api/services/{path}", url.trim_end_matches('/')))
        .bearer_auth(&token)
        .json(&data)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map(|_| ())
        .map_err(|e| format!("Home Assistant: {}", e.without_url()))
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
        if let Err(e) = switch(action, id, value).await {
            return fail(e);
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

/// Antwort auf `weather`: jetzt, die nächsten Stunden und Tage (Open-Meteo, ohne Schlüssel) für den Wohnort aus
/// Home Assistant. Die Koordinaten gehen nur auf eine Nachkommastelle gerundet (rund 10 km) hinaus.
pub async fn weather() -> Value {
    let fail = |e: String| json!({"type": "weather", "error": e});
    let (Some(url), Some(token)) = (env("HA_URL"), env("HA_TOKEN")) else {
        return fail("Wetter ist am Server nicht eingerichtet (Home Assistant fehlt)".into());
    };
    let c = client();
    let config = c
        .get(format!("{}/api/config", url.trim_end_matches('/')))
        .bearer_auth(token)
        .send()
        .await
        .and_then(|r| r.error_for_status());
    let config: Value = match config {
        Ok(r) => r.json().await.unwrap_or(Value::Null),
        Err(e) => return fail(format!("Home Assistant: {}", e.without_url())),
    };
    let (Some(lat), Some(lon)) = (config["latitude"].as_f64(), config["longitude"].as_f64()) else {
        return fail("Home Assistant kennt keinen Wohnort".into());
    };
    let res = c
        .get("https://api.open-meteo.com/v1/forecast")
        .query(&[
            ("latitude", format!("{lat:.1}")),
            ("longitude", format!("{lon:.1}")),
            (
                "current",
                "temperature_2m,apparent_temperature,weather_code,wind_speed_10m,is_day".into(),
            ),
            ("hourly", "temperature_2m,weather_code,is_day".into()),
            (
                "daily",
                "weather_code,temperature_2m_max,temperature_2m_min".into(),
            ),
            ("timezone", "auto".into()),
            ("forecast_days", "6".into()),
        ])
        .send()
        .await
        .and_then(|r| r.error_for_status());
    match res {
        Ok(r) => match r.json::<Value>().await {
            Ok(v) => forecast(&v),
            Err(e) => fail(format!("Wetter: {e}")),
        },
        Err(e) => fail(format!("Wetter: {}", e.without_url())),
    }
}

/// Antwort von Open-Meteo für die Station kürzen: ab der nächsten vollen Stunde sechs Werte, ab heute fünf Tage
fn forecast(v: &Value) -> Value {
    let cur = &v["current"];
    // Zeiten wie "2026-12-07T10:15": als Text vergleichbar
    let now = cur["time"].as_str().unwrap_or("");
    let h = &v["hourly"];
    let hours: Vec<Value> = (0..h["time"].as_array().map_or(0, Vec::len))
        .filter(|&i| h["time"][i].as_str().is_some_and(|t| t > now))
        .take(6)
        .map(|i| {
            json!({"hour": h["time"][i].as_str().and_then(|t| t.get(11..13)), "temp": h["temperature_2m"][i],
                   "code": h["weather_code"][i], "day": h["is_day"][i] == 1})
        })
        .collect();
    let d = &v["daily"];
    let days: Vec<Value> = (0..d["time"].as_array().map_or(0, Vec::len))
        .take(5)
        .map(|i| {
            json!({"date": d["time"][i], "code": d["weather_code"][i],
                   "max": d["temperature_2m_max"][i], "min": d["temperature_2m_min"][i]})
        })
        .collect();
    json!({"type": "weather", "error": "",
           "now": {"temp": cur["temperature_2m"], "feels": cur["apparent_temperature"], "code": cur["weather_code"],
                   "wind": cur["wind_speed_10m"], "day": cur["is_day"] == 1},
           "hours": hours, "days": days})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aufgaben_nur_erlaubtes() {
        let (m, p, d) = task_request("add", "", "  Milch   kaufen ").unwrap();
        assert_eq!(
            (m, p.as_str(), d["title"].as_str()),
            (reqwest::Method::POST, "/api/v1/tasks", Some("Milch kaufen"))
        );
        assert!(task_request("add", "", "   ").is_none());
        assert_eq!(
            task_request("add", "", &"x".repeat(500)).unwrap().2["title"]
                .as_str()
                .unwrap()
                .len(),
            MAX_TITLE
        );
        let (m, p, d) = task_request("done", "a1B2_c-3", "").unwrap();
        assert_eq!(
            (m, p.as_str(), d["done"].as_bool()),
            (reqwest::Method::PATCH, "/api/v1/tasks/a1B2_c-3", Some(true))
        );
        assert_eq!(task_request("undo", "abc", "").unwrap().2["done"], false);
        assert!(task_request("done", "../x", "").is_none());
        assert!(task_request("done", "", "").is_none());
        assert!(
            task_request("delete", "abc", "").is_none(),
            "Löschen nie von der Station"
        );
        let l = tasks_list(
            &json!({"tasks": [{"id": "a", "title": "T", "priority": 3, "note": "geheim"}]}),
        );
        assert_eq!(
            (l[0]["title"].as_str(), l[0]["note"].is_null()),
            (Some("T"), true)
        );
    }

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
        assert_eq!(
            service("on", "switch.pc", None).unwrap().0,
            "switch/turn_on"
        );
        assert_eq!(
            service("off", "cover.fenster", None).unwrap().0,
            "cover/close_cover"
        );
        assert!(service("on", "lock.haustuer", None).is_none());
    }

    #[test]
    fn vorhersage_kuerzen() {
        let times: Vec<String> = (8..20).map(|h| format!("2026-12-07T{h:02}:00")).collect();
        let v = json!({"current": {"time": "2026-12-07T10:15", "temperature_2m": 3.4, "is_day": 1},
            "hourly": {"time": times, "temperature_2m": (0..12).collect::<Vec<_>>(), "weather_code": vec![3; 12], "is_day": vec![1; 12]},
            "daily": {"time": ["a", "b", "c", "d", "e", "f"], "weather_code": [0, 1, 2, 3, 4, 5], "temperature_2m_max": [1, 2, 3, 4, 5, 6], "temperature_2m_min": [0, 0, 0, 0, 0, 0]}});
        let f = forecast(&v);
        assert_eq!(f["hours"].as_array().unwrap().len(), 6);
        assert_eq!(f["hours"][0]["hour"], "11", "ab der nächsten Stunde");
        assert_eq!(f["days"].as_array().unwrap().len(), 5);
        assert_eq!(f["now"]["day"], true);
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
