//! Small, allocation-free audio processors for the mixer: a voice chain for
//! microphones (high-pass, noise gate, compressor), a master limiter and a
//! loudness meter (ITU-R BS.1770 K-weighting, short-term LUFS).
//!
//! Everything works on interleaved 48 kHz stereo and keeps its state between
//! calls, so it can run on 10 ms chunks.

use crate::audio::{CHANNELS, SAMPLE_RATE};

fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn lin_to_db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

/// One-pole smoothing coefficient for a time constant in milliseconds.
fn coeff(ms: f32) -> f32 {
    (-1.0 / (ms * 0.001 * SAMPLE_RATE as f32)).exp()
}

/// Direct form I biquad, one per channel.
#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    x: [[f32; 2]; CHANNELS],
    y: [[f32; 2]; CHANNELS],
}

impl Biquad {
    fn new(b: [f32; 3], a: [f32; 2]) -> Self {
        Self {
            b,
            a,
            ..Self::default()
        }
    }

    /// RBJ cookbook high-pass.
    fn highpass(freq: f32, q: f32) -> Self {
        let w = std::f32::consts::TAU * freq / SAMPLE_RATE as f32;
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self::new(
            [(1.0 + c) / 2.0 / a0, -(1.0 + c) / a0, (1.0 + c) / 2.0 / a0],
            [-2.0 * c / a0, (1.0 - alpha) / a0],
        )
    }

    #[inline]
    fn run(&mut self, ch: usize, x: f32) -> f32 {
        let [x1, x2] = self.x[ch];
        let [y1, y2] = self.y[ch];
        let y = self.b[0] * x + self.b[1] * x1 + self.b[2] * x2 - self.a[0] * y1 - self.a[1] * y2;
        self.x[ch] = [x, x1];
        self.y[ch] = [y, y1];
        y
    }
}

/// The microphone chain: low-cut at 80 Hz to remove rumble and desk thumps,
/// a soft noise gate, then a gentle compressor with make-up gain, the way a
/// mixing engineer sets up a spoken or sung vocal.
#[derive(Clone, Debug)]
pub struct VoiceChain {
    hpf: Biquad,
    /// Gate opens above this level (dBFS).
    pub gate_threshold_db: f32,
    gate_env: f32,
    gate_gain: f32,
    gate_hold: u32,
    comp_env: f32,
    comp_gain_db: f32,
}

/// How far the gate turns down when closed. Not a full mute, so breaths and
/// room tone fade instead of chopping.
const GATE_RANGE_DB: f32 = -30.0;
const GATE_HOLD_MS: f32 = 120.0;
const COMP_THRESHOLD_DB: f32 = -20.0;
const COMP_RATIO: f32 = 3.0;
const COMP_MAKEUP_DB: f32 = 5.0;

impl VoiceChain {
    pub fn new(gate_threshold_db: f32) -> Self {
        Self {
            hpf: Biquad::highpass(80.0, std::f32::consts::FRAC_1_SQRT_2),
            gate_threshold_db,
            gate_env: 0.0,
            gate_gain: 1.0,
            gate_hold: 0,
            comp_env: 0.0,
            comp_gain_db: 0.0,
        }
    }

    /// True while the gate is open, i.e. someone is talking.
    pub fn is_open(&self) -> bool {
        self.gate_gain > 0.5
    }

    pub fn process(&mut self, buf: &mut [f32]) {
        let open_thr = db_to_lin(self.gate_threshold_db);
        // A few dB of hysteresis so the gate doesn't chatter at the threshold.
        let close_thr = db_to_lin(self.gate_threshold_db - 4.0);
        let closed = db_to_lin(GATE_RANGE_DB);
        let hold = (GATE_HOLD_MS * 0.001 * SAMPLE_RATE as f32) as u32;
        let (env_att, env_rel) = (coeff(1.0), coeff(60.0));
        let (gate_att, gate_rel) = (coeff(2.0), coeff(150.0));
        let (comp_att, comp_rel) = (coeff(5.0), coeff(120.0));

        for frame in buf.as_chunks_mut::<CHANNELS>().0 {
            for (ch, s) in frame.iter_mut().enumerate() {
                *s = self.hpf.run(ch, *s);
            }
            let level = frame.iter().fold(0.0f32, |m, s| m.max(s.abs()));

            // Gate.
            let c = if level > self.gate_env {
                env_att
            } else {
                env_rel
            };
            self.gate_env = level + c * (self.gate_env - level);
            let target = if self.gate_env > open_thr {
                self.gate_hold = hold;
                1.0
            } else if self.gate_env > close_thr && self.is_open() {
                1.0
            } else if self.gate_hold > 0 {
                self.gate_hold -= 1;
                1.0
            } else {
                closed
            };
            let c = if target > self.gate_gain {
                gate_att
            } else {
                gate_rel
            };
            self.gate_gain = target + c * (self.gate_gain - target);

            // Compressor (stereo-linked, feed-forward, soft-ish via smoothing).
            let gated = level * self.gate_gain;
            let c = if gated > self.comp_env {
                comp_att
            } else {
                comp_rel
            };
            self.comp_env = gated + c * (self.comp_env - gated);
            let over = lin_to_db(self.comp_env) - COMP_THRESHOLD_DB;
            self.comp_gain_db = if over > 0.0 {
                -over * (1.0 - 1.0 / COMP_RATIO)
            } else {
                0.0
            };
            let g = self.gate_gain * db_to_lin(self.comp_gain_db + COMP_MAKEUP_DB);
            for s in frame.iter_mut() {
                *s *= g;
            }
        }
    }
}

