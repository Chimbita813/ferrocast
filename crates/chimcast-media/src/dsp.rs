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

/// Listening settings for one playback device (see [`OutputChain`]).
/// These only shape what the streamer hears; the stream mix never sees them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneSettings {
    /// Overall level, dB.
    pub volume_db: f32,
    /// Low shelf at 120 Hz, dB.
    pub bass_db: f32,
    /// Presence bell at 2.5 kHz (voices, dialogue), dB.
    pub voice_db: f32,
    /// High shelf at 8 kHz, dB.
    pub treble_db: f32,
    /// High-pass below this frequency; 0 turns it off. Keeps small speakers
    /// from distorting on bass they can't play.
    pub low_cut_hz: f32,
    /// -1 is all left, 1 is all right.
    pub balance: f32,
    /// Blend a little of each side into the other, the way speakers reach
    /// both ears. Makes hard-panned audio less tiring on headphones.
    pub crossfeed: bool,
    /// Squash loud moments and lift quiet ones, for late nights or TV speakers.
    pub night_mode: bool,
    /// Sum to mono (one earbud in, or a mono speaker).
    pub mono: bool,
}

impl Default for ToneSettings {
    fn default() -> Self {
        Self {
            volume_db: 0.0,
            bass_db: 0.0,
            voice_db: 0.0,
            treble_db: 0.0,
            low_cut_hz: 0.0,
            balance: 0.0,
            crossfeed: false,
            night_mode: false,
            mono: false,
        }
    }
}

impl Biquad {
    /// RBJ cookbook low shelf (slope 1).
    fn low_shelf(freq: f32, db: f32) -> Self {
        let a = 10f32.powf(db / 40.0);
        let w = std::f32::consts::TAU * freq / SAMPLE_RATE as f32;
        let (s, c) = w.sin_cos();
        let alpha = s / 2.0 * std::f32::consts::SQRT_2;
        let k = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) + (a - 1.0) * c + k;
        Self::new(
            [
                a * ((a + 1.0) - (a - 1.0) * c + k) / a0,
                2.0 * a * ((a - 1.0) - (a + 1.0) * c) / a0,
                a * ((a + 1.0) - (a - 1.0) * c - k) / a0,
            ],
            [
                -2.0 * ((a - 1.0) + (a + 1.0) * c) / a0,
                ((a + 1.0) + (a - 1.0) * c - k) / a0,
            ],
        )
    }

    /// RBJ cookbook high shelf (slope 1).
    fn high_shelf(freq: f32, db: f32) -> Self {
        let a = 10f32.powf(db / 40.0);
        let w = std::f32::consts::TAU * freq / SAMPLE_RATE as f32;
        let (s, c) = w.sin_cos();
        let alpha = s / 2.0 * std::f32::consts::SQRT_2;
        let k = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) - (a - 1.0) * c + k;
        Self::new(
            [
                a * ((a + 1.0) + (a - 1.0) * c + k) / a0,
                -2.0 * a * ((a - 1.0) + (a + 1.0) * c) / a0,
                a * ((a + 1.0) + (a - 1.0) * c - k) / a0,
            ],
            [
                2.0 * ((a - 1.0) - (a + 1.0) * c) / a0,
                ((a + 1.0) - (a - 1.0) * c - k) / a0,
            ],
        )
    }

    /// RBJ cookbook peaking EQ.
    fn peaking(freq: f32, q: f32, db: f32) -> Self {
        let a = 10f32.powf(db / 40.0);
        let w = std::f32::consts::TAU * freq / SAMPLE_RATE as f32;
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        Self::new(
            [
                (1.0 + alpha * a) / a0,
                -2.0 * c / a0,
                (1.0 - alpha * a) / a0,
            ],
            [-2.0 * c / a0, (1.0 - alpha / a) / a0],
        )
    }

    /// RBJ cookbook low-pass.
    fn lowpass(freq: f32, q: f32) -> Self {
        let w = std::f32::consts::TAU * freq / SAMPLE_RATE as f32;
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self::new(
            [(1.0 - c) / 2.0 / a0, (1.0 - c) / a0, (1.0 - c) / 2.0 / a0],
            [-2.0 * c / a0, (1.0 - alpha) / a0],
        )
    }

    /// Changes coefficients, keeping the filter state so there's no click.
    fn retune(&mut self, other: Biquad) {
        self.b = other.b;
        self.a = other.a;
    }
}

