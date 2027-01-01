//! Monitor output: plays the monitor bus (sources marked "monitor") on a
//! playback device through that device's sound profile.
//!
//! The stream and recording never pass through here, so a profile only
//! changes what the streamer hears. When following the Windows default
//! output, the thread notices a switch (say, AirPods connecting) within a
//! second, reopens on the new device and swaps to its profile.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chimcast_core::SoundProfile;
use chimcast_media::audio::{CHANNELS, SAMPLE_RATE};
use chimcast_media::dsp::{OutputChain, ToneSettings};
use windows::core::HSTRING;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use crate::devices::{self, OutputDevice};
use crate::{mf, Result};

/// Where to play and the saved profiles, as set in the project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MonitorConfig {
    /// `None` follows the Windows default output.
    pub device_id: Option<String>,
    pub profiles: BTreeMap<String, SoundProfile>,
}

/// What the monitor is doing, for the UI.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorStatus {
    /// The device being played on (also tells the UI which profile to edit).
    pub device: Option<OutputDevice>,
    /// The Windows default output, for spotting echo loops with desktop audio.
    pub default_id: Option<String>,
    /// True if the device has no saved profile yet and uses the guessed preset.
    pub guessed: bool,
    pub error: Option<String>,
}

/// Buffered monitor audio is capped here; older audio is dropped so the
/// monitor never drifts behind.
const MAX_QUEUE_FRAMES: usize = SAMPLE_RATE as usize * 60 / 1000;
/// How full the device buffer is kept: low enough to hear yourself without a
/// noticeable delay, high enough not to crackle.
const TARGET_FRAMES: u32 = SAMPLE_RATE * 30 / 1000;

struct Inner {
    queue: Mutex<VecDeque<f32>>,
    config: Mutex<MonitorConfig>,
    status: Mutex<MonitorStatus>,
    stop: AtomicBool,
}

pub struct MonitorOutput {
    inner: Arc<Inner>,
    thread: Option<JoinHandle<()>>,
}

impl MonitorOutput {
    pub fn start(config: MonitorConfig) -> Self {
        let inner = Arc::new(Inner {
            queue: Mutex::new(VecDeque::new()),
            config: Mutex::new(config),
            status: Mutex::new(MonitorStatus {
                device: None,
                default_id: None,
                guessed: false,
                error: None,
            }),
            stop: AtomicBool::new(false),
        });
        let i = inner.clone();
        let thread = std::thread::Builder::new()
            .name("audio-monitor".into())
            .spawn(move || run(&i))
            .ok();
        Self { inner, thread }
    }

    /// Queues 48 kHz interleaved stereo from the mixer's monitor bus.
    pub fn push(&self, samples: &[f32]) {
        let mut q = self.inner.queue.lock().unwrap();
        q.extend(samples);
        let max = MAX_QUEUE_FRAMES * CHANNELS;
        if q.len() > max {
            let excess = q.len() - max;
            q.drain(..excess);
        }
    }

    /// Applies new settings; cheap when nothing changed.
    pub fn configure(&self, config: &MonitorConfig) {
        let mut c = self.inner.config.lock().unwrap();
        if *c != *config {
            *c = config.clone();
        }
    }

    pub fn status(&self) -> MonitorStatus {
        self.inner.status.lock().unwrap().clone()
    }
}

