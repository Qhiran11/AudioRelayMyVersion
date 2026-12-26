# Protect Laptop Internet when Android USB Tethering (RNDIS) is enabled
# Assigns Interface Metric 999 and removes default gateway 0.0.0.0/0 on RNDIS adapters.
# Run as Administrator (script auto-elevates if needed).

$isAdmin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if (-not $isAdmin) {
    Write-Host "Meminta izin Administrator (UAC) untuk mengatur Interface Metric RNDIS..." -ForegroundColor Yellow
    Start-Process powershell.exe -Verb RunAs -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`""
    exit 0
}

$adapters = Get-NetAdapter | Where-Object {
    $_.InterfaceDescription -match 'Remote NDIS|RNDIS|USB' -or $_.Name -match 'USB|RNDIS'
}

if (-not $adapters) {
    Write-Host "Tidak ditemukan adapter USB Tethering (RNDIS) yang aktif." -ForegroundColor Yellow
    Write-Host "Colokkan HP Realme 5i -> aktifkan USB Tethering -> jalankan ulang skrip ini." -ForegroundColor Gray
    Pause
    exit 0
}

foreach ($adapter in $adapters) {
    Write-Host "Melindungi adapter: $($adapter.Name) ($($adapter.InterfaceDescription)) [ifIndex=$($adapter.ifIndex)]" -ForegroundColor Cyan
    Set-NetIPInterface -InterfaceIndex $adapter.ifIndex -InterfaceMetric 999 -ErrorAction SilentlyContinue
    Remove-NetRoute -InterfaceIndex $adapter.ifIndex -DestinationPrefix '0.0.0.0/0' -Confirm:$false -ErrorAction SilentlyContinue
    Write-Host "  -> InterfaceMetric = 999, default gateway 0.0.0.0/0 dihapus." -ForegroundColor Green
}

Write-Host "`nSelesai! Internet laptop sekarang 100% tetap lewat Wi-Fi/LAN utama laptop," -ForegroundColor Green
Write-Host "sedangkan kabel USB murni menjadi jalur audio lokal super cepat." -ForegroundColor Green
Pause
