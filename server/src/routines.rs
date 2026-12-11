//! Routinen: Wenn das Handy an einer Station kommt oder geht, schaltet der Server Geräte, Musik oder Displays.
//!
//! Die Station (Pi mit gekoppeltem Handy) meldet `{"type":"presence","present":true|false,"name":"Pixel"}` bei jeder
//! Änderung und nach jedem (Neu-)Verbinden. Ausgelöst wird nur bei einer echten Änderung (da → weg oder weg → da),
//! nie bei der ersten Meldung nach dem Verbinden: sonst liefe bei jedem Neustart „kommt“.
//!
//! Wo (`scope`):
//! - `here`: an einer Station (`rooms` leer = an jeder). Gehst du von A nach B, läuft „geht“ an A und „kommt“ an B.
//! - `all`: „kommt“ = die erste Station sieht das Handy (vorher keine), „geht“ = keine Station sieht es mehr.
//!
//! Aktionen (`what`): `on`/`off`/`toggle` (Gerät in Home Assistant, `entity`), `pause`/`play` (Spotify),
//! `display_off`/`display_on` (Display der Station), `volume` (`value` %), `ai` (Stella bekommt `text` als Auftrag
//! und meldet sich damit am Lautsprecher, wie eine Meldung von IDA; sie darf dabei Tools nutzen). Musik, Display,
//! Lautstärke und `ai` gelten für `target` = `here` (die Station, an der es passiert ist) oder `all` (alle Stationen).
//!
//! Gespeichert in `routines.json` im Datenordner (getrennt von den Einstellungen).

use crate::room::{Hub, Room, now_s};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const MAX_ROUTINES: usize = 50;
const MAX_ACTIONS: usize = 20;
/// Dieselbe Routine läuft frühestens nach so vielen Sekunden wieder (wackelndes Signal)
const COOLDOWN_S: u64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Action {
    pub what: String,
    /// Gerät in Home Assistant (nur `on`, `off`, `toggle`)
    pub entity: String,
    /// `here` oder `all` (Musik, Display, Lautstärke)
    pub target: String,
    /// Lautstärke in Prozent
    pub value: u32,
    /// Auftrag an Stella (nur `ai`)
    pub text: String,
}

impl Default for Action {
    fn default() -> Self {
        Self {
            what: String::new(),
            entity: String::new(),
            target: "here".into(),
            value: 30,
            text: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Routine {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// `came` oder `went`
    pub when: String,
    /// `here` oder `all`
    pub scope: String,
    /// Nur an diesen Stationen (Raum-Kennungen, nur bei `here`); leer = an jeder
    pub rooms: Vec<String>,
    /// Nur zu dieser Zeit (volle Stunde, Europe/Berlin, `from` bis vor `to`, auch über Mitternacht)
    pub timed: bool,
    pub from: u32,
    pub to: u32,
    /// Nur bei `when` = `said`: Sätze, bei denen sie starten soll („gute Nacht“); IDA versteht auch sinngemäße
    pub phrases: Vec<String>,
    /// Nur bei `said`: Bedingung in Worten („nur wenn es draußen dunkel ist“); IDA prüft sie mit ihren Tools
    pub condition: String,
    pub actions: Vec<Action>,
}

impl Default for Routine {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            enabled: true,
            when: "went".into(),
            scope: "here".into(),
            rooms: Vec::new(),
            timed: false,
            from: 22,
            to: 7,
            phrases: Vec::new(),
            condition: String::new(),
            actions: Vec::new(),
        }
    }
}

const WHATS: [&str; 9] = [
    "on",
    "off",
    "toggle",
    "pause",
    "play",
    "display_off",
    "display_on",
    "volume",
    "ai",
];
/// Sprachbefehl: so viele Sätze, so lang, und so lang darf die Bedingung sein
const MAX_PHRASES: usize = 10;
const MAX_PHRASE: usize = 80;
const MAX_CONDITION: usize = 300;
/// So lange darf ein Auftrag an Stella sein (Zeichen)
const MAX_TEXT: usize = 500;
/// Ist der Lautsprecher gerade belegt, wird so oft (alle 5 s) noch einmal versucht
const AI_TRIES: u32 = 12;

impl Routine {
    pub fn clean(&mut self, n: usize) {
        self.id = crate::config::clean_id(&self.id);
        if self.id.is_empty() {
            self.id = format!("r{}-{n}", now_s());
        }
        self.name = self.name.trim().chars().take(60).collect();
        if self.when != "came" && self.when != "said" {
            self.when = "went".into();
        }
        self.phrases = self
            .phrases
            .iter()
            .map(|p| p.trim().chars().take(MAX_PHRASE).collect::<String>())
            .filter(|p| !p.is_empty())
            .take(MAX_PHRASES)
            .collect();
        self.condition = self.condition.trim().chars().take(MAX_CONDITION).collect();
        if self.scope != "all" {
            self.scope = "here".into();
        }
        self.rooms = self
            .rooms
            .iter()
            .map(|r| crate::config::clean_id(r))
            .filter(|r| !r.is_empty())
            .take(50)
            .collect();
        self.from = self.from.min(23);
        self.to = self.to.min(23);
        self.actions.retain(|a| WHATS.contains(&a.what.as_str()));
        self.actions.truncate(MAX_ACTIONS);
        for a in &mut self.actions {
            a.entity = a.entity.trim().chars().take(100).collect();
            if a.target != "all" {
                a.target = "here".into();
            }
            a.value = a.value.min(100);
            a.text = a.text.trim().chars().take(MAX_TEXT).collect();
        }
        // Ohne Gerät gibt es nichts zu schalten, ohne Text nichts zu sagen
        self.actions.retain(|a| match a.what.as_str() {
            "on" | "off" | "toggle" => !a.entity.is_empty(),
            "ai" => !a.text.is_empty(),
            _ => true,
        });
    }

