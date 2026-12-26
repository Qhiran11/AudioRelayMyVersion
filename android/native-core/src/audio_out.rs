//! Android 10 (API 29) Low-Latency AAudio Playback Engine (`libaaudio.so`).
//!
//! Designed specifically for Realme 5i (Snapdragon 665, Android 10 / Realme UI 1.0):
//! - Uses `AAUDIO_UNSPECIFIED` sample rate to secure the hardware Fast-Mixer path
//! - Zero memory allocations and zero blocking locks inside the real-time AAudio callback
//! - Automatic stream reconstruction on `AAUDIO_ERROR_DISCONNECTED` or manual restart
//!   triggered from Kotlin's `ACTION_HEADSET_PLUG` / `ACTION_AUDIO_BECOMING_NOISY` receiver

use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use log::{error, info, warn};
use ndk::audio::{
    AudioCallbackResult, AudioContentType, AudioDirection, AudioError, AudioFormat,
    AudioPerformanceMode, AudioSharingMode, AudioStream, AudioStreamBuilder, AudioUsage,
};

use crate::engine::AudioPlaybackConsumer;

/// Manages the lifecycle of Android's native `AAudioStream` with auto-recovery on audio route changes.
pub struct AAudioOutput {
    stop_flag: Arc<AtomicBool>,
    restart_flag: Arc<AtomicBool>,
    supervisor: Option<JoinHandle<()>>,
}

impl AAudioOutput {
    pub fn start(consumer: AudioPlaybackConsumer) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let restart_flag = Arc::new(AtomicBool::new(false));
        let shared_consumer = Arc::new(Mutex::new(consumer));

        let s_stop = Arc::clone(&stop_flag);
        let s_restart = Arc::clone(&restart_flag);
        let s_cons = Arc::clone(&shared_consumer);

        let supervisor = thread::Builder::new()
            .name("soundbridge-aaudio-sup".to_string())
            .spawn(move || {
                run_audio_supervisor(s_cons, s_stop, s_restart);
            })
            .expect("failed to spawn AAudio supervisor thread");

        Self {
            stop_flag,
            restart_flag,
            supervisor: Some(supervisor),
        }
    }

    /// Trigger an immediate safe rebuild of the AAudio stream (e.g., headset plug/unplug on Android 10).
    pub fn request_restart(&self) {
        self.restart_flag.store(true, Ordering::Release);
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.supervisor.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AAudioOutput {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_audio_supervisor(
    consumer: Arc<Mutex<AudioPlaybackConsumer>>,
    stop: Arc<AtomicBool>,
    restart: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Acquire) {
        restart.store(false, Ordering::Release);

        match open_and_start_stream(Arc::clone(&consumer), Arc::clone(&restart)) {
            Ok(stream) => {
                // Sleep cleanly until stop or audio-route disconnect/restart is requested (0% CPU)
                while !stop.load(Ordering::Acquire) && !restart.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(40));
                }
                let _ = stream.request_stop();
                drop(stream);
                if !stop.load(Ordering::Acquire) {
                    info!("AAudio stream closed for route change; rebuilding...");
                    thread::sleep(Duration::from_millis(80));
                }
            }
            Err(e) => {
                error!("Failed to open AAudio stream ({e:?}), retrying in 500ms...");
                for _ in 0..10 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
    info!("AAudio supervisor exited cleanly");
}

fn open_and_start_stream(
    consumer: Arc<Mutex<AudioPlaybackConsumer>>,
    restart_flag: Arc<AtomicBool>,
) -> ndk::audio::Result<AudioStream> {
    let cb_consumer = Arc::clone(&consumer);
    let err_restart = Arc::clone(&restart_flag);

    // Leave sample_rate UNSPECIFIED (0) so Android 10 picks the native Fast-Mixer hardware rate!
    let stream = AudioStreamBuilder::new()?
        .direction(AudioDirection::Output)
        .channel_count(2)
        .format(AudioFormat::PCM_Float)
        .performance_mode(AudioPerformanceMode::LowLatency)
        .sharing_mode(AudioSharingMode::Shared)
        .usage(AudioUsage::Media)
        .content_type(AudioContentType::Music)
        .data_callback(Box::new(move |stream, audio_data, num_frames| {
            let frames = num_frames.max(0) as usize;
            let sample_count = frames * 2;
            if sample_count == 0 || audio_data.is_null() {
                return AudioCallbackResult::Continue;
            }

            match stream.format() {
                AudioFormat::PCM_Float => {
                    let out = unsafe {
                        slice::from_raw_parts_mut(audio_data as *mut f32, sample_count)
                    };
                    if let Ok(mut guard) = cb_consumer.try_lock() {
                        guard.fill_stereo_f32(out);
                    } else {
                        out.fill(0.0);
                    }
                }
                AudioFormat::PCM_I16 => {
                    // Fallback if OEM Bluetooth/routing forces PCM_I16
                    let out_i16 = unsafe {
                        slice::from_raw_parts_mut(audio_data as *mut i16, sample_count)
                    };
                    let mut tmp = [0.0f32; 2048];
                    if let Ok(mut guard) = cb_consumer.try_lock() {
                        let mut offset = 0;
                        while offset < sample_count {
                            let chunk = (sample_count - offset).min(tmp.len());
                            guard.fill_stereo_f32(&mut tmp[..chunk]);
                            for i in 0..chunk {
                                out_i16[offset + i] =
                                    (tmp[i].clamp(-1.0, 1.0) * 32767.0) as i16;
                            }
                            offset += chunk;
                        }
                    } else {
                        out_i16.fill(0);
                    }
                }
                _ => {}
            }

            AudioCallbackResult::Continue
        }))
        .error_callback(Box::new(move |_stream, err: AudioError| {
            warn!("AAudio error_callback fired: {err:?} -> scheduling automatic rebuild");
            err_restart.store(true, Ordering::Release);
        }))
        .open_stream()?;

    let hw_rate = stream.sample_rate().max(8_000) as u32;
    let burst = stream.frames_per_burst().max(96);
    if let Ok(mut guard) = consumer.lock() {
        guard.set_output_sample_rate(hw_rate);
    }

    // Double-burst buffer size balances ultra-low latency (~8-12ms) with glitch resistance on Snapdragon 665
    let _ = stream.set_buffer_size_in_frames(burst * 2);

    info!(
        "AAudio opened: rate={} Hz, format={:?}, perf={:?}, sharing={:?}, burst={} frames, buf={} frames",
        hw_rate,
        stream.format(),
        stream.performance_mode(),
        stream.sharing_mode(),
        burst,
        stream.buffer_size_in_frames()
    );

    stream.request_start()?;
    Ok(stream)
}