/// Crossfeed amount: the far ear hears the other side low-passed, about 8 dB down.
const CROSSFEED_DB: f32 = -8.0;
const NIGHT_THRESHOLD_DB: f32 = -30.0;
const NIGHT_RATIO: f32 = 4.0;
const NIGHT_MAKEUP_DB: f32 = 10.0;

/// Per-device listening chain for the monitor output: low-cut, three-band
/// tone, crossfeed, night-mode compression, balance/mono, volume and a safety
/// limiter. Settings can change at any time without clicks.
#[derive(Clone, Debug)]
pub struct OutputChain {
    settings: ToneSettings,
    low_cut: Option<Biquad>,
    bass: Biquad,
    voice: Biquad,
    treble: Biquad,
    cross_lp: Biquad,
    night_env: f32,
    /// Smoothed output gain so volume moves don't zipper.
    gain: f32,
    limiter: Limiter,
}

impl Default for OutputChain {
    fn default() -> Self {
        Self::new(ToneSettings::default())
    }
}

impl OutputChain {
    pub fn new(settings: ToneSettings) -> Self {
        let mut c = Self {
            settings,
            low_cut: None,
            bass: Biquad::default(),
            voice: Biquad::default(),
            treble: Biquad::default(),
            cross_lp: Biquad::lowpass(700.0, std::f32::consts::FRAC_1_SQRT_2),
            night_env: 0.0,
            gain: db_to_lin(settings.volume_db),
            limiter: Limiter::default(),
        };
        c.tune();
        c
    }

    pub fn settings(&self) -> ToneSettings {
        self.settings
    }

    pub fn set(&mut self, settings: ToneSettings) {
        if settings != self.settings {
            self.settings = settings;
            self.tune();
        }
    }

    fn tune(&mut self) {
        let s = self.settings;
        self.bass.retune(Biquad::low_shelf(120.0, s.bass_db));
        self.voice.retune(Biquad::peaking(2500.0, 0.9, s.voice_db));
        self.treble.retune(Biquad::high_shelf(8000.0, s.treble_db));
        self.low_cut = if s.low_cut_hz >= 20.0 {
            let hp = Biquad::highpass(s.low_cut_hz, std::f32::consts::FRAC_1_SQRT_2);
            match &mut self.low_cut {
                Some(b) => {
                    b.retune(hp);
                    Some(*b)
                }
                None => Some(hp),
            }
        } else {
            None
        };
    }

    /// Processes interleaved 48 kHz stereo in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        let s = self.settings;
        let cross = db_to_lin(CROSSFEED_DB);
        let bal = s.balance.clamp(-1.0, 1.0);
        let (gl, gr) = ((1.0 - bal).min(1.0), (1.0 + bal).min(1.0));
        let target = db_to_lin(s.volume_db);
        let smooth = coeff(20.0);
        let (att, rel) = (coeff(10.0), coeff(250.0));
        for frame in buf.as_chunks_mut::<CHANNELS>().0 {
            for (ch, x) in frame.iter_mut().enumerate() {
                let mut v = *x;
                if let Some(hp) = &mut self.low_cut {
                    v = hp.run(ch, v);
                }
                v = self.bass.run(ch, v);
                v = self.voice.run(ch, v);
                v = self.treble.run(ch, v);
                *x = v;
            }
            let [mut l, mut r] = *frame;
            if s.crossfeed {
                let xl = self.cross_lp.run(0, l);
                let xr = self.cross_lp.run(1, r);
                // Keep the total level about the same.
                let norm = 1.0 / (1.0 + cross);
                (l, r) = ((l + xr * cross) * norm, (r + xl * cross) * norm);
            }
            if s.night_mode {
                let level = l.abs().max(r.abs());
                let c = if level > self.night_env { att } else { rel };
                self.night_env = level + c * (self.night_env - level);
                let over = lin_to_db(self.night_env) - NIGHT_THRESHOLD_DB;
                let g_db = if over > 0.0 {
                    -over * (1.0 - 1.0 / NIGHT_RATIO)
                } else {
                    0.0
                } + NIGHT_MAKEUP_DB;
                let g = db_to_lin(g_db.min(NIGHT_MAKEUP_DB));
                l *= g;
                r *= g;
            }
            if s.mono {
                let m = 0.5 * (l + r);
                (l, r) = (m, m);
            }
            self.gain = target + smooth * (self.gain - target);
            *frame = [l * gl * self.gain, r * gr * self.gain];
        }
        // Boosted EQ or volume must never blast ears or clip the device.
        self.limiter.process(buf);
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

