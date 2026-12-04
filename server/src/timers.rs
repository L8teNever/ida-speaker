//! Timer und Wecker pro Raum. IDA stellt sie im Gespräch (`{"type":"timer"}`), sie klingeln über das Board
//! des Raums und sind in `timers.json` gespeichert. Klingeln endet mit dem Wake-Word, per Website oder nach 2 Minuten;
//! beim Ausschalten sagt das Board kurz „Wecker ist aus.“ bzw. „Timer ist aus.“

use crate::room::{Hub, Room, Timer, now_s};
use crate::tones::{self, Beep};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Wie lange es höchstens klingelt.
const RING_MAX: Duration = Duration::from_secs(120);
/// Länger verpasst (Server war aus): nicht mehr klingeln.
const MISSED_S: u64 = 600;

fn kind(t: &Timer) -> &'static str {
    if t.alarm { "Wecker" } else { "Timer" }
}

pub fn set(hub: &Hub, room: &Room, label: &str, due: u64, alarm: bool) {
    let label: String = label.chars().filter(|c| !c.is_control()).take(40).collect();
    let label = match label.trim() {
        "" if alarm => "Wecker".to_string(),
        "" => "Timer".to_string(),
        l => l.to_string(),
    };
    let t = Timer {
        id: hub.new_timer_id(),
        label,
        due,
        alarm,
        set: now_s(),
    };
    room.log(format!(
        "{} „{}“ gestellt (in {} s)",
        kind(&t),
        t.label,
        due.saturating_sub(now_s())
    ));
    {
        let mut list = room.timers.lock().unwrap();
        list.push(t);
        list.truncate(30);
    }
    hub.save_timers();
    room.send_timer();
}

/// Löscht Timer, deren Name den Text enthält (Groß/Klein egal); leer = alle. Ergebnis: wie viele.
pub fn cancel(hub: &Hub, room: &Room, label: &str) -> usize {
    let want = label.trim().to_lowercase();
    let n = {
        let mut list = room.timers.lock().unwrap();
        let before = list.len();
        list.retain(|t| !(want.is_empty() || t.label.to_lowercase().contains(&want)));
        before - list.len()
    };
    hub.save_timers();
    room.send_timer();
    n
}

pub fn cancel_id(hub: &Hub, room: &Room, id: u64) -> bool {
    let gone = {
        let mut list = room.timers.lock().unwrap();
        let before = list.len();
        list.retain(|t| t.id != id);
        list.len() != before
    };
    hub.save_timers();
    room.send_timer();
    gone
}

/// Ansagen „Wecker ist aus.“ / „Timer ist aus.“ (16 kHz, mono, 16 Bit LE; einmal mit IDAs Piper erzeugt,
/// Stimme de_DE-kerstin-medium). Fest eingebaut: kommen sofort, auch wenn IDA gerade nicht erreichbar ist.
const WECKER_AUS: &[u8] = include_bytes!("sounds/wecker-aus.pcm");
const TIMER_AUS: &[u8] = include_bytes!("sounds/timer-aus.pcm");

pub fn off_clip(alarm: bool) -> Vec<i16> {
    let raw = if alarm { WECKER_AUS } else { TIMER_AUS };
    raw.as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect()
}

/// Klingeln beenden und kurz ansagen, was aus ist. `true` = es hat geklingelt.
pub fn stop_ring(room: &Room) -> bool {
    let was = room.ringing.swap(false, Ordering::SeqCst);
    if was {
        room.clear_playback();
        room.log("Klingeln aus");
        if room.connected() {
            room.play(&off_clip(room.ring_alarm.load(Ordering::SeqCst)));
        }
    }
    was
}

fn ring(room: Arc<Room>, alarm: bool) {
    if room.ringing.load(Ordering::SeqCst) {
        // klingelt schon; ein Wecker gewinnt für die Ansage
        if alarm {
            room.ring_alarm.store(true, Ordering::SeqCst);
        }
        return;
    }
    room.ring_alarm.store(alarm, Ordering::SeqCst);
    if room.ringing.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        let start = Instant::now();
        while room.ringing.load(Ordering::SeqCst)
            && !room.removed.load(Ordering::Relaxed)
            && start.elapsed() < RING_MAX
        {
            if room.connected() && !room.playing() {
                room.play(&tones::tone(Beep::Alarm));
            }
            tokio::time::sleep(Duration::from_millis(1600)).await;
        }
        room.ringing.store(false, Ordering::SeqCst);
    });
}

/// Prüft jede Sekunde, ob ein Timer fällig ist.
pub async fn run(hub: Arc<Hub>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        let now = now_s();
        for room in hub.rooms() {
            let due: Vec<Timer> = {
                let mut list = room.timers.lock().unwrap();
                let (due, rest): (Vec<_>, Vec<_>) = list.drain(..).partition(|t| t.due <= now);
                *list = rest;
                due
            };
            if due.is_empty() {
                continue;
            }
            hub.save_timers();
            room.send_timer();
            for t in due {
                if now.saturating_sub(t.due) > MISSED_S {
                    room.log(format!("{} „{}“ verpasst", kind(&t), t.label));
                    continue;
                }
                room.log(format!("{} „{}“ klingelt", kind(&t), t.label));
                ring(room.clone(), t.alarm);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::countdown;

    #[test]
    fn countdown_fuer_den_ring() {
        let t = |due, set| Timer {
            id: 1,
            label: "Eier".into(),
            due,
            alarm: false,
            set,
        };
        assert_eq!(countdown(&t(1000, 400), 700), (300, 600));
        // alter Timer ohne Startzeit: voll starten statt dunkel (Gesamtdauer wäre sonst die Unix-Zeit)
        assert_eq!(countdown(&t(1000, 0), 700), (300, 300));
        // Startzeit nach Fälligkeit (Uhr verstellt): ebenso
        assert_eq!(countdown(&t(1000, 2000), 700), (300, 300));
        // schon fällig
        assert_eq!(countdown(&t(1000, 400), 1200), (0, 600));
    }

    #[test]
    fn ansagen_eingebaut() {
        for alarm in [true, false] {
            let c = off_clip(alarm);
            // gut eine Sekunde Sprache, nicht leer und nicht übersteuert
            assert!(c.len() > 16_000 / 2 && c.len() < 16_000 * 3, "{}", c.len());
            let max = c.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!(max > 5000 && max < 30000, "{max}");
        }
    }
}
