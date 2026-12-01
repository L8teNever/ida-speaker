//! Signaltöne als PCM (16 kHz, mono, 16 Bit).

use crate::room::RATE;

#[derive(Debug, Clone, Copy)]
pub enum Beep {
    Listen,
    End,
    Error,
    Alarm,
}

fn notes(kind: Beep) -> &'static [(f32, u32)] {
    match kind {
        Beep::Listen => &[(660.0, 70), (990.0, 110)],
        Beep::End => &[(880.0, 70), (587.0, 120)],
        Beep::Error => &[(330.0, 160), (0.0, 60), (330.0, 160)],
        Beep::Alarm => &[
            (880.0, 120),
            (0.0, 80),
            (880.0, 120),
            (0.0, 80),
            (1175.0, 220),
        ],
    }
}

/// Sinustöne mit weichem Ein- und Ausblenden; Frequenz 0 = Pause.
pub fn tone(kind: Beep) -> Vec<i16> {
    let gain = 0.25;
    let mut out = Vec::new();
    for &(freq, ms) in notes(kind) {
        let n = (RATE as u64 * ms as u64 / 1000) as usize;
        let fade = (RATE as usize / 200).min(n / 2).max(1);
        for i in 0..n {
            let env = (i.min(n - 1 - i) as f32 / fade as f32).min(1.0);
            let v = if freq > 0.0 {
                (2.0 * std::f32::consts::PI * freq * i as f32 / RATE as f32).sin()
            } else {
                0.0
            };
            out.push((v * env * gain * i16::MAX as f32) as i16);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laenge_und_pegel() {
        let t = tone(Beep::Listen);
        assert_eq!(t.len(), (RATE as usize * 180) / 1000);
        let max = t.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(max > 5000 && max < 9000, "{max}");
        // Pausen sind still
        assert!(tone(Beep::Error)[(RATE as usize * 170) / 1000] == 0);
    }
}
