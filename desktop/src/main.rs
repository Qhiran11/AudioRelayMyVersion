//! SoundBridge Desktop Daemon (Windows)
//!
//! Launches quietly into the Windows System Tray (zero permanently open browser/GUI window),
//! captures system playback via WASAPI Event-Driven Loopback + Silent Render Keepalive,
//! advertises passively via mDNS, and streams encrypted low-latency audio over USB RNDIS or Wi-Fi LAN.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod autostart;
mod config;
mod discovery;
mod transport;
mod tray;
mod webui;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use crossbeam_channel::bounded;
use log::info;

use crate::audio::{spawn_capture_thread, AudioController};
use crate::config::DesktopConfig;
use crate::discovery::MdnsAdvertiser;
use crate::transport::{spawn_transport_thread, SharedRuntime};
use crate::tray::run_tray_loop;
use crate::webui::spawn_webui_thread;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let headless = std::env::args().any(|a| a == "--headless");
    let config = DesktopConfig::load_or_create();
    let preferred_dev = config.preferred_audio_device.clone();
    let server_name = config.server_name.clone();
    let udp_port = config.udp_port;
    let webui_port = config.webui_port;

    info!(
        "Starting SoundBridge Desktop v{} ('{}', UDP={}, WebUI=127.0.0.1:{})",
        env!("CARGO_PKG_VERSION"),
        server_name,
        udp_port,
        webui_port
    );

    let rt = SharedRuntime::new(config);
    let audio_ctrl = AudioController::new(preferred_dev);

    // Bounded lock-free channel (~80ms max capacity) between WASAPI capture and UDP sender
    let (audio_tx, audio_rx) = bounded::<Vec<f32>>(16);

    // Start passive mDNS advertisement (zero polling)
    let _mdns = MdnsAdvertiser::start(&rt.identity, &server_name, udp_port);

    // Start real-time WASAPI loopback capture thread
    let capture_handle = spawn_capture_thread(Arc::clone(&audio_ctrl), audio_tx);

    // Start unified hybrid UDP transport (USB RNDIS + Wi-Fi LAN)
    let transport_handle =
        spawn_transport_thread(Arc::clone(&rt), audio_rx, Arc::clone(&audio_ctrl));

    // Start lightweight localhost-only Web UI (on-demand)
    let webui_handle = spawn_webui_thread(Arc::clone(&rt), Arc::clone(&audio_ctrl));

    if headless {
        info!("Running in --headless mode (Ctrl+C to exit)");
        while !rt.shutdown.load(Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    } else {
        // Main thread hosts Windows System Tray + Win32 message pump
        run_tray_loop(Arc::clone(&rt), Arc::clone(&audio_ctrl));
    }

    // Graceful teardown
    rt.shutdown.store(true, Ordering::Release);
    audio_ctrl.shutdown.store(true, Ordering::Release);
    let _ = capture_handle.join();
    let _ = transport_handle.join();
    let _ = webui_handle.join();
    info!("SoundBridge Desktop stopped cleanly");
}
