//! Windows WASAPI Event-Driven Loopback Capture with Silent Render Keepalive
//! and Automatic Device-Change / Sleep-Wake Recovery.
//!
//! Specifically designed for laptops with dead/silent built-in speakers whose Windows audio
//! driver remains healthy: captures directly from the default playback endpoint without
//! requiring any third-party virtual audio driver, while keeping the WASAPI clock alive during
//! silent stretches via a companion zero-amplitude render stream.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crossbeam_channel::Sender;
use log::{debug, error, info, warn};
use serde::Serialize;
use soundbridge_protocol::{CHANNELS, SAMPLE_RATE, USB_PCM_FRAME_SAMPLES};
use wasapi::{
    initialize_mta, DeviceEnumerator, DeviceEventCallbacks, Direction, SampleType, StreamMode,
    WaveFormat,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};

/// Canonical capture chunk: 5 ms @ 48 kHz stereo = 240 frames = 480 interleaved f32 samples.
pub const CAPTURE_CHUNK_FRAMES: usize = USB_PCM_FRAME_SAMPLES as usize;
pub const CAPTURE_CHUNK_SAMPLES: usize = CAPTURE_CHUNK_FRAMES * (CHANNELS as usize);

#[derive(Debug, Clone, Serialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Shared state controlling audio capture reinitialization & live status.
pub struct AudioController {
    pub preferred_device: Mutex<Option<String>>,
    pub active_device_name: Mutex<String>,
    pub paused: AtomicBool,
    pub need_reinit: AtomicBool,
    pub shutdown: AtomicBool,
}

impl AudioController {
    pub fn new(preferred_device: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            preferred_device: Mutex::new(preferred_device),
            active_device_name: Mutex::new("Initializing...".to_string()),
            paused: AtomicBool::new(false),
            need_reinit: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
        })
    }

    pub fn request_reinit(&self) {
        self.need_reinit.store(true, Ordering::Release);
    }

    pub fn set_preferred_device(&self, name: Option<String>) {
        if let Ok(mut guard) = self.preferred_device.lock() {
            *guard = name;
        }
        self.request_reinit();
    }

    pub fn active_device(&self) -> String {
        self.active_device_name
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

/// Enumerate active Windows audio render endpoints for the Web UI selector.
pub fn list_render_devices() -> Vec<AudioDeviceInfo> {
    let _ = initialize_mta();
    let Ok(enumerator) = DeviceEnumerator::new() else {
        return Vec::new();
    };
    let default_id = enumerator
        .get_default_device(Direction::Render)
        .ok()
        .and_then(|d| d.get_id().ok())
        .unwrap_or_default();

    let Ok(collection) = enumerator.get_device_collection(Direction::Render) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dev in (&collection).into_iter().flatten() {
        let id = dev.get_id().unwrap_or_default();
        let name = dev.get_friendlyname().unwrap_or_else(|_| "Unknown Audio Device".to_string());
        out.push(AudioDeviceInfo {
            is_default: id == default_id,
            id,
            name,
        });
    }
    out
}

/// Spawn the real-time WASAPI loopback capture thread with automatic recovery.
pub fn spawn_capture_thread(
    ctrl: Arc<AudioController>,
    audio_tx: Sender<Vec<f32>>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("soundbridge-wasapi-capture".to_string())
        .spawn(move || {
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            }
            let _ = initialize_mta();

            // Register device change notifications so external speakers / sleep-wake recover cleanly
            let _notif_guard = register_device_watcher(Arc::clone(&ctrl));

            while !ctrl.shutdown.load(Ordering::Acquire) {
                ctrl.need_reinit.store(false, Ordering::Release);
                if let Err(err) = run_capture_session(&ctrl, &audio_tx) {
                    warn!("WASAPI capture session ended: {err}");
                }
                if ctrl.shutdown.load(Ordering::Acquire) {
                    break;
                }
                // Brief cooldown before re-acquiring audio endpoint (handles Sleep/Wake gracefully)
                thread::sleep(Duration::from_millis(500));
            }
            info!("WASAPI capture thread exited cleanly");
        })
        .expect("failed to spawn WASAPI capture thread")
}

