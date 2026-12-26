//! Windows System Tray Daemon UI + Native Win32 Event Pump (0% idle CPU).

use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use log::{info, warn};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    QS_ALLINPUT, WM_POWERBROADCAST, WM_QUIT,
};

use crate::audio::AudioController;
use crate::autostart::{is_autostart_enabled, set_autostart_enabled};
use crate::discovery::run_usb_metric_protection;
use crate::transport::SharedRuntime;

/// Generate a crisp 32x32 RGBA sound-wave icon programmatically (zero external asset files!).
fn generate_tray_icon() -> Icon {
    const W: usize = 32;
    const H: usize = 32;
    let mut rgba = vec![0u8; W * H * 4];

    for y in 0..H {
        for x in 0..W {
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = (y * W + x) * 4;

            if dist <= 14.5 {
                // Deep emerald/teal circle badge
                rgba[idx] = 16;
                rgba[idx + 1] = 185;
                rgba[idx + 2] = 129;
                rgba[idx + 3] = 255;

                // White equalizer bars inside
                let bar = match x {
                    8..=10 => (12..=20).contains(&y),
                    13..=15 => (7..=25).contains(&y),
                    18..=20 => (10..=22).contains(&y),
                    23..=25 => (13..=19).contains(&y),
                    _ => false,
                };
                if bar {
                    rgba[idx] = 255;
                    rgba[idx + 1] = 255;
                    rgba[idx + 2] = 255;
                    rgba[idx + 3] = 255;
                }
            }
        }
    }
    Icon::from_rgba(rgba, W as u32, H as u32).expect("valid 32x32 RGBA tray icon")
}

fn open_dashboard_in_browser(port: u16) {
    let url = format!("http://127.0.0.1:{port}");
    let _ = Command::new("cmd")
        .args(["/C", "start", "", &url])
        .spawn();
}

/// Run the Windows System Tray event loop on the main thread until the user clicks Quit.
pub fn run_tray_loop(rt: Arc<SharedRuntime>, audio_ctrl: Arc<AudioController>) {
    let webui_port = rt
        .config
        .lock()
        .map(|c| c.webui_port)
        .unwrap_or(soundbridge_protocol::DEFAULT_WEBUI_PORT);

    let status_item = MenuItem::new("SoundBridge: Standby", false, None);
    let open_item = MenuItem::new("Open Dashboard & Pair QR", true, None);
    let pause_item = CheckMenuItem::new("Pause Audio Capture", true, false, None);
    let autostart_item = CheckMenuItem::new(
        "Start Automatically with Windows",
        true,
        is_autostart_enabled(),
        None,
    );
    let usb_metric_item = MenuItem::new("Protect Internet from USB Tethering", true, None);
    let quit_item = MenuItem::new("Quit SoundBridge", true, None);

    let menu = Menu::new();
    let _ = menu.append(&status_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&open_item);
    let _ = menu.append(&pause_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&autostart_item);
    let _ = menu.append(&usb_metric_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&quit_item);

    let tray = match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("SoundBridge Audio Relay — Standby")
        .with_icon(generate_tray_icon())
        .build()
    {
        Ok(t) => t,
        Err(e) => {
            warn!("Failed to create tray icon ({e}); running headless fallback loop");
            while !rt.shutdown.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(500));
            }
            return;
        }
    };

    let open_id = open_item.id().clone();
    let pause_id = pause_item.id().clone();
    let autostart_id = autostart_item.id().clone();
    let usb_metric_id = usb_metric_item.id().clone();
    let quit_id = quit_item.id().clone();

    let mut last_status_refresh = Instant::now();
    let mut last_label = String::new();

    info!("System tray ready (right-click icon or open http://127.0.0.1:{webui_port})");

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while !rt.shutdown.load(Ordering::Acquire) {
            // Sleep efficiently in kernel waiting for Win32 UI events or 500ms tick (0% CPU!)
            MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 500, QS_ALLINPUT);

            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    rt.shutdown.store(true, Ordering::Release);
                    break;
                }
                if msg.message == WM_POWERBROADCAST {
                    // System resumed from Sleep / Hibernate -> reinitialize WASAPI loopback cleanly!
                    info!("Windows power event received -> triggering WASAPI auto-recovery");
                    audio_ctrl.request_reinit();
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // Handle menu item clicks
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                if ev.id == open_id {
                    open_dashboard_in_browser(webui_port);
                } else if ev.id == pause_id {
                    let paused = pause_item.is_checked();
                    audio_ctrl.paused.store(paused, Ordering::Release);
                } else if ev.id == autostart_id {
                    let target = autostart_item.is_checked();
                    if let Err(e) = set_autostart_enabled(target) {
                        warn!("Auto-start toggle failed: {e}");
                        autostart_item.set_checked(is_autostart_enabled());
                    }
                } else if ev.id == usb_metric_id {
                    std::thread::spawn(|| {
                        let _ = run_usb_metric_protection();
                    });
                } else if ev.id == quit_id {
                    info!("Quit requested from system tray");
                    rt.shutdown.store(true, Ordering::Release);
                    audio_ctrl.shutdown.store(true, Ordering::Release);
                }
            }

            // Left double-click on tray icon opens the local dashboard
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                if matches!(ev, TrayIconEvent::DoubleClick { .. }) {
                    open_dashboard_in_browser(webui_port);
                }
            }

            // Update tray tooltip & status text when connection state changes
            if last_status_refresh.elapsed() >= Duration::from_secs(1) {
                last_status_refresh = Instant::now();
                let label = rt
                    .telemetry
                    .lock()
                    .map(|t| {
                        if t.connected {
                            format!(
                                "Connected: {} ({} · {})",
                                t.client_name, t.transport, t.codec
                            )
                        } else {
                            "SoundBridge: Standby (Waiting for Realme 5i)".to_string()
                        }
                    })
                    .unwrap_or_else(|_| "SoundBridge".to_string());

                if label != last_label {
                    status_item.set_text(&label);
                    let _ = tray.set_tooltip(Some(&label));
                    last_label = label;
                }
            }
        }
    }
}