    /// Passt die Uhrzeit? `from` == `to` heißt rund um die Uhr.
    fn time_ok(&self, hour: u32) -> bool {
        if !self.timed || self.from == self.to {
            true
        } else if self.from < self.to {
            hour >= self.from && hour < self.to
        } else {
            hour >= self.from || hour < self.to
        }
    }
}

pub fn clean_all(list: &mut Vec<Routine>) {
    list.truncate(MAX_ROUTINES);
    for (n, r) in list.iter_mut().enumerate() {
        r.clean(n);
    }
    // doppelte Kennungen eindeutig machen
    let mut seen = std::collections::HashSet::new();
    for (n, r) in list.iter_mut().enumerate() {
        if !seen.insert(r.id.clone()) {
            r.id = format!("{}-{n}", r.id);
            seen.insert(r.id.clone());
        }
    }
}

pub fn load(dir: &std::path::Path) -> Vec<Routine> {
    let mut list: Vec<Routine> =
        crate::config::read_json(&dir.join("routines.json")).unwrap_or_default();
    clean_all(&mut list);
    list
}

pub fn save(dir: &std::path::Path, list: &[Routine]) -> anyhow::Result<()> {
    crate::config::write_json(&dir.join("routines.json"), &list)
}

/// Was sich geändert hat, für die Auswahl der Routinen
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Change {
    pub present: bool,
    /// irgendeine Station sah das Handy vorher / sieht es jetzt
    pub any_before: bool,
    pub any_after: bool,
}

/// Welche Routinen laufen bei dieser Änderung an Station `room`?
pub fn matching<'a>(list: &'a [Routine], room: &str, c: Change, hour: u32) -> Vec<&'a Routine> {
    list.iter()
        .filter(|r| r.enabled && r.when != "said" && !r.actions.is_empty() && r.time_ok(hour))
        .filter(|r| {
            let came = r.when == "came";
            if r.scope == "all" {
                if came {
                    !c.any_before && c.any_after
                } else {
                    c.any_before && !c.any_after
                }
            } else {
                came == c.present && (r.rooms.is_empty() || r.rooms.iter().any(|x| x == room))
            }
        })
        .collect()
}

/// Sprachbefehle, die IDA an dieser Station anbieten soll (`{id, name, phrases, condition}`): aktiv, mit Sätzen und
/// Aktionen, zur Uhrzeit passend und für diese Station
pub fn voice_list(list: &[Routine], room: &str, hour: u32) -> Vec<serde_json::Value> {
    list.iter()
        .filter(|r| {
            r.enabled
                && r.when == "said"
                && !r.phrases.is_empty()
                && !r.actions.is_empty()
                && r.time_ok(hour)
                && (r.rooms.is_empty() || r.rooms.iter().any(|x| x == room))
        })
        .map(|r| {
            serde_json::json!({
                "id": r.id, "name": r.name, "phrases": r.phrases, "condition": r.condition,
            })
        })
        .collect()
}

/// Sperre gegen wackelndes Signal: bei `here` pro Station (verlassen beide Stationen dich fast gleichzeitig,
/// läuft die Routine an beiden), bei `all` einmal für alle
fn cooldown_key(r: &Routine, room: &str) -> String {
    if r.scope == "all" {
        r.id.clone()
    } else {
        format!("{}@{room}", r.id)
    }
}

