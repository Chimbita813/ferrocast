//! Audio mixing: per-source resampling to the output format, gain, effects
//! (voice chain, ducking), a master limiter and metering.
//!
//! Capture threads [`Mixer::push`] whatever the device delivers; a clocked
//! thread calls [`Mixer::mix`] for a fixed number of frames. A source that
//! has nothing buffered (e.g. desktop loopback during silence, which delivers
//! no packets at all) simply contributes silence.

use std::collections::{HashMap, VecDeque};

use crate::dsp::{Ducker, Limiter, Loudness, VoiceChain};

/// Mixer output rate. AAC at 48 kHz is what every platform expects.
pub const SAMPLE_RATE: u32 = 48_000;
/// Mixer output channel count (interleaved stereo).
pub const CHANNELS: usize = 2;

/// Linear-interpolating resampler with channel up/down-mixing to stereo.
#[derive(Clone, Debug)]
pub struct Resampler {
    in_rate: u32,
    in_channels: usize,
    /// Position of the next output frame, in input frames, relative to `prev`.
    pos: f64,
    /// Last frame of the previous call; `None` before the first call.
    prev: Option<[f32; 2]>,
}

impl Resampler {
    pub fn new(in_rate: u32, in_channels: usize) -> Self {
        Self {
            in_rate,
            in_channels: in_channels.max(1),
            pos: 0.0,
            prev: None,
        }
    }

    fn frame(&self, input: &[f32], i: usize) -> [f32; 2] {
        let f = &input[i * self.in_channels..(i + 1) * self.in_channels];
        match self.in_channels {
            1 => [f[0], f[0]],
            _ => [f[0], f[1]],
        }
    }

    /// Converts interleaved input frames into interleaved stereo at [`SAMPLE_RATE`].
    pub fn process(&mut self, input: &[f32], out: &mut VecDeque<f32>) {
        let frames = input.len() / self.in_channels;
        if frames == 0 {
            return;
        }
        if self.in_rate == SAMPLE_RATE {
            for i in 0..frames {
                out.extend(self.frame(input, i));
            }
            return;
        }
        let step = self.in_rate as f64 / SAMPLE_RATE as f64;
        let prev = self.prev.unwrap_or_else(|| self.frame(input, 0));
        // Input index -1 is `prev` (last frame of the previous call).
        while self.pos < frames as f64 {
            let idx = self.pos.floor();
            let t = (self.pos - idx) as f32;
            let i = idx as isize - 1;
            let a = if i < 0 {
                prev
            } else {
                self.frame(input, i as usize)
            };
            let b = self.frame(input, (i + 1) as usize);
            out.push_back(a[0] + (b[0] - a[0]) * t);
            out.push_back(a[1] + (b[1] - a[1]) * t);
            self.pos += step;
        }
        self.pos -= frames as f64;
        self.prev = Some(self.frame(input, frames - 1));
    }
}

struct SourceState {
    resampler: Resampler,
    buffer: VecDeque<f32>,
    gain: f32,
    peak: f32,
    /// Microphone processing (low-cut, gate, compressor), if turned on.
    voice: Option<VoiceChain>,
    /// Ducks under the voice, if turned on (music beds, alerts).
    duck: Option<Ducker>,
    /// Also sent to the monitor bus (what the streamer hears locally).
    monitor: bool,
    scratch: Vec<f32>,
}

impl SourceState {
    fn new(resampler: Resampler, gain: f32) -> Self {
        Self {
            resampler,
            buffer: VecDeque::new(),
            gain,
            peak: 0.0,
            voice: None,
            duck: None,
            monitor: false,
            scratch: Vec::new(),
        }
    }

    /// Pulls up to `len` samples, runs the source's effects, returns them in `scratch`.
    fn pull(&mut self, len: usize, voice_active: bool) {
        let n = self.buffer.len().min(len);
        self.scratch.clear();
        let gain = self.gain;
        self.scratch
            .extend(self.buffer.drain(..n).map(|s| s * gain));
        if let Some(v) = &mut self.voice {
            if gain > 0.0 {
                v.process(&mut self.scratch);
            }
        }
        if let Some(d) = &mut self.duck {
            d.process(&mut self.scratch, voice_active);
        }
        let peak = self.scratch.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        self.peak = self.peak.max(peak);
    }
}

/// Master bus readings since the last [`Mixer::take_master`].
#[derive(Clone, Copy, Debug)]
pub struct MasterLevels {
    /// Output peak, dBFS.
    pub peak_db: f32,
    /// Short-term (3 s) loudness, LUFS.
    pub loudness_lufs: f32,
    /// Most limiter gain reduction, dB (0 when idle).
    pub limiter_db: f32,
    /// A voice-processed mic is open (someone is talking).
    pub voice_active: bool,
}

