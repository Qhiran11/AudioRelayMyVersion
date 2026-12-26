//! Zero-Polling Passive mDNS Advertisement and Local Network Interface Classification
//! (USB RNDIS Tethering vs Wi-Fi LAN).

use std::net::{IpAddr, Ipv4Addr};
use std::process::Command;

use log::{info, warn};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use serde::Serialize;
use soundbridge_protocol::{DeviceIdentity, MDNS_SERVICE_TYPE};

#[derive(Debug, Clone, Serialize)]
pub struct LocalInterface {
    pub name: String,
    pub ip: String,
    pub is_usb_rndis: bool,
}

/// Detect whether an IPv4 address or Windows interface name belongs to an Android USB RNDIS adapter.
pub fn is_usb_rndis_interface(iface_name: &str, ip: Ipv4Addr) -> bool {
    let lower = iface_name.to_ascii_lowercase();
    let name_match = lower.contains("rndis")
        || lower.contains("remote ndis")
        || lower.contains("usb")
        || lower.contains("realme")
        || lower.contains("android");

    let octets = ip.octets();
    // Standard Android USB Tethering RNDIS subnets (192.168.42.x, 192.168.43.x, 192.168.44.x, 172.20.x.x)
    let subnet_match = (octets[0] == 192 && octets[1] == 168 && (42..=45).contains(&octets[2]))
        || (octets[0] == 192 && octets[1] == 168 && octets[2] == 137);

    name_match || subnet_match
}

/// Determine whether a peer IP address arrived over a USB RNDIS interface.
pub fn is_peer_on_usb_rndis(peer_ip: IpAddr) -> bool {
    let IpAddr::V4(v4) = peer_ip else {
        return false;
    };
    let p_oct = v4.octets();
    if p_oct[0] == 192 && p_oct[1] == 168 && (42..=45).contains(&p_oct[2]) {
        return true;
    }
    // Also cross-check against active RNDIS interfaces sharing the same /24 subnet
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if let IpAddr::V4(local_v4) = iface.ip() {
                if is_usb_rndis_interface(&iface.name, local_v4) {
                    let l_oct = local_v4.octets();
                    if l_oct[0] == p_oct[0] && l_oct[1] == p_oct[1] && l_oct[2] == p_oct[2] {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// List all usable local IPv4 addresses (excluding loopback & link-local 169.254.x.x).
pub fn list_local_interfaces() -> Vec<LocalInterface> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for iface in ifaces {
        if iface.is_loopback() {
            continue;
        }
        if let IpAddr::V4(v4) = iface.ip() {
            let oct = v4.octets();
            if oct[0] == 169 && oct[1] == 254 {
                continue; // skip APIPA link-local
            }
            if oct[0] == 127 {
                continue;
            }
            let is_usb = is_usb_rndis_interface(&iface.name, v4);
            out.push(LocalInterface {
                name: iface.name,
                ip: v4.to_string(),
                is_usb_rndis: is_usb,
            });
        }
    }
    // Sort USB RNDIS first, then standard 192.168/10.x LAN
    out.sort_by_key(|i| (!i.is_usb_rndis, i.ip.clone()));
    out
}

/// Passive mDNS service advertiser (zero active scanning, answers DNS-SD queries on demand).
pub struct MdnsAdvertiser {
    daemon: Option<ServiceDaemon>,
    fullname: Option<String>,
}

impl MdnsAdvertiser {
    pub fn start(identity: &DeviceIdentity, server_name: &str, udp_port: u16) -> Self {
        let daemon = match ServiceDaemon::new() {
            Ok(d) => d,
            Err(e) => {
                warn!("Could not start mDNS daemon (manual IP & USB still work): {e}");
                return Self {
                    daemon: None,
                    fullname: None,
                };
            }
        };

        let safe_host = server_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect::<String>();
        let host_label = if safe_host.is_empty() {
            "soundbridge-pc".to_string()
        } else {
            safe_host
        };
        let host_fqdn = format!("{host_label}.local.");
        let instance_name = format!("SoundBridge-{host_label}");

        let id_hex = identity.device_id_hex();
        let pk_hex = hex::encode(identity.public_key_bytes());
        let properties = [
            ("id", id_hex.as_str()),
            ("pk", pk_hex.as_str()),
            ("ver", "1"),
            ("name", server_name),
        ];

        let service_info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &instance_name,
            &host_fqdn,
            "",
            udp_port,
            &properties[..],
        )
        .map(|s| s.enable_addr_auto());

        match service_info {
            Ok(info) => {
                let fullname = info.get_fullname().to_string();
                if let Err(e) = daemon.register(info) {
                    warn!("Failed to register mDNS service: {e}");
                    return Self {
                        daemon: Some(daemon),
                        fullname: None,
                    };
                }
                info!("Passive mDNS advertising '{fullname}' on port {udp_port}");
                Self {
                    daemon: Some(daemon),
                    fullname: Some(fullname),
                }
            }
            Err(e) => {
                warn!("Invalid mDNS ServiceInfo: {e}");
                Self {
                    daemon: Some(daemon),
                    fullname: None,
                }
            }
        }
    }
}

impl Drop for MdnsAdvertiser {
    fn drop(&mut self) {
        if let (Some(daemon), Some(fullname)) = (self.daemon.as_ref(), self.fullname.as_ref()) {
            let _ = daemon.unregister(fullname);
        }
        if let Some(daemon) = self.daemon.take() {
            let _ = daemon.shutdown();
        }
    }
}

/// Launch an elevated PowerShell helper to assign Interface Metric 999 on all USB RNDIS adapters,
/// preventing Windows from hijacking laptop internet when Android USB Tethering is active.
pub fn run_usb_metric_protection() -> Result<String, String> {
    let ps_script = r#"
$adapters = Get-NetAdapter | Where-Object { $_.InterfaceDescription -match 'Remote NDIS|RNDIS|USB' -or $_.Name -match 'USB|RNDIS' }
if (-not $adapters) {
    Write-Output 'NO_RNDIS_FOUND'
    exit 0
}
foreach ($a in $adapters) {
    Set-NetIPInterface -InterfaceIndex $a.ifIndex -InterfaceMetric 999 -ErrorAction SilentlyContinue
    Remove-NetRoute -InterfaceIndex $a.ifIndex -DestinationPrefix '0.0.0.0/0' -Confirm:$false -ErrorAction SilentlyContinue
}
Write-Output 'PROTECTED'
"#;
    let encoded = ps_script.replace('\n', "; ").replace('\r', "");
    // Request UAC elevation cleanly only when the user explicitly clicks this button
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &format!(
                "Start-Process powershell.exe -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile','-Command',\"{}\"",
                encoded.replace('"', "\\\"")
            ),
        ])
        .status()
        .map_err(|e| format!("Failed to invoke PowerShell: {e}"))?;

    if status.success() {
        Ok("USB RNDIS Interface Metric set to 999 (laptop internet protected)".to_string())
    } else {
        Err("UAC cancelled or metric update failed".to_string())
    }
}