/// Darf es wieder laufen? Wenn ja, merkt es sich den Zeitpunkt.
fn cooled(last: &mut std::collections::HashMap<String, u64>, key: &str, now: u64) -> bool {
    let ok = last
        .get(key)
        .is_none_or(|t| now.saturating_sub(*t) >= COOLDOWN_S);
    if ok {
        last.insert(key.to_string(), now);
    }
    ok
}

fn any_present(hub: &Hub) -> bool {
    hub.rooms()
        .iter()
        .any(|r| r.phone.lock().unwrap().present == Some(true))
}

/// Meldung der Station: Handy da oder weg
pub fn on_presence(hub: &Arc<Hub>, room: &Arc<Room>, present: bool, name: &str) {
    let any_before = any_present(hub);
    let prev = {
        let mut p = room.phone.lock().unwrap();
        if !name.is_empty() {
            p.name = name.chars().take(60).collect();
        }
        p.since = if p.present == Some(present) {
            p.since
        } else {
            now_s()
        };
        p.present.replace(present)
    };
    if prev == Some(present) {
        return;
    }
    let who = room.phone.lock().unwrap().name.clone();
    let who = if who.is_empty() {
        "Handy".to_string()
    } else {
        format!("Handy „{who}“")
    };
    room.log(format!(
        "{who} {}",
        if present { "ist da" } else { "ist weg" }
    ));
    if prev.is_none() {
        return; // erste Meldung nach dem Verbinden: nur merken
    }
    let change = Change {
        present,
        any_before,
        any_after: any_present(hub),
    };
    let (hour, _) = crate::night::berlin_hm(now_s());
    let list = hub.routines.lock().unwrap().clone();
    let now = now_s();
    let due: Vec<Routine> = {
        let mut last = hub.routine_last.lock().unwrap();
        let room_id = room.id();
        matching(&list, &room_id, change, hour)
            .into_iter()
            .filter(|r| cooled(&mut last, &cooldown_key(r, &room_id), now))
            .cloned()
            .collect()
    };
    for r in due {
        let (hub, room) = (hub.clone(), room.clone());
        tokio::spawn(async move {
            // „Gehe ich“ nicht sofort glauben, wenn die Verbindung der Station wackelt: bei schlechtem WLAN antwortet
            // das Handy auch auf Bluetooth nicht (gleiches Funkmodul). Erst weitermachen, wenn die Verbindung wieder
            // ruhig war und das Handy immer noch fehlt.
            if !present && !confirm_gone(&hub, &room, r.scope == "all").await {
                return;
            }
            run(&hub, &room, &r).await
        });
    }
}

/// So lange muss die Verbindung zum Server ruhig gewesen sein, damit „weg“ gilt (Sekunden)
const LINK_QUIET_S: u64 = 120;
/// So oft wird nachgesehen, und so lange wartet es zwischen zwei Blicken
/// Schonfrist nach „weg“, bevor die Verbindung geprüft wird (Sekunden)
const GRACE_S: u64 = 20;
const CONFIRM_TRIES: u32 = 6;
const CONFIRM_WAIT_S: u64 = 45;

/// Stimmt „weg“ noch? Hat die Station gerade Verbindung verloren oder neu aufgebaut, wird abgewartet (bis etwa
/// 4,5 Minuten). Ist das Handy inzwischen wieder da, startet nichts.
async fn confirm_gone(hub: &Arc<Hub>, room: &Arc<Room>, all: bool) -> bool {
    let back = || {
        if all {
            any_present(hub)
        } else {
            room.phone.lock().unwrap().present != Some(false)
        }
    };
    // kurze Schonfrist: oft reißt das WLAN erst Sekunden nach dem „weg“ ab
    tokio::time::sleep(std::time::Duration::from_secs(GRACE_S)).await;
    for i in 0..CONFIRM_TRIES {
        if back() {
            room.log("Routine: Handy ist wieder da, nichts passiert");
            return false;
        }
        let wobbly =
            now_s().saturating_sub(room.link_changed.load(Ordering::Relaxed)) < LINK_QUIET_S;
        if !wobbly {
            return true;
        }
        if i == 0 {
            room.log("Routine: Verbindung wackelt, „weg“ wird erst bestätigt");
        }
        tokio::time::sleep(std::time::Duration::from_secs(CONFIRM_WAIT_S)).await;
    }
    !back()
}

pub fn forget(room: &Room) {
    room.phone.lock().unwrap().present = None;
}

