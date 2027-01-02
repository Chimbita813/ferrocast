//! Webcam capture through the Media Foundation source reader.
//!
//! The reader converts whatever the camera produces (usually NV12 or MJPEG)
//! to RGB32, and each frame is uploaded into a texture the compositor samples.
//!
//! Focus goes through the camera's `IAMCameraControl`: many webcams (Logitech
//! in particular) have autofocus that settles on the wrong distance and stays
//! blurry until the camera is reopened, so the user can lock it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{Interface, HSTRING};
use windows::Win32::Graphics::Direct3D11::D3D11_BOX;
use windows::Win32::Media::DirectShow::{
    CameraControl_Flags_Auto, CameraControl_Flags_Manual, CameraControl_Focus, IAMCameraControl,
};
use windows::Win32::Media::MediaFoundation::*;

use crate::capture::{Frame, FrameSlot};
use crate::d3d::Device;
use crate::{mf, Result};

pub struct Webcam {
    latest: FrameSlot,
    control: Arc<Mutex<Control>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// The camera's focus motor range, as the driver reports it.
#[derive(Clone, Copy, Debug)]
pub struct FocusRange {
    pub min: i32,
    pub max: i32,
    pub step: i32,
}

/// What the camera is doing, for the properties panel.
#[derive(Clone, Debug, Default)]
pub struct WebcamInfo {
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    /// `None` if the camera has no adjustable focus.
    pub focus_range: Option<FocusRange>,
    /// True while a "focus now" is running.
    pub focusing: bool,
}

#[derive(Default)]
struct Control {
    info: WebcamInfo,
    /// Wanted focus: `None` is autofocus, `Some` a locked position.
    want: Option<i32>,
    /// What was last sent to the camera (outer `None`: nothing yet).
    applied: Option<Option<i32>>,
    /// Set by `focus_now`; the thread starts a one-shot autofocus.
    focus_now: bool,
    /// When the running one-shot autofocus is read back and locked.
    lock_at: Option<Instant>,
    /// Position a finished "focus now" locked at, for the project to save.
    locked: Option<i32>,
}

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
/// How long the camera gets to find focus before "focus now" locks it.
const FOCUS_SETTLE: Duration = Duration::from_millis(2500);

/// Native modes up to 1080p, best first: >= 30 fps (29.97 counts), then the
/// most pixels, then the higher frame rate.
fn native_types(reader: &IMFSourceReader) -> Vec<(IMFMediaType, u32, u32, f32)> {
    let mut all = Vec::new();
    for i in 0.. {
        let Ok(t) = (unsafe { reader.GetNativeMediaType(STREAM, i) }) else {
            break;
        };
        let Ok((w, h)) = mf::get_pair(&t.clone().into(), &MF_MT_FRAME_SIZE) else {
            continue;
        };
        let (num, den) = mf::get_pair(&t.clone().into(), &MF_MT_FRAME_RATE).unwrap_or((30, 1));
        if w * h > 1920 * 1080 {
            continue;
        }
        all.push((t, w, h, num as f32 / den.max(1) as f32));
    }
    let key = |&(_, w, h, fps): &(IMFMediaType, u32, u32, f32)| {
        (fps >= 29.0, w as u64 * h as u64, (fps * 100.0) as u32)
    };
    all.sort_by_key(|a| std::cmp::Reverse(key(a)));
    all
}

fn open(device_id: &str) -> Result<(IMFSourceReader, Option<IAMCameraControl>, WebcamInfo)> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.unwrap();
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        attrs.SetString(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            &HSTRING::from(device_id),
        )?;
        let source = MFCreateDeviceSource(&attrs)?;