impl Default for MasterLevels {
    fn default() -> Self {
        Self {
            peak_db: f32::NEG_INFINITY,
            loudness_lufs: f32::NEG_INFINITY,
            limiter_db: 0.0,
            voice_active: false,
        }
    }
}

/// Mixes any number of sources into 48 kHz stereo.
pub struct Mixer {
    sources: HashMap<u64, SourceState>,
    limiter: Limiter,
    loudness: Loudness,
    master_peak: f32,
    voice_active: bool,
    /// Sum of monitored sources from the last [`Mixer::mix`], before the
    /// stream limiter. Empty when nothing is monitored.
    monitor: Vec<f32>,
    /// Upper bound on buffered audio per source, in frames. Older audio is dropped.
    max_latency_frames: usize,
}

impl Default for Mixer {
    fn default() -> Self {
        Self {
            sources: HashMap::new(),
            limiter: Limiter::default(),
            loudness: Loudness::default(),
            master_peak: 0.0,
            voice_active: false,
            monitor: Vec::new(),
            max_latency_frames: SAMPLE_RATE as usize / 5,
        }
    }
}

impl Mixer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds captured audio. Resets the source's resampler if its format changed.
    pub fn push(&mut self, source: u64, rate: u32, channels: usize, samples: &[f32]) {
        let st = self
            .sources
            .entry(source)
            .or_insert_with(|| SourceState::new(Resampler::new(rate, channels), 1.0));
        if st.resampler.in_rate != rate || st.resampler.in_channels != channels.max(1) {
            st.resampler = Resampler::new(rate, channels);
        }
        st.resampler.process(samples, &mut st.buffer);
        let max = self.max_latency_frames * CHANNELS;
        if st.buffer.len() > max {
            let excess = st.buffer.len() - max;
            st.buffer.drain(..excess);
        }
    }

    /// Sets linear gain (0 mutes).
    pub fn set_gain(&mut self, source: u64, gain: f32) {
        if let Some(st) = self.sources.get_mut(&source) {
            st.gain = gain;
        } else {
            self.sources.insert(
                source,
                SourceState::new(Resampler::new(SAMPLE_RATE, CHANNELS), gain),
            );
        }
    }

    /// Turns the voice chain (with its gate threshold in dBFS) and ducking on or off.
    pub fn set_effects(&mut self, source: u64, voice: Option<f32>, duck: bool) {
        let st = self
            .sources
            .entry(source)
            .or_insert_with(|| SourceState::new(Resampler::new(SAMPLE_RATE, CHANNELS), 1.0));
        match (voice, &mut st.voice) {
            (None, v) => *v = None,
            (Some(thr), Some(v)) => v.gate_threshold_db = thr,
            (Some(thr), v) => *v = Some(VoiceChain::new(thr)),
        }
        match (duck, st.duck.is_some()) {
            (true, false) => st.duck = Some(Ducker::default()),
            (false, true) => st.duck = None,
            _ => {}
        }
    }

    /// Sends a source to the monitor bus as well as the stream.
    pub fn set_monitor(&mut self, source: u64, on: bool) {
        self.sources
            .entry(source)
            .or_insert_with(|| SourceState::new(Resampler::new(SAMPLE_RATE, CHANNELS), 1.0))
            .monitor = on;
    }

    /// The monitor mix from the last [`Mixer::mix`] (same length), or `None`
    /// when no source is monitored.
    pub fn monitor_out(&self) -> Option<&[f32]> {
        (!self.monitor.is_empty()).then_some(&self.monitor[..])
    }

    pub fn remove(&mut self, source: u64) {
        self.sources.remove(&source);
    }

    /// Produces `frames` interleaved stereo frames, consuming buffered input.
    /// Voice sources are processed first so ducked sources know whether
    /// someone is talking; the sum then goes through the limiter.
    pub fn mix(&mut self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; frames * CHANNELS];
        let mut voice = false;
        let monitoring = self.sources.values().any(|s| s.monitor);
        self.monitor.clear();
        if monitoring {
            self.monitor.resize(out.len(), 0.0);
        }
        for ducked in [false, true] {
            for st in self
                .sources
                .values_mut()
                .filter(|s| s.duck.is_some() == ducked)
            {
                st.pull(out.len(), voice && ducked);
                if !ducked {
                    voice |= st.voice.as_ref().is_some_and(|v| v.is_open()) && st.gain > 0.0;
                }
                for (o, s) in out.iter_mut().zip(&st.scratch) {
                    *o += s;
                }
                if st.monitor {
                    for (o, s) in self.monitor.iter_mut().zip(&st.scratch) {
                        *o += s;
                    }
                }
            }
        }
        self.voice_active = voice;
        self.limiter.process(&mut out);
        for s in &mut out {
            *s = s.clamp(-1.0, 1.0);
        }
        self.loudness.process(&out);
        let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        self.master_peak = self.master_peak.max(peak);
        out
    }

    /// Master bus readings since the last call.
    pub fn take_master(&mut self) -> MasterLevels {
        MasterLevels {
            peak_db: 20.0 * std::mem::take(&mut self.master_peak).log10(),
            loudness_lufs: self.loudness.short_term(),
            limiter_db: self.limiter.take_reduction_db(),
            voice_active: self.voice_active,
        }
    }

    /// Peak level per source since the last call, in dBFS (-inf for silence).
    pub fn take_peaks(&mut self) -> Vec<(u64, f32)> {
        self.sources
            .iter_mut()
            .map(|(&id, st)| (id, 20.0 * std::mem::take(&mut st.peak).log10()))
            .collect()
    }
}