/// Aktionen einer Routine ausführen; `room` = die Station, an der es passiert ist
pub async fn run(hub: &Arc<Hub>, room: &Arc<Room>, r: &Routine) {
    let title = if r.name.is_empty() {
        "Routine".to_string()
    } else {
        format!("Routine „{}“", r.name)
    };
    let mut errors = Vec::new();
    for a in &r.actions {
        let rooms: Vec<Arc<Room>> = if a.target == "all" {
            hub.rooms()
        } else {
            vec![room.clone()]
        };
        match a.what.as_str() {
            "on" | "off" | "toggle" => {
                if let Err(e) = crate::home::switch(&a.what, &a.entity, None).await {
                    errors.push(format!("{}: {e}", a.entity));
                }
            }
            "pause" | "play" => {
                for x in &rooms {
                    x.music(if a.what == "pause" {
                        crate::spotify::Ctrl::Pause
                    } else {
                        crate::spotify::Ctrl::Play
                    });
                }
            }
            "display_off" | "display_on" => {
                for x in rooms
                    .iter()
                    .filter(|x| x.has_screen.load(Ordering::Relaxed))
                {
                    x.send_json(
                        serde_json::json!({ "type": "screen", "on": a.what == "display_on" }),
                    );
                }
            }
            "volume" => {
                for x in &rooms {
                    crate::board::set_volume(hub, x, a.value);
                }
            }
            "ai" => {
                let brief = ai_brief(r, room.phone.lock().unwrap().present == Some(true), &a.text);
                for x in rooms.into_iter().filter(|x| x.connected()) {
                    let brief = brief.clone();
                    tokio::spawn(async move { ask_ai(&x, brief).await });
                }
            }
            _ => {}
        }
    }
    if errors.is_empty() {
        room.log(format!("{title} ausgeführt"));
    } else {
        room.log(format!("{title}: {}", errors.join("; ")));
    }
}

/// Auftrag für Stella: was passiert ist und was sie tun soll
fn ai_brief(r: &Routine, present: bool, text: &str) -> String {
    let name = if r.name.is_empty() {
        String::new()
    } else {
        format!(" „{}“", r.name)
    };
    let what = if r.when == "said" {
        "Du hast sie gerade selbst auf einen Sprachbefehl von Simon hin gestartet"
    } else if present {
        "Simons Handy ist gerade an diese Station gekommen"
    } else {
        "Simons Handy ist gerade von dieser Station weg"
    };
    format!(
        "Routine{name}: {what}. Sein Auftrag dafür: {text}\nErledige das jetzt (Tools sind erlaubt) und sag ihm kurz, was er wissen muss."
    )
}