fn register_device_watcher(
    ctrl: Arc<AudioController>,
) -> Option<wasapi::DeviceEventRegistration> {
    let enumerator = DeviceEnumerator::new().ok()?;
    let mut callbacks = DeviceEventCallbacks::new();
    let c1 = Arc::clone(&ctrl);
    callbacks.set_default_device_callback(move |direction, _role, _id| {
        if direction == Direction::Render {
            info!("Windows default render device changed -> scheduling WASAPI reinit");
            c1.request_reinit();
        }
    });
    let c2 = Arc::clone(&ctrl);
    callbacks.set_device_state_callback(move |_id, _state| {
        debug!("Windows audio device state changed -> scheduling WASAPI reinit");
        c2.request_reinit();
    });
    enumerator.register_notification_callback(callbacks).ok()
}

fn select_target_device(
    enumerator: &DeviceEnumerator,
    preferred: Option<&str>,
) -> Result<wasapi::Device, String> {
    if let Some(target_name) = preferred {
        if !target_name.is_empty() && target_name != "default" {
            if let Ok(collection) = enumerator.get_device_collection(Direction::Render) {
                for dev in (&collection).into_iter().flatten() {
                    if let Ok(name) = dev.get_friendlyname() {
                        if name == target_name {
                            return Ok(dev);
                        }
                    }
                }
            }
            warn!("Preferred audio device '{target_name}' not found, falling back to default");
        }
    }
    enumerator
        .get_default_device(Direction::Render)
        .map_err(|e| format!("get_default_device failed: {e}"))
}