impl Drop for MonitorOutput {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn tone(p: &SoundProfile) -> ToneSettings {
    ToneSettings {
        volume_db: p.volume_db,
        bass_db: p.bass_db,
        voice_db: p.voice_db,
        treble_db: p.treble_db,
        low_cut_hz: p.low_cut_hz,
        balance: p.balance,
        crossfeed: p.crossfeed,
        night_mode: p.night_mode,
        mono: p.mono,
    }
}

/// The profile for `device`: the saved one, or the preset for its kind.
fn profile_for(config: &MonitorConfig, device: &OutputDevice) -> (SoundProfile, bool) {
    match config.profiles.get(&device.id) {
        Some(p) => (*p, false),
        None => (SoundProfile::preset(device.kind), true),
    }
}

fn run(inner: &Inner) {
    let _ = mf::startup();
    let mut chain = OutputChain::default();
    while !inner.stop.load(Ordering::Relaxed) {
        let wanted = inner.config.lock().unwrap().device_id.clone();
        let default = devices::default_output().ok();
        let result = open(wanted.as_deref()).and_then(|(client, render, device)| {
            {
                let mut st = inner.status.lock().unwrap();
                st.device = Some(device.clone());
                st.default_id = default.as_ref().map(|d| d.id.clone());
                st.error = None;
            }
            log::info!("monitor playing on {}", device.name);
            play(
                inner,
                &client,
                &render,
                &device,
                wanted.as_deref(),
                &mut chain,
            )
        });
        if let Err(e) = result {
            let msg = e.message();
            log::warn!("monitor output: {msg}");
            let mut st = inner.status.lock().unwrap();
            st.device = None;
            st.error = Some(msg);
            drop(st);
            // Device unplugged or busy: try again shortly.
            for _ in 0..20 {
                if inner.stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn open(device_id: Option<&str>) -> Result<(IAudioClient, IAudioRenderClient, OutputDevice)> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = match device_id {
            Some(id) => enumerator.GetDevice(&HSTRING::from(id))?,
            None => enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?,
        };
        let info = devices::describe_output(&device)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        // Hand Windows our own format (48 kHz float stereo) and let the audio
        // engine convert to whatever the device runs at.
        let block = (CHANNELS * 4) as u16;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * block as u32,
            nBlockAlign: block,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            // 60 ms buffer; we keep about half of it filled.
            600_000,
            0,
            &format,
            None,
        )?;
        let render: IAudioRenderClient = client.GetService()?;
        client.Start()?;
        Ok((client, render, info))
    }
}

/// Feeds the device until it fails, the config points elsewhere, or the
/// Windows default changes while following it. Returns `Ok` to reopen.
fn play(
    inner: &Inner,
    client: &IAudioClient,
    render: &IAudioRenderClient,
    device: &OutputDevice,
    wanted: Option<&str>,
    chain: &mut OutputChain,
) -> Result<()> {
    let buffer_frames = unsafe { client.GetBufferSize()? };
    let mut scratch = Vec::new();
    let mut last_check = Instant::now();
    // A fresh device starts with an empty queue so old audio doesn't burst out.
    inner.queue.lock().unwrap().clear();
    let result = loop {
        if inner.stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        let (profile, guessed) = {
            let config = inner.config.lock().unwrap();
            if config.device_id.as_deref() != wanted {
                break Ok(());
            }
            profile_for(&config, device)
        };
        chain.set(tone(&profile));
        if last_check.elapsed() >= Duration::from_secs(1) {
            last_check = Instant::now();
            let default = devices::default_output().ok().map(|d| d.id);
            let mut st = inner.status.lock().unwrap();
            st.guessed = guessed;
            let changed = st.default_id != default;
            st.default_id = default;
            drop(st);
            if wanted.is_none() && changed {
                break Ok(());
            }
        }

        let padding = unsafe { client.GetCurrentPadding()? };
        let room = TARGET_FRAMES.min(buffer_frames).saturating_sub(padding);
        if room > 0 {
            {
                let mut q = inner.queue.lock().unwrap();
                let n = (room as usize * CHANNELS).min(q.len());
                scratch.clear();
                scratch.extend(q.drain(..n));
            }
            // Top up with silence only when the device is about to run dry,
            // so a late chunk from the mixer doesn't become a gap.
            let frames = if scratch.len() / CHANNELS > 0 {
                scratch.len() / CHANNELS
            } else if padding < TARGET_FRAMES / 3 {
                scratch.resize(room as usize * CHANNELS, 0.0);
                room as usize
            } else {
                0
            };
            if frames > 0 {
                chain.process(&mut scratch[..frames * CHANNELS]);
                unsafe {
                    let data = render.GetBuffer(frames as u32)? as *mut f32;
                    std::ptr::copy_nonoverlapping(scratch.as_ptr(), data, frames * CHANNELS);
                    render.ReleaseBuffer(frames as u32, 0)?;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    unsafe {
        let _ = client.Stop();
    }
    result
}