/// Converts float samples to signed 16-bit PCM bytes (little endian).
pub fn to_i16_le(samples: &[f32], out: &mut Vec<u8>) {
    out.reserve(samples.len() * 2);
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passthrough_and_mono_upmix() {
        let mut out = VecDeque::new();
        Resampler::new(48_000, 1).process(&[0.5, -0.5], &mut out);
        assert_eq!(out, [0.5, 0.5, -0.5, -0.5]);
    }

    #[test]
    fn resampling_preserves_duration_across_calls() {
        let mut r = Resampler::new(44_100, 2);
        let mut out = VecDeque::new();
        // One second of 44.1 kHz audio in 10 ms chunks.
        let chunk = vec![0.25f32; 441 * 2];
        for _ in 0..100 {
            r.process(&chunk, &mut out);
        }
        let frames = out.len() / 2;
        assert!((47_990..=48_010).contains(&frames), "{frames} frames");
        assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn mixes_with_gain_and_pads_silence() {
        let mut m = Mixer::new();
        m.push(1, 48_000, 2, &[0.25, 0.25, 0.25, 0.25]);
        m.push(2, 48_000, 2, &[0.125, 0.125]);
        m.set_gain(2, 2.0);
        let out = m.mix(3);
        assert_eq!(out, vec![0.5, 0.5, 0.25, 0.25, 0.0, 0.0]);
        let peaks: HashMap<u64, f32> = m.take_peaks().into_iter().collect();
        assert!((peaks[&1] - 20.0 * 0.25f32.log10()).abs() < 1e-4);
        assert_eq!(peaks[&2], 20.0 * 0.25f32.log10());
        assert!(m.take_peaks().iter().all(|(_, p)| *p == f32::NEG_INFINITY));
    }

    #[test]
    fn limits_hot_sum_and_ducks_music_under_voice() {
        let mut m = Mixer::new();
        // Two loud sources would sum past full scale: the limiter catches it.
        m.push(1, 48_000, 2, &vec![0.9; 960]);
        m.push(2, 48_000, 2, &vec![0.9; 960]);
        let out = m.mix(480);
        assert!(out.iter().all(|s| s.abs() <= 0.8913));
        assert!(m.take_master().limiter_db < -6.0);

        // Mic with the voice chain talking, music set to duck.
        let mut m = Mixer::new();
        m.set_effects(1, Some(-45.0), false);
        m.set_effects(2, None, true);
        for i in 0..50 {
            if i == 49 {
                m.take_peaks();
            }
            let voice: Vec<f32> = (0..960).map(|i| 0.3 * (i as f32 * 0.1).sin()).collect();
            m.push(1, 48_000, 2, &voice);
            m.push(2, 48_000, 2, &vec![0.1; 960]);
            m.mix(480);
        }
        assert!(m.take_master().voice_active);
        let peaks: HashMap<u64, f32> = m.take_peaks().into_iter().collect();
        assert!(peaks[&2] < -30.0, "music at {} dB", peaks[&2]);
    }

    #[test]
    fn monitor_bus_carries_only_monitored_sources() {
        let mut m = Mixer::new();
        m.push(1, 48_000, 2, &[0.25, 0.25]);
        m.push(2, 48_000, 2, &[0.5, 0.5]);
        m.mix(1);
        assert!(m.monitor_out().is_none());
        m.set_monitor(2, true);
        m.push(1, 48_000, 2, &[0.25, 0.25]);
        m.push(2, 48_000, 2, &[0.125, 0.125]);
        let out = m.mix(2);
        assert_eq!(out, vec![0.375, 0.375, 0.0, 0.0]);
        assert_eq!(m.monitor_out().unwrap(), &[0.125, 0.125, 0.0, 0.0]);
    }

    #[test]
    fn bounds_latency() {
        let mut m = Mixer::new();
        m.push(1, 48_000, 2, &vec![0.1; 48_000 * 2]);
        assert_eq!(
            m.sources[&1].buffer.len(),
            (SAMPLE_RATE as usize / 5) * CHANNELS
        );
    }

    #[test]
    fn i16_conversion_clamps() {
        let mut out = Vec::new();
        to_i16_le(&[1.5, -1.0, 0.0], &mut out);
        assert_eq!(out, [0xff, 0x7f, 0x01, 0x80, 0, 0]);
    }
}
