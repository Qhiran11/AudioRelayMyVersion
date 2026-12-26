//! Persistent configuration and trusted-peer storage in `%APPDATA%\SoundBridge\config.json`.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use soundbridge_protocol::{
    CodecId, DeviceIdentity, DEFAULT_UDP_PORT, DEFAULT_WEBUI_PORT,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedClient {
    pub device_id_hex: String,
    pub public_key_hex: String,
    pub name: String,
    pub paired_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopConfig {
    pub device_seed_hex: String,
    pub server_name: String,
    pub udp_port: u16,
    pub webui_port: u16,
    pub usb_prefer_pcm: bool,
    pub wifi_bitrate_kbps: u32,
    pub soft_limiter_enabled: bool,
    pub dtx_silence_enabled: bool,
    pub preferred_audio_device: Option<String>,
    pub trusted_clients: Vec<TrustedClient>,
}

impl DesktopConfig {
    pub fn config_dir() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("SoundBridge")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    pub fn load_or_create() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<Self>(&raw) {
                return cfg;
            }
        }
        let identity = DeviceIdentity::generate();
        let default_name = std::env::var("COMPUTERNAME")
            .unwrap_or_else(|_| "Windows-Laptop".to_string());
        let cfg = Self {
            device_seed_hex: hex::encode(identity.seed_bytes()),
            server_name: default_name,
            udp_port: DEFAULT_UDP_PORT,
            webui_port: DEFAULT_WEBUI_PORT,
            usb_prefer_pcm: true,
            wifi_bitrate_kbps: 128,
            soft_limiter_enabled: true,
            dtx_silence_enabled: true,
            preferred_audio_device: None,
            trusted_clients: Vec::new(),
        };
        let _ = cfg.save();
        cfg
    }

    /// Atomic write (`config.json.tmp` -> rename) to prevent corruption during sudden power loss.
    pub fn save(&self) -> std::io::Result<()> {
        let dir = Self::config_dir();
        fs::create_dir_all(&dir)?;
        let path = Self::config_path();
        let tmp = dir.join("config.json.tmp");
        let pretty = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp, pretty)?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn identity(&self) -> DeviceIdentity {
        let bytes = hex::decode(&self.device_seed_hex).unwrap_or_default();
        if bytes.len() == 32 {
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&bytes);
            DeviceIdentity::from_seed(seed)
        } else {
            DeviceIdentity::generate()
        }
    }

    pub fn upsert_trusted_client(
        &mut self,
        device_id: &[u8; 16],
        public_key: &[u8; 32],
        name: String,
    ) {
        let id_hex = hex::encode(device_id);
        let pk_hex = hex::encode(public_key);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(existing) = self
            .trusted_clients
            .iter_mut()
            .find(|c| c.device_id_hex == id_hex)
        {
            existing.public_key_hex = pk_hex;
            existing.name = name;
            existing.paired_at_unix = now;
        } else {
            self.trusted_clients.push(TrustedClient {
                device_id_hex: id_hex,
                public_key_hex: pk_hex,
                name,
                paired_at_unix: now,
            });
        }
        let _ = self.save();
    }

    pub fn find_trusted_client(&self, device_id: &[u8; 16]) -> Option<([u8; 32], String)> {
        let id_hex = hex::encode(device_id);
        let client = self
            .trusted_clients
            .iter()
            .find(|c| c.device_id_hex == id_hex)?;
        let pk_bytes = hex::decode(&client.public_key_hex).ok()?;
        if pk_bytes.len() != 32 {
            return None;
        }
        let mut pk = [0u8; 32];
        pk.copy_from_slice(&pk_bytes);
        Some((pk, client.name.clone()))
    }

    pub fn revoke_client(&mut self, device_id_hex: &str) -> bool {
        let before = self.trusted_clients.len();
        self.trusted_clients
            .retain(|c| c.device_id_hex != device_id_hex);
        let changed = self.trusted_clients.len() != before;
        if changed {
            let _ = self.save();
        }
        changed
    }

    pub fn usb_codec(&self) -> CodecId {
        if self.usb_prefer_pcm {
            CodecId::Pcm16
        } else {
            CodecId::Opus
        }
    }
}
