//! Abtastrate umrechnen: Stellas Stimme kommt mit 24 kHz, das Board spielt mit 16 kHz
//! (Mikrofon und Lautsprecher teilen sich dort einen Takt, sonst stimmt der Echo-Filter nicht).

use std::f32::consts::PI;

/// 24 kHz → 16 kHz: erst Tiefpass (damit nichts oberhalb von 8 kHz in die Sprache faltet), dann linear abtasten.
/// Arbeitet blockweise ohne Sprünge an den Blockgrenzen.
#[derive(Debug, Clone)]
pub struct Downsampler {
    step: f64,
    pos: f64,
    prev: f32,
    lp: [Biquad; 2],
}

#[derive(Debug, Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    /// Tiefpass (Butterworth-Güte) bei `fc` Hz.
    fn lowpass(fs: f32, fc: f32) -> Self {
        let w = 2.0 * PI * fc / fs;
        let alpha = w.sin() / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let cw = w.cos();
        let a0 = 1.0 + alpha;
        Self {
            b: [
                (1.0 - cw) / 2.0 / a0,
                (1.0 - cw) / a0,
                (1.0 - cw) / 2.0 / a0,
            ],
            a: [-2.0 * cw / a0, (1.0 - alpha) / a0],
            z: [0.0; 2],
        }
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

impl Downsampler {
    /// `from` zu `to` Hz; `from` muss größer als `to` sein.
    pub fn new(from: u32, to: u32) -> Self {
        // Zwei Stufen bei knapp unter der halben Zielrate: genug Dämpfung, Sprache bleibt klar
        let lp = Biquad::lowpass(from as f32, to as f32 * 0.45);
        Self {
            step: from as f64 / to as f64,
            pos: 0.0,
            prev: 0.0,
            lp: [lp, lp],
        }
    }

    /// Wie `new`, aber ohne Zustand aus dem vorigen Satz (nach „unterbrochen“).
    pub fn reset(&mut self) {
        let lp = self.lp[0];
        let fresh = Biquad { z: [0.0; 2], ..lp };
        self.lp = [fresh, fresh];
        self.pos = 0.0;
        self.prev = 0.0;
    }

    pub fn process(&mut self, input: &[i16], out: &mut Vec<i16>) {
        if input.is_empty() {
            return;
        }
        let filtered: Vec<f32> = input
            .iter()
            .map(|&s| {
                let x = s as f32 / 32768.0;
                let y = self.lp[0].run(x);
                self.lp[1].run(y)
            })
            .collect();
        let n = filtered.len() as f64;
        let at = |i: isize| {
            if i < 0 {
                self.prev
            } else {
                filtered[i as usize]
            }
        };
        while self.pos < n - 1.0 + 1e-9 {
            let i = self.pos.floor();
            let frac = (self.pos - i) as f32;
            let i = i as isize;
            let a = at(i);
            let b = if (i + 1) < filtered.len() as isize {
                at(i + 1)
            } else {
                a
            };
            out.push(((a + (b - a) * frac).clamp(-1.0, 1.0) * 32767.0).round() as i16);
            self.pos += self.step;
        }
        self.prev = *filtered.last().unwrap_or(&0.0);
        self.pos -= n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, rate: f32, n: usize) -> Vec<i16> {
        (0..n)
            .map(|i| ((2.0 * PI * freq * i as f32 / rate).sin() * 16000.0) as i16)
            .collect()
    }

    fn rms(s: &[i16]) -> f32 {
        (s.iter().map(|&x| (x as f32).powi(2)).sum::<f32>() / s.len() as f32).sqrt()
    }

    #[test]
    fn laenge_stimmt_auch_blockweise() {
        let mut d = Downsampler::new(24_000, 16_000);
        let input = sine(440.0, 24_000.0, 24_000);
        let mut out = Vec::new();
        for chunk in input.chunks(481) {
            d.process(chunk, &mut out);
        }
        assert!((out.len() as i64 - 16_000).abs() <= 2, "{}", out.len());
    }

    #[test]
    fn sprache_bleibt_hohe_toene_werden_gedaempft() {
        let run = |f: f32| {
            let mut d = Downsampler::new(24_000, 16_000);
            let mut out = Vec::new();
            d.process(&sine(f, 24_000.0, 24_000), &mut out);
            rms(&out[2000..]) // Einschwingen weglassen
        };
        let tief = run(1000.0);
        let hoch = run(10_000.0); // würde ohne Filter als 6 kHz zurückfalten
        assert!(tief > 9000.0, "{tief}");
        assert!(hoch < tief / 8.0, "{hoch} gegen {tief}");
    }

    #[test]
    fn glatt_an_den_blockgrenzen() {
        let mut d = Downsampler::new(24_000, 16_000);
        let input = sine(200.0, 24_000.0, 4800);
        let mut out = Vec::new();
        for chunk in input.chunks(333) {
            d.process(chunk, &mut out);
        }
        assert!(
            out.windows(2)
                .all(|w| (w[1] as i32 - w[0] as i32).abs() < 1500)
        );
    }
}