/// Companion zero-amplitude render thread keeping the WASAPI loopback clock active during silence.
fn spawn_silent_keepalive(
    device_id: String,
    stop_flag: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("soundbridge-wasapi-keepalive".to_string())
        .spawn(move || {
            let _ = initialize_mta();
            let Ok(enumerator) = DeviceEnumerator::new() else {
                return;
            };
            let device = enumerator
                .get_device(&device_id)
                .or_else(|_| enumerator.get_default_device(Direction::Render));
            let Ok(device) = device else {
                return;
            };
            let Ok(mut client) = device.get_iaudioclient() else {
                return;
            };
            let Ok(mix_fmt) = client.get_mixformat() else {
                return;
            };
            let (def_period, _) = client.get_device_period().unwrap_or((100_000, 100_000));
            let mode = StreamMode::EventsShared {
                autoconvert: false,
                buffer_duration_hns: def_period * 2,
            };
            if client
                .initialize_client(&mix_fmt, Direction::Render, mode, None)
                .is_err()
            {
                return;
            }
            let Ok(h_event) = client.set_get_eventhandle() else {
                return;
            };
            let Ok(render) = client.get_audiorenderclient() else {
                return;
            };
            let block_align = mix_fmt.get_blockalign() as usize;
            let _ = client.start_stream();

            let mut zeros = Vec::new();
            while !stop_flag.load(Ordering::Acquire) {
                if let Ok(avail) = client.get_available_space_in_frames() {
                    if avail > 0 {
                        let bytes = avail as usize * block_align;
                        if zeros.len() < bytes {
                            zeros.resize(bytes, 0u8);
                        }
                        if render
                            .write_to_device(&zeros[..bytes], None)
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                if h_event.wait_for_event(250).is_err() {
                    // Timeout is benign; check stop_flag
                    continue;
                }
            }
            let _ = client.stop_stream();
        })
        .expect("failed to spawn WASAPI keepalive thread")
}

fn run_capture_session(
    ctrl: &Arc<AudioController>,
    audio_tx: &Sender<Vec<f32>>,
) -> Result<(), String> {
    let enumerator =
        DeviceEnumerator::new().map_err(|e| format!("DeviceEnumerator failed: {e}"))?;
    let preferred = ctrl
        .preferred_device
        .lock()
        .ok()
        .and_then(|g| g.clone());
    let device = select_target_device(&enumerator, preferred.as_deref())?;
    let dev_name = device
        .get_friendlyname()
        .unwrap_or_else(|_| "Default Speaker".to_string());
    let dev_id = device.get_id().unwrap_or_default();

    if let Ok(mut guard) = ctrl.active_device_name.lock() {
        *guard = dev_name.clone();
    }
    info!("Starting WASAPI loopback on '{dev_name}' (48 kHz stereo float)");

    let mut audio_client = device
        .get_iaudioclient()
        .map_err(|e| format!("get_iaudioclient failed: {e}"))?;

    // Request 48 kHz 32-bit float stereo with Windows Audio Engine autoconvert
    let desired_format = WaveFormat::new(
        32,
        32,
        SampleType::Float,
        SAMPLE_RATE as usize,
        CHANNELS as usize,
        None,
    );
    let (_def_period, min_period) = audio_client
        .get_device_period()
        .unwrap_or((100_000, 30_000));

    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: min_period.max(50_000), // >= 5 ms
    };

    // Direction::Capture on a Direction::Render device automatically enables AUDCLNT_STREAMFLAGS_LOOPBACK
    audio_client
        .initialize_client(&desired_format, Direction::Capture, mode, None)
        .map_err(|e| format!("initialize_client loopback failed: {e}"))?;

    let h_event = audio_client
        .set_get_eventhandle()
        .map_err(|e| format!("set_get_eventhandle failed: {e}"))?;
    let capture_client = audio_client
        .get_audiocaptureclient()
        .map_err(|e| format!("get_audiocaptureclient failed: {e}"))?;

    let keepalive_stop = Arc::new(AtomicBool::new(false));
    let keepalive_handle = spawn_silent_keepalive(dev_id, Arc::clone(&keepalive_stop));

    audio_client
        .start_stream()
        .map_err(|e| format!("start_stream failed: {e}"))?;

    let bytes_per_chunk = CAPTURE_CHUNK_SAMPLES * std::mem::size_of::<f32>();
    let mut byte_queue: VecDeque<u8> = VecDeque::with_capacity(bytes_per_chunk * 16);
    let mut raw_chunk = vec![0u8; bytes_per_chunk];

    let result: Result<(), String> = loop {
        if ctrl.shutdown.load(Ordering::Acquire) || ctrl.need_reinit.load(Ordering::Acquire) {
            break Ok(());
        }

        // Wait up to 200ms for Windows event signal
        if let Err(e) = h_event.wait_for_event(200) {
            debug!("WASAPI event wait timeout/err: {e}");
        }

        if let Err(e) = capture_client.read_from_device_to_deque(&mut byte_queue) {
            error!("WASAPI read error: {e}");
            break Err(format!("read error: {e}"));
        }

        let is_paused = ctrl.paused.load(Ordering::Relaxed);
        while byte_queue.len() >= bytes_per_chunk {
            // Fast copy from VecDeque contiguous slices
            let (s1, s2) = byte_queue.as_slices();
            let first = s1.len().min(bytes_per_chunk);
            raw_chunk[..first].copy_from_slice(&s1[..first]);
            if first < bytes_per_chunk {
                raw_chunk[first..].copy_from_slice(&s2[..bytes_per_chunk - first]);
            }
            byte_queue.drain(..bytes_per_chunk);

            if is_paused {
                continue;
            }

            let mut samples = Vec::with_capacity(CAPTURE_CHUNK_SAMPLES);
            for b in raw_chunk.chunks_exact(4) {
                samples.push(f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            }
            // Non-blocking send: drop oldest/excess if transport is idle so audio thread never blocks
            let _ = audio_tx.try_send(samples);
        }
    };

    let _ = audio_client.stop_stream();
    keepalive_stop.store(true, Ordering::Release);
    let _ = keepalive_handle.join();
    result
}