    fn rms(buf: &[f32]) -> f32 {
        (buf.iter().map(|s| s * s).sum::<f32>() / buf.len() as f32).sqrt()
    }

    /// Level change in dB of a steady sine through `settings`, after settling.
    fn gain_at(settings: ToneSettings, freq: f32) -> f32 {
        let mut c = OutputChain::new(settings);
        let mut buf = sine(freq, 0.05, 1.0);
        let orig = buf.clone();
        c.process(&mut buf);
        let half = buf.len() / 2;
        lin_to_db(rms(&buf[half..]) / rms(&orig[half..]))
    }

    #[test]
    fn flat_profile_is_transparent() {
        for f in [60.0, 1000.0, 10_000.0] {
            let g = gain_at(ToneSettings::default(), f);
            assert!(g.abs() < 0.1, "{f} Hz: {g} dB");
        }
    }

    #[test]
    fn tone_controls_hit_their_bands() {
        let bass = ToneSettings {
            bass_db: 6.0,
            ..Default::default()
        };
        assert!((gain_at(bass, 40.0) - 6.0).abs() < 0.7);
        assert!(gain_at(bass, 5000.0).abs() < 0.5);
        let treble = ToneSettings {
            treble_db: -6.0,
            ..Default::default()
        };
        assert!((gain_at(treble, 16_000.0) + 6.0).abs() < 0.9);
        assert!(gain_at(treble, 200.0).abs() < 0.3);
        let voice = ToneSettings {
            voice_db: 4.0,
            ..Default::default()
        };
        assert!((gain_at(voice, 2500.0) - 4.0).abs() < 0.3);
        let cut = ToneSettings {
            low_cut_hz: 150.0,
            ..Default::default()
        };
        assert!(gain_at(cut, 40.0) < -15.0);
        assert!(gain_at(cut, 2000.0).abs() < 0.3);
        let vol = ToneSettings {
            volume_db: -10.0,
            ..Default::default()
        };
        assert!((gain_at(vol, 1000.0) + 10.0).abs() < 0.2);
    }

    #[test]
    fn crossfeed_balance_and_mono() {
        // Left-only low tone reaches the right ear with crossfeed.
        let left_only: Vec<f32> = sine(200.0, 0.3, 0.5)
            .chunks(2)
            .flat_map(|f| [f[0], 0.0])
            .collect();
        let mut c = OutputChain::new(ToneSettings {
            crossfeed: true,
            ..Default::default()
        });
        let mut buf = left_only.clone();
        c.process(&mut buf);
        let right: Vec<f32> = buf.chunks(2).map(|f| f[1]).collect();
        let r = lin_to_db(peak(&right[12_000..]) / 0.3);
        assert!((-14.0..-6.0).contains(&r), "crossfeed {r} dB");

        let mut c = OutputChain::new(ToneSettings {
            mono: true,
            ..Default::default()
        });
        let mut buf = left_only.clone();
        c.process(&mut buf);
        assert!(buf.chunks(2).all(|f| (f[0] - f[1]).abs() < 1e-6));

        let mut c = OutputChain::new(ToneSettings {
            balance: 1.0,
            ..Default::default()
        });
        let mut buf = sine(1000.0, 0.3, 0.2);
        c.process(&mut buf);
        assert!(buf.chunks(2).all(|f| f[0] == 0.0));
    }

    #[test]
    fn night_mode_narrows_the_range_and_limiter_protects() {
        let night = ToneSettings {
            night_mode: true,
            ..Default::default()
        };
        let loud = gain_at(night, 1000.0); // 0.05 amplitude is about -26 dBFS
        let mut c = OutputChain::new(night);
        let mut quiet = sine(1000.0, 0.002, 1.0);
        let orig = quiet.clone();
        c.process(&mut quiet);
        let h = quiet.len() / 2;
        let lift = lin_to_db(rms(&quiet[h..]) / rms(&orig[h..]));
        assert!(lift > loud + 2.0, "quiet +{lift} dB vs loud {loud} dB");

        let mut c = OutputChain::new(ToneSettings {
            volume_db: 12.0,
            bass_db: 12.0,
            ..Default::default()
        });
        let mut buf = sine(60.0, 0.9, 0.5);
        c.process(&mut buf);
        assert!(peak(&buf) <= db_to_lin(CEILING_DB) + 1e-4);
    }
}
