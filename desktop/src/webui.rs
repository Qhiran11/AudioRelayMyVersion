//! On-Demand Localhost-Only HTTP Dashboard & Control API (`http://127.0.0.1:45881`).
//!
//! Uses `tiny_http` (~50 KB memory footprint) and embeds the single-file dashboard HTML into
//! the executable so the desktop daemon consumes 0 MB of browser/UI RAM while idle in the tray.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use log::{info, warn};
use qrcode::render::svg;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::audio::{list_render_devices, AudioController, AudioDeviceInfo};
use crate::autostart::{is_autostart_enabled, set_autostart_enabled};
use crate::config::TrustedClient;
use crate::discovery::{list_local_interfaces, run_usb_metric_protection, LocalInterface};
use crate::transport::{SharedRuntime, TelemetryState};

const DASHBOARD_HTML: &str = include_str!("../web-ui/index.html");

#[derive(Serialize)]
struct StatusPayload {
    server_name: String,
    device_id_hex: String,
    public_key_hex: String,
    udp_port: u16,
    autostart_enabled: bool,
    active_audio_device: String,
    preferred_audio_device: Option<String>,
    usb_prefer_pcm: bool,
    wifi_bitrate_kbps: u32,
    soft_limiter_enabled: bool,
    dtx_silence_enabled: bool,
    interfaces: Vec<LocalInterface>,
    audio_devices: Vec<AudioDeviceInfo>,
    trusted_clients: Vec<TrustedClient>,
    telemetry: TelemetryState,
    pair_uri: String,
    pair_qr_svg: String,
}

#[derive(Deserialize)]
struct SettingsPatch {
    preferred_audio_device: Option<String>,
    usb_prefer_pcm: Option<bool>,
    wifi_bitrate_kbps: Option<u32>,
    soft_limiter_enabled: Option<bool>,
    dtx_silence_enabled: Option<bool>,
    autostart_enabled: Option<bool>,
    audio_paused: Option<bool>,
}

#[derive(Deserialize)]
struct RevokeBody {
    device_id_hex: String,
}

pub fn spawn_webui_thread(
    rt: Arc<SharedRuntime>,
    audio_ctrl: Arc<AudioController>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("soundbridge-webui".to_string())
        .spawn(move || {
            let port = rt
                .config
                .lock()
                .map(|c| c.webui_port)
                .unwrap_or(soundbridge_protocol::DEFAULT_WEBUI_PORT);
            let bind = format!("127.0.0.1:{port}");
            let server = match Server::http(&bind) {
                Ok(s) => s,
                Err(e) => {
                    warn!("Failed to start local Web UI on {bind}: {e}");
                    return;
                }
            };
            info!("Localhost-only dashboard available at http://{bind}");

            while !rt.shutdown.load(Ordering::Acquire) {
                match server.recv_timeout(Duration::from_millis(250)) {
                    Ok(Some(req)) => handle_request(req, &rt, &audio_ctrl),
                    Ok(None) => {}
                    Err(e) => {
                        warn!("Web UI accept error: {e}");
                        break;
                    }
                }
            }
        })
        .expect("failed to spawn Web UI thread")
}

fn json_response(status: u16, body: String) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(body)
        .with_status_code(status)
        .with_header(
            Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..])
                .unwrap(),
        )
        .with_header(Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]).unwrap())
}