/// Stella mit dem Auftrag am Lautsprecher starten, sobald er frei ist (läuft gerade ein Gespräch, kurz warten)
async fn ask_ai(room: &Arc<Room>, brief: String) {
    for _ in 0..AI_TRIES {
        if room.connected() && room.state_name() == "idle" {
            room.log("Routine: Stella bekommt den Auftrag");
            let _ = room.cmd.send(crate::call::Cmd::Start {
                source: "Routine".into(),
                announce: Some(brief),
            });
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
    room.log("Routine: Stella war die ganze Zeit belegt, Auftrag nicht gestartet");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(when: &str, scope: &str, rooms: &[&str]) -> Routine {
        let mut r = Routine {
            when: when.into(),
            scope: scope.into(),
            rooms: rooms.iter().map(|s| s.to_string()).collect(),
            actions: vec![Action {
                what: "display_off".into(),
                ..Action::default()
            }],
            ..Routine::default()
        };
        r.clean(0);
        r
    }

    #[test]
    fn hier_kommt_und_geht() {
        let list = [r("came", "here", &[]), r("went", "here", &["kueche"])];
        let went = Change {
            present: false,
            any_before: true,
            any_after: true,
        };
        let came = Change {
            present: true,
            any_before: true,
            any_after: true,
        };
        assert_eq!(matching(&list, "flur", came, 12).len(), 1);
        assert!(
            matching(&list, "flur", went, 12).is_empty(),
            "nur in der Küche"
        );
        assert_eq!(matching(&list, "kueche", went, 12)[0].when, "went");
    }

    #[test]
    fn sperre_pro_station() {
        let mut last = std::collections::HashMap::new();
        let hier = r("went", "here", &[]);
        assert!(cooled(&mut last, &cooldown_key(&hier, "a"), 100));
        assert!(
            cooled(&mut last, &cooldown_key(&hier, "b"), 102),
            "gleich danach an B: läuft trotzdem"
        );
        assert!(
            !cooled(&mut last, &cooldown_key(&hier, "a"), 130),
            "an A wackelt es: gesperrt"
        );
        assert!(cooled(&mut last, &cooldown_key(&hier, "a"), 161));
        let alle = r("went", "all", &[]);
        assert_eq!(cooldown_key(&alle, "a"), cooldown_key(&alle, "b"));
    }

    #[test]
    fn ueberall_nur_beim_ersten_und_letzten() {
        let list = [r("came", "all", &[]), r("went", "all", &[])];
        // von A nach B: A weg, B sieht es noch → nichts
        let a_weg = Change {
            present: false,
            any_before: true,
            any_after: true,
        };
        assert!(matching(&list, "a", a_weg, 12).is_empty());
        // letzte Station verliert es
        let alle_weg = Change {
            present: false,
            any_before: true,
            any_after: false,
        };
        assert_eq!(matching(&list, "b", alle_weg, 12)[0].when, "went");
        // erste Station sieht es
        let erste = Change {
            present: true,
            any_before: false,
            any_after: true,
        };
        assert_eq!(matching(&list, "b", erste, 12)[0].when, "came");
    }

    #[test]
    fn uhrzeit_und_aufraeumen() {
        let mut x = r("went", "here", &[]);
        x.timed = true;
        (x.from, x.to) = (22, 7);
        assert!(x.time_ok(23) && x.time_ok(3) && !x.time_ok(12));
        (x.from, x.to) = (8, 18);
        assert!(x.time_ok(8) && !x.time_ok(18));
        let mut y = Routine {
            when: "quatsch".into(),
            actions: vec![
                Action {
                    what: "on".into(),
                    ..Action::default()
                },
                Action {
                    what: "rm -rf".into(),
                    ..Action::default()
                },
                Action {
                    what: "volume".into(),
                    value: 300,
                    target: "x".into(),
                    ..Action::default()
                },
            ],
            ..Routine::default()
        };
        y.clean(3);
        assert_eq!(y.when, "went");
        assert_eq!(
            y.actions.len(),
            1,
            "Gerät ohne Namen und Unbekanntes fliegen raus"
        );
        assert_eq!(
            (y.actions[0].value, y.actions[0].target.as_str()),
            (100, "here")
        );
        assert!(!y.id.is_empty());
        let mut off = r("came", "here", &[]);
        off.enabled = false;
        let came = Change {
            present: true,
            any_before: false,
            any_after: true,
        };
        assert!(matching(&[off], "a", came, 12).is_empty());
    }

    #[test]
    fn sprachbefehl_nur_fuer_ida() {
        let mut x = r("said", "here", &[]);
        x.phrases = vec!["  gute Nacht ".into(), String::new()];
        x.condition = "nur wenn es dunkel ist".into();
        x.clean(0);
        assert_eq!(x.when, "said");
        assert_eq!(x.phrases, vec!["gute Nacht".to_string()]);
        let went = Change {
            present: false,
            any_before: true,
            any_after: false,
        };
        let came = Change {
            present: true,
            any_before: false,
            any_after: true,
        };
        assert!(matching(&[x.clone()], "a", went, 12).is_empty());
        assert!(matching(&[x.clone()], "a", came, 12).is_empty());
        assert_eq!(voice_list(&[x.clone()], "a", 12).len(), 1);
        x.phrases.clear();
        assert!(voice_list(&[x], "a", 12).is_empty());
    }

    #[test]
    fn auftrag_an_stella() {
        let mut x = Routine {
            name: "Heimkommen".into(),
            actions: vec![
                Action {
                    what: "ai".into(),
                    text: "  Sag mir, was heute noch ansteht ".into(),
                    ..Action::default()
                },
                Action {
                    what: "ai".into(),
                    text: "   ".into(),
                    ..Action::default()
                },
                Action {
                    what: "ai".into(),
                    text: "x".repeat(900),
                    ..Action::default()
                },
            ],
            ..Routine::default()
        };
        x.clean(0);
        assert_eq!(x.actions.len(), 2, "ohne Text fliegt raus");
        assert_eq!(x.actions[0].text, "Sag mir, was heute noch ansteht");
        assert_eq!(x.actions[1].text.chars().count(), MAX_TEXT);
        let b = ai_brief(&x, true, &x.actions[0].text);
        assert!(
            b.contains("„Heimkommen“")
                && b.contains("gekommen")
                && b.contains("was heute noch ansteht")
        );
        assert!(ai_brief(&x, false, "y").contains(" weg"));
    }
}
