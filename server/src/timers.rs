//! Timer und Wecker pro Raum. IDA stellt sie im Gespräch (`{"type":"timer"}`), sie klingeln über das Board
//! des Raums und sind in `timers.json` gespeichert. Klingeln endet mit dem Wake-Word, per Website oder nach 2 Minuten.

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
    gone
}

/// Klingeln beenden. `true` = es hat geklingelt.
pub fn stop_ring(room: &Room) -> bool {
    let was = room.ringing.swap(false, Ordering::SeqCst);
    if was {
        room.clear_playback();
        room.log("Klingeln aus");
    }
    was
}

fn ring(room: Arc<Room>) {
    if room.ringing.swap(true, Ordering::SeqCst) {
        return; // klingelt schon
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
            for t in due {
                if now.saturating_sub(t.due) > MISSED_S {
                    room.log(format!("{} „{}“ verpasst", kind(&t), t.label));
                    continue;
                }
                room.log(format!("{} „{}“ klingelt", kind(&t), t.label));
                ring(room.clone());
            }
        }
    }
}