        let mut reader_attrs = None;
        MFCreateAttributes(&mut reader_attrs, 1)?;
        let reader_attrs = reader_attrs.unwrap();
        reader_attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, &reader_attrs)?;

        // A mode can be refused (e.g. while another app shares the camera):
        // fall through to the next best one instead of giving up.
        for (native, w, h, fps) in native_types(&reader) {
            match reader.SetCurrentMediaType(STREAM, None, &native) {
                Ok(()) => break,
                Err(e) => log::warn!("webcam refused {w}x{h} @ {fps:.2} fps: {e}"),
            }
        }
        let current = reader.GetCurrentMediaType(STREAM)?;
        let (w, h) = mf::get_pair(&current.clone().into(), &MF_MT_FRAME_SIZE)?;
        let (num, den) =
            mf::get_pair(&current.clone().into(), &MF_MT_FRAME_RATE).unwrap_or((30, 1));
        let fps = num as f32 / den.max(1) as f32;
        log::info!("webcam opened at {w}x{h} @ {fps:.2} fps");
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        mf::set_pair(&out.clone().into(), &MF_MT_FRAME_SIZE, w, h)?;
        reader.SetCurrentMediaType(STREAM, None, &out)?;

        let camera = source.cast::<IAMCameraControl>().ok();
        let focus_range = camera.as_ref().and_then(|c| {
            let (mut min, mut max, mut step, mut default, mut caps) = (0, 0, 0, 0, 0);
            c.GetRange(
                CameraControl_Focus.0,
                &mut min,
                &mut max,
                &mut step,
                &mut default,
                &mut caps,
            )
            .ok()?;
            let manual = caps & CameraControl_Flags_Manual.0 != 0;
            (manual && max > min).then_some(FocusRange {
                min,
                max,
                step: step.max(1),
            })
        });
        match focus_range {
            Some(r) => log::info!("webcam focus range {}..{} step {}", r.min, r.max, r.step),
            None => log::info!("webcam has no adjustable focus"),
        }
        let info = WebcamInfo {
            width: w,
            height: h,
            fps,
            focus_range,
            focusing: false,
        };
        Ok((reader, camera.filter(|_| focus_range.is_some()), info))
    }
}

fn current_focus(camera: &IAMCameraControl) -> Option<i32> {
    let (mut value, mut flags) = (0, 0);
    unsafe { camera.Get(CameraControl_Focus.0, &mut value, &mut flags) }.ok()?;
    Some(value)
}

fn set_focus(camera: &IAMCameraControl, focus: Option<i32>) {
    let result = unsafe {
        match focus {
            Some(v) => camera.Set(CameraControl_Focus.0, v, CameraControl_Flags_Manual.0),
            None => {
                // Some cameras only start a new search when autofocus is
                // switched on from manual.
                let now = current_focus(camera).unwrap_or(0);
                let _ = camera.Set(CameraControl_Focus.0, now, CameraControl_Flags_Manual.0);
                camera.Set(CameraControl_Focus.0, now, CameraControl_Flags_Auto.0)
            }
        }
    };
    if let Err(e) = result {
        log::warn!("webcam focus {focus:?}: {e}");
    }
}

/// Applies focus changes between frames, on the thread that owns the camera.
fn update_focus(camera: &IAMCameraControl, control: &Mutex<Control>) {
    let mut c = control.lock().unwrap();
    if std::mem::take(&mut c.focus_now) {
        set_focus(camera, None);
        c.lock_at = Some(Instant::now() + FOCUS_SETTLE);
        c.info.focusing = true;
        c.applied = None;
        return;
    }
    if let Some(at) = c.lock_at {
        if Instant::now() < at {
            return;
        }
        c.lock_at = None;
        c.info.focusing = false;
        if let Some(v) = current_focus(camera) {
            set_focus(camera, Some(v));
            log::info!("webcam focus locked at {v}");
            c.want = Some(v);
            c.applied = Some(Some(v));
            c.locked = Some(v);
        }
        return;
    }
    if c.applied != Some(c.want) {
        set_focus(camera, c.want);
        c.applied = Some(c.want);
    }
}

