//! Nachtmodus für den LED-Ring: zwischen zwei Uhrzeiten (Europe/Berlin) schickt der Server den Boards eine geringere Helligkeit.
//! Das Board hat keine Uhr, die Zeit kommt vom Server (Nachricht `led` { level } in Prozent, auch in `welcome` als `led_level`).

use std::sync::Arc;
use std::time::Duration;

use crate::config::Settings;
use crate::room::{Hub, now_s};

/// Tage seit 1970-01-01 → (Jahr, Monat, Tag).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Letzter Sonntag des Monats, 01:00 UTC, als Unix-Sekunden (EU-Regel für die Zeitumstellung).
fn last_sunday_1utc(year: i64, month: i64) -> i64 {
    let last = days_from_civil(year, month, 31);
    let weekday = (last + 3).rem_euclid(7); // 0 = Montag (1970-01-01 war ein Donnerstag)
    (last - (weekday + 1) % 7) * 86_400 + 3_600
}

/// Stunde (0–23) und Minute in Europe/Berlin (MEZ/MESZ).
pub fn berlin_hm(unix: u64) -> (u32, u32) {
    let t = unix as i64;
    let (year, _, _) = civil(t.div_euclid(86_400));
    let summer = t >= last_sunday_1utc(year, 3) && t < last_sunday_1utc(year, 10);
    let local = t + if summer { 7_200 } else { 3_600 };
    let secs = local.rem_euclid(86_400);
    ((secs / 3_600) as u32, ((secs % 3_600) / 60) as u32)
}

/// Helligkeit des Rings in Prozent (100 = normal) zur Uhrzeit `hour`.
pub fn level_at(s: &Settings, hour: u32) -> u32 {
    if !s.night_led || s.night_from == s.night_to {
        return 100;
    }
    let night = if s.night_from < s.night_to {
        hour >= s.night_from && hour < s.night_to
    } else {
        hour >= s.night_from || hour < s.night_to // über Mitternacht, z. B. 22 bis 7
    };
    if night { s.night_level } else { 100 }
}

pub fn level_now(s: &Settings) -> u32 {
    level_at(s, berlin_hm(now_s()).0)
}

/// Prüft jede halbe Minute, ob sich die Helligkeit ändert, und sagt es allen Boards.
pub async fn run(hub: Arc<Hub>) {
    let mut last = None;
    loop {
        let level = level_now(&hub.settings());
        if last != Some(level) {
            last = Some(level);
            for room in hub.rooms() {
                room.send_json(serde_json::json!({ "type": "led", "level": level }));
            }
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(y: i64, m: i64, d: i64, h: i64, mi: i64) -> u64 {
        (days_from_civil(y, m, d) * 86_400 + h * 3_600 + mi * 60) as u64
    }

    #[test]
    fn berlin_winter_und_sommer() {
        assert_eq!(berlin_hm(ts(2026, 12, 5, 21, 30)), (22, 30)); // MEZ = UTC+1
        assert_eq!(berlin_hm(ts(2026, 7, 1, 21, 30)), (23, 30)); // MESZ = UTC+2
    }

    #[test]
    fn zeitumstellung_2026() {
        // 2026: Sommerzeit ab Sonntag 29. März 01:00 UTC, bis Sonntag 25. Oktober 01:00 UTC
        assert_eq!(berlin_hm(ts(2026, 3, 29, 0, 59)), (1, 59));
        assert_eq!(berlin_hm(ts(2026, 3, 29, 1, 0)), (3, 0));
        assert_eq!(berlin_hm(ts(2026, 10, 25, 0, 59)), (2, 59));
        assert_eq!(berlin_hm(ts(2026, 10, 25, 1, 0)), (2, 0));
    }

    #[test]
    fn nachtfenster_ueber_mitternacht() {
        let s = Settings {
            night_led: true,
            night_from: 22,
            night_to: 7,
            night_level: 12,
            ..Settings::default()
        };
        assert_eq!(level_at(&s, 23), 12);
        assert_eq!(level_at(&s, 3), 12);
        assert_eq!(level_at(&s, 7), 100);
        assert_eq!(level_at(&s, 15), 100);
        assert_eq!(level_at(&s, 22), 12);
    }

    #[test]
    fn aus_oder_gleiche_zeiten_heisst_normal() {
        let mut s = Settings {
            night_led: false,
            ..Settings::default()
        };
        assert_eq!(level_at(&s, 2), 100);
        s.night_led = true;
        s.night_from = 5;
        s.night_to = 5;
        assert_eq!(level_at(&s, 5), 100);
    }
}