/// A smoothed gain for sources that duck under the voice (music beds).
#[derive(Clone, Copy, Debug)]
pub struct Ducker {
    gain: f32,
}

/// How far music drops while someone talks.
pub const DUCK_DB: f32 = -12.0;

impl Default for Ducker {
    fn default() -> Self {
        Self { gain: 1.0 }
    }
}

impl Ducker {
    /// Applies the ducking gain: fast down (80 ms) when `voice` is true, slow
    /// back up (700 ms) after, so the music swells back in like a DJ's fader.
    pub fn process(&mut self, buf: &mut [f32], voice: bool) {
        let target = if voice { db_to_lin(DUCK_DB) } else { 1.0 };
        let c = if target < self.gain {
            coeff(80.0)
        } else {
            coeff(700.0)
        };
        for frame in buf.as_chunks_mut::<CHANNELS>().0 {
            self.gain = target + c * (self.gain - target);
            for s in frame {
                *s *= self.gain;
            }
        }
    }

    pub fn gain_db(&self) -> f32 {
        lin_to_db(self.gain)
    }
}

/// Master-bus peak limiter: instant attack, smooth release, ceiling at -1 dBFS
/// so the AAC encoder never gets clipped input (hard clipping sounds like
/// crackle on stream).
#[derive(Clone, Copy, Debug)]
pub struct Limiter {
    ceiling: f32,
    gain: f32,
    /// Lowest gain applied since the last [`Limiter::take_reduction_db`].
    min_gain: f32,
}

pub const CEILING_DB: f32 = -1.0;

impl Default for Limiter {
    fn default() -> Self {
        Self {
            ceiling: db_to_lin(CEILING_DB),
            gain: 1.0,
            min_gain: 1.0,
        }
    }
}

impl Limiter {
    pub fn process(&mut self, buf: &mut [f32]) {
        let rel = coeff(150.0);
        for frame in buf.as_chunks_mut::<CHANNELS>().0 {
            let peak = frame.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            let needed = if peak * self.gain > self.ceiling {
                self.ceiling / peak
            } else {
                1.0
            };
            if needed < self.gain {
                self.gain = needed;
            } else {
                self.gain = needed + rel * (self.gain - needed);
                // Never let the release overshoot what this frame allows.
                if peak * self.gain > self.ceiling {
                    self.gain = self.ceiling / peak;
                }
            }
            self.min_gain = self.min_gain.min(self.gain);
            for s in frame {
                *s *= self.gain;
            }
        }
    }

    /// Most gain reduction since the last call, in dB (0 or negative).
    pub fn take_reduction_db(&mut self) -> f32 {
        lin_to_db(std::mem::replace(&mut self.min_gain, 1.0))
    }
}

/// Short-term loudness (3 s window) in LUFS, per ITU-R BS.1770 at 48 kHz.
#[derive(Clone, Debug)]
pub struct Loudness {
    shelf: Biquad,
    hpf: Biquad,
    /// Sum of squares per 100 ms block, ring of 30 blocks (3 s).
    blocks: [f32; 30],
    next: usize,
    filled: usize,
    acc: f32,
    acc_frames: usize,
}

impl Default for Loudness {
    fn default() -> Self {
        // BS.1770-4 pre-filter coefficients for 48 kHz.
        Self {
            shelf: Biquad::new(
                [1.535_124_9, -2.691_696_2, 1.198_392_8],
                [-1.690_659_3, 0.732_480_8],
            ),
            hpf: Biquad::new([1.0, -2.0, 1.0], [-1.990_047_5, 0.990_072_25]),
            blocks: [0.0; 30],
            next: 0,
            filled: 0,
            acc: 0.0,
            acc_frames: 0,
        }
    }
}