impl Webcam {
    pub fn start(device: &Device, device_id: &str, focus: Option<i32>) -> Result<Self> {
        let latest: FrameSlot = Default::default();
        let control = Arc::new(Mutex::new(Control {
            want: focus,
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = {
            let device = device.clone();
            let device_id = device_id.to_string();
            let latest = latest.clone();
            let control = control.clone();
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("webcam".into())
                .spawn(move || {
                    let _ = mf::startup();
                    let (reader, camera, info) = match open(&device_id) {
                        Ok((reader, camera, info)) => {
                            control.lock().unwrap().info = info.clone();
                            let _ = ready_tx.send(Ok(()));
                            (reader, camera, info)
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    let (w, h) = (info.width, info.height);
                    let frame = match Frame::new(&device, w, h) {
                        Ok(f) => f,
                        Err(e) => {
                            log::error!("webcam texture: {e}");
                            return;
                        }
                    };
                    let mut rows = vec![0u8; (w * h * 4) as usize];
                    while !stop.load(Ordering::Relaxed) {
                        if let Some(camera) = &camera {
                            update_focus(camera, &control);
                        }
                        if let Err(e) = read_one(&reader, &device, &frame, &latest, &mut rows, w, h)
                        {
                            log::warn!("webcam read failed: {e}");
                            break;
                        }
                    }
                })
                .map_err(|e| {
                    windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.to_string())
                })?
        };
        ready_rx.recv().unwrap_or_else(|_| {
            Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "webcam thread died",
            ))
        })?;
        Ok(Self {
            latest,
            control,
            stop,
            thread: Some(thread),
        })
    }

    pub fn frames(&self) -> FrameSlot {
        self.latest.clone()
    }

    pub fn info(&self) -> WebcamInfo {
        self.control.lock().unwrap().info.clone()
    }

    /// `None` turns autofocus on; `Some` locks focus at that position.
    pub fn set_focus(&self, focus: Option<i32>) {
        let mut c = self.control.lock().unwrap();
        if c.lock_at.is_none() {
            c.want = focus;
        }
    }

    /// Lets the camera autofocus once, then locks where it landed.
    pub fn focus_now(&self) {
        self.control.lock().unwrap().focus_now = true;
    }

    /// The position a finished `focus_now` locked at, once.
    pub fn take_locked_focus(&self) -> Option<i32> {
        self.control.lock().unwrap().locked.take()
    }
}

fn read_one(
    reader: &IMFSourceReader,
    device: &Device,
    frame: &Frame,
    latest: &FrameSlot,
    rows: &mut [u8],
    w: u32,
    h: u32,
) -> Result<()> {
    unsafe {
        let mut flags = 0u32;
        let mut sample = None;
        reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))?;
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "camera stopped",
            ));
        }
        let Some(sample) = sample else { return Ok(()) };
        let buffer = sample.GetBufferByIndex(0)?;
        let row_bytes = (w * 4) as usize;
        // IMF2DBuffer gives the real pitch (RGB32 is often bottom-up, i.e. negative pitch).
        if let Ok(b2d) = windows::core::Interface::cast::<IMF2DBuffer>(&buffer) {
            let mut scan0 = std::ptr::null_mut();
            let mut pitch = 0i32;
            b2d.Lock2D(&mut scan0, &mut pitch)?;
            for y in 0..h as usize {
                let src = scan0.offset(y as isize * pitch as isize);
                std::ptr::copy_nonoverlapping(src, rows[y * row_bytes..].as_mut_ptr(), row_bytes);
            }
            b2d.Unlock2D()?;
        } else {
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let n = (len as usize).min(rows.len());
            std::ptr::copy_nonoverlapping(ptr, rows.as_mut_ptr(), n);
            buffer.Unlock()?;
        }
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: w,
            bottom: h,
            back: 1,
        };
        device.context.UpdateSubresource(
            &frame.texture,
            0,
            Some(&region),
            rows.as_ptr() as *const _,
            row_bytes as u32,
            0,
        );
        let mut slot = latest.lock().unwrap();
        if slot.is_none() {
            *slot = Some(frame.clone());
        }
        Ok(())
    }
}

impl Drop for Webcam {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