fn handle_request(mut req: Request, rt: &Arc<SharedRuntime>, audio_ctrl: &Arc<AudioController>) {
    let url = req.url().to_string();
    let method = req.method().clone();

    match (method, url.as_str()) {
        (Method::Get, "/") | (Method::Get, "/index.html") => {
            let resp = Response::from_string(DASHBOARD_HTML)
                .with_header(
                    Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..])
                        .unwrap(),
                )
                .with_header(Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]).unwrap());
            let _ = req.respond(resp);
        }

        (Method::Get, "/api/status") => {
            let payload = build_status_payload(rt, audio_ctrl);
            let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
            let _ = req.respond(json_response(200, json));
        }

        (Method::Post, "/api/pair/open") => {
            let pin = rt.open_pairing_window(300); // 5 minutes
            let _ = req.respond(json_response(
                200,
                format!(r#"{{"ok":true,"pin":"{pin}","expires_in":300}}"#),
            ));
        }

        (Method::Post, "/api/disconnect") => {
            rt.disconnect_requested.store(true, Ordering::Release);
            let _ = req.respond(json_response(200, r#"{"ok":true}"#.to_string()));
        }

        (Method::Post, "/api/settings") => {
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);
            match serde_json::from_str::<SettingsPatch>(&body) {
                Ok(patch) => {
                    if let Some(paused) = patch.audio_paused {
                        audio_ctrl.paused.store(paused, Ordering::Release);
                    }
                    if let Some(auto) = patch.autostart_enabled {
                        let _ = set_autostart_enabled(auto);
                    }
                    if let Ok(mut cfg) = rt.config.lock() {
                        if let Some(dev) = patch.preferred_audio_device {
                            let val = if dev.is_empty() || dev == "default" {
                                None
                            } else {
                                Some(dev)
                            };
                            cfg.preferred_audio_device = val.clone();
                            audio_ctrl.set_preferred_device(val);
                        }
                        if let Some(v) = patch.usb_prefer_pcm {
                            cfg.usb_prefer_pcm = v;
                            rt.encoder_dirty.store(true, Ordering::Release);
                        }
                        if let Some(v) = patch.wifi_bitrate_kbps {
                            cfg.wifi_bitrate_kbps = v.clamp(64, 256);
                            rt.encoder_dirty.store(true, Ordering::Release);
                        }
                        if let Some(v) = patch.soft_limiter_enabled {
                            cfg.soft_limiter_enabled = v;
                        }
                        if let Some(v) = patch.dtx_silence_enabled {
                            cfg.dtx_silence_enabled = v;
                        }
                        let _ = cfg.save();
                    }
                    let _ = req.respond(json_response(200, r#"{"ok":true}"#.to_string()));
                }
                Err(e) => {
                    let _ = req.respond(json_response(
                        400,
                        format!(r#"{{"ok":false,"error":"{e}"}}"#),
                    ));
                }
            }
        }

        (Method::Post, "/api/revoke") => {
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);
            if let Ok(parsed) = serde_json::from_str::<RevokeBody>(&body) {
                let removed = rt
                    .config
                    .lock()
                    .map(|mut c| c.revoke_client(&parsed.device_id_hex))
                    .unwrap_or(false);
                if removed {
                    rt.disconnect_requested.store(true, Ordering::Release);
                }
                let _ = req.respond(json_response(
                    200,
                    format!(r#"{{"ok":true,"removed":{removed}}}"#),
                ));
            } else {
                let _ = req.respond(json_response(400, r#"{"ok":false}"#.to_string()));
            }
        }

        (Method::Post, "/api/usb-metric-protect") => match run_usb_metric_protection() {
            Ok(msg) => {
                let _ = req.respond(json_response(
                    200,
                    serde_json::json!({ "ok": true, "message": msg }).to_string(),
                ));
            }
            Err(err) => {
                let _ = req.respond(json_response(
                    500,
                    serde_json::json!({ "ok": false, "error": err }).to_string(),
                ));
            }
        },

        _ => {
            let _ = req.respond(json_response(404, r#"{"error":"not found"}"#.to_string()));
        }
    }
}

fn build_status_payload(
    rt: &Arc<SharedRuntime>,
    audio_ctrl: &Arc<AudioController>,
) -> StatusPayload {
    let cfg = rt.config.lock().unwrap().clone();
    let telemetry = rt.telemetry.lock().unwrap().clone();
    let interfaces = list_local_interfaces();
    let audio_devices = list_render_devices();
    let pk_hex = hex::encode(rt.identity.public_key_bytes());

    let primary_host = interfaces
        .iter()
        .find(|i| !i.is_usb_rndis)
        .or_else(|| interfaces.first())
        .map(|i| i.ip.as_str())
        .unwrap_or("127.0.0.1");

    let (pair_uri, pair_qr_svg) = if !telemetry.pairing_pin.is_empty() {
        let safe_name = cfg.server_name.replace(' ', "_");
        let uri = format!(
            "soundbridge://pair?host={}&port={}&pk={}&pin={}&name={}",
            primary_host, cfg.udp_port, pk_hex, telemetry.pairing_pin, safe_name
        );
        let svg_str = QrCode::new(uri.as_bytes())
            .map(|code| {
                code.render::<svg::Color>()
                    .min_dimensions(200, 200)
                    .dark_color(svg::Color("#0f172a"))
                    .light_color(svg::Color("#ffffff"))
                    .build()
            })
            .unwrap_or_default();
        (uri, svg_str)
    } else {
        (String::new(), String::new())
    };

    StatusPayload {
        server_name: cfg.server_name,
        device_id_hex: rt.identity.device_id_hex(),
        public_key_hex: pk_hex,
        udp_port: cfg.udp_port,
        autostart_enabled: is_autostart_enabled(),
        active_audio_device: audio_ctrl.active_device(),
        preferred_audio_device: cfg.preferred_audio_device,
        usb_prefer_pcm: cfg.usb_prefer_pcm,
        wifi_bitrate_kbps: cfg.wifi_bitrate_kbps,
        soft_limiter_enabled: cfg.soft_limiter_enabled,
        dtx_silence_enabled: cfg.dtx_silence_enabled,
        interfaces,
        audio_devices,
        trusted_clients: cfg.trusted_clients,
        telemetry,
        pair_uri,
        pair_qr_svg,
    }
}