impl Loudness {
    pub fn process(&mut self, buf: &[f32]) {
        let block = SAMPLE_RATE as usize / 10;
        for frame in buf.as_chunks::<CHANNELS>().0 {
            for (ch, &s) in frame.iter().enumerate() {
                let k = self.hpf.run(ch, self.shelf.run(ch, s));
                self.acc += k * k;
            }
            self.acc_frames += 1;
            if self.acc_frames == block {
                self.blocks[self.next] = self.acc / block as f32;
                self.next = (self.next + 1) % self.blocks.len();
                self.filled = (self.filled + 1).min(self.blocks.len());
                self.acc = 0.0;
                self.acc_frames = 0;
            }
        }
    }

    /// Short-term loudness in LUFS, or -inf before any audio / in silence.
    pub fn short_term(&self) -> f32 {
        if self.filled == 0 {
            return f32::NEG_INFINITY;
        }
        let ms: f32 = self.blocks[..self.filled].iter().sum::<f32>() / self.filled as f32;
        if ms <= 1e-12 {
            f32::NEG_INFINITY
        } else {
            -0.691 + 10.0 * ms.log10()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, amp: f32, secs: f32) -> Vec<f32> {
        let n = (SAMPLE_RATE as f32 * secs) as usize;
        (0..n)
            .flat_map(|i| {
                let v = amp * (std::f32::consts::TAU * freq * i as f32 / SAMPLE_RATE as f32).sin();
                [v, v]
            })
            .collect()
    }

    fn peak(buf: &[f32]) -> f32 {
        buf.iter().fold(0.0f32, |m, s| m.max(s.abs()))
    }

    #[test]
    fn loudness_of_full_scale_1k_sine_is_about_minus_3_lufs() {
        // BS.1770: a 0 dBFS 1 kHz sine in both channels reads about -0.0 LUFS
        // per channel summed: -3.01 + 3.01 = ~0. Allow K-weighting's small gain at 1 kHz.
        let mut l = Loudness::default();
        l.process(&sine(1000.0, 1.0, 3.0));
        let v = l.short_term();
        assert!((v - 0.0).abs() < 0.8, "got {v}");
    }

    #[test]
    fn loudness_tracks_level() {
        let mut a = Loudness::default();
        let mut b = Loudness::default();
        a.process(&sine(1000.0, 1.0, 3.0));
        b.process(&sine(1000.0, 0.1, 3.0));
        assert!((a.short_term() - b.short_term() - 20.0).abs() < 0.1);
    }

    #[test]
    fn limiter_holds_ceiling() {
        let mut l = Limiter::default();
        let mut buf = sine(440.0, 2.0, 0.5);
        l.process(&mut buf);
        assert!(peak(&buf) <= db_to_lin(CEILING_DB) + 1e-4);
        assert!(l.take_reduction_db() < -6.0);
        // Quiet audio passes untouched once the release has recovered.
        let mut quiet = sine(440.0, 0.1, 2.0);
        let orig = quiet.clone();
        l.process(&mut quiet);
        let tail = quiet.len() - 2000;
        assert!((quiet[tail..].iter().zip(&orig[tail..])).all(|(a, b)| (a - b).abs() < 1e-3));
    }

    #[test]
    fn gate_closes_on_noise_and_opens_on_voice() {
        let mut v = VoiceChain::new(-45.0);
        let mut noise = sine(300.0, db_to_lin(-60.0), 2.0);
        v.process(&mut noise);
        assert!(!v.is_open());
        assert!(peak(&noise[noise.len() * 3 / 4..]) < db_to_lin(-80.0));
        let mut voice = sine(300.0, db_to_lin(-20.0), 0.5);
        v.process(&mut voice);
        assert!(v.is_open());
    }

    #[test]
    fn highpass_removes_rumble() {
        let mut v = VoiceChain::new(-90.0);
        let mut rumble = sine(20.0, 0.1, 1.0);
        v.process(&mut rumble);
        let mut tone = sine(1000.0, 0.1, 1.0);
        let mut v2 = VoiceChain::new(-90.0);
        v2.process(&mut tone);
        let half = rumble.len() / 2;
        assert!(peak(&rumble[half..]) < peak(&tone[half..]) * 0.2);
    }

    #[test]
    fn ducker_dips_and_recovers() {
        let mut d = Ducker::default();
        let mut buf = vec![1.0; 48_000 * 2];
        d.process(&mut buf, true);
        assert!((d.gain_db() - DUCK_DB).abs() < 0.5);
        let mut buf = vec![1.0; 48_000 * 2 * 4];
        d.process(&mut buf, false);
        assert!(d.gain_db() > -0.5);
    }
}
