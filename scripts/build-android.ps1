# Cross-compile Rust Android Native Core (arm64-v8a) and Build SoundBridge Android APK
param(
    [ValidateSet("debug", "release")]
    [string]$BuildType = "release",
    [switch]$IncludeArmv7
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path $PSScriptRoot -Parent

# 1. Auto-detect Android SDK & latest installed NDK
$AndroidSdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME }
              elseif ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT }
              else { Join-Path $env:LOCALAPPDATA "Android\Sdk" }

if (-not (Test-Path $AndroidSdk)) {
    throw "Android SDK not found. Set ANDROID_HOME or install Android SDK."
}
$env:ANDROID_HOME = $AndroidSdk
$env:ANDROID_SDK_ROOT = $AndroidSdk

$NdkRoot = Get-ChildItem (Join-Path $AndroidSdk "ndk") -Directory | Sort-Object Name -Descending | Select-Object -First 1 -ExpandProperty FullName
if (-not $NdkRoot) {
    throw "Android NDK not found under $AndroidSdk\ndk"
}
$LlvmBin = Join-Path $NdkRoot "toolchains\llvm\prebuilt\windows-x86_64\bin"
Write-Host "Using Android SDK: $AndroidSdk" -ForegroundColor Cyan
Write-Host "Using Android NDK: $NdkRoot" -ForegroundColor Cyan

Push-Location $RepoRoot
try {
    $jniLibs = Join-Path $RepoRoot "android\app\app\src\main\jniLibs"

    # 2. Build arm64-v8a (Realme 5i — Qualcomm Snapdragon 665 64-bit)
    Write-Host "[1/3] Compiling soundbridge-android-core for aarch64-linux-android (arm64-v8a)..." -ForegroundColor Cyan
    $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = Join-Path $LlvmBin "aarch64-linux-android29-clang.cmd"
    $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_AR = Join-Path $LlvmBin "llvm-ar.exe"
    $env:CC_aarch64_linux_android = Join-Path $LlvmBin "aarch64-linux-android29-clang.cmd"

    cargo build --release --target aarch64-linux-android -p soundbridge-android-core
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $arm64Out = Join-Path $jniLibs "arm64-v8a"
    New-Item -ItemType Directory -Force -Path $arm64Out | Out-Null
    Copy-Item "target\aarch64-linux-android\release\libsoundbridge_core.so" (Join-Path $arm64Out "libsoundbridge_core.so") -Force
    $soSize = [Math]::Round((Get-Item (Join-Path $arm64Out "libsoundbridge_core.so")).Length / 1MB, 2)
    Write-Host "  -> arm64-v8a/libsoundbridge_core.so ($soSize MB)" -ForegroundColor Green

    # Optional 32-bit armeabi-v7a build
    if ($IncludeArmv7) {
        Write-Host "[1b/3] Compiling soundbridge-android-core for armv7-linux-androideabi (armeabi-v7a)..." -ForegroundColor Cyan
        $env:CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER = Join-Path $LlvmBin "armv7a-linux-androideabi29-clang.cmd"
        $env:CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_AR = Join-Path $LlvmBin "llvm-ar.exe"
        $env:CC_armv7_linux_androideabi = Join-Path $LlvmBin "armv7a-linux-androideabi29-clang.cmd"

        cargo build --release --target armv7-linux-androideabi -p soundbridge-android-core
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

        $arm32Out = Join-Path $jniLibs "armeabi-v7a"
        New-Item -ItemType Directory -Force -Path $arm32Out | Out-Null
        Copy-Item "target\armv7-linux-androideabi\release\libsoundbridge_core.so" (Join-Path $arm32Out "libsoundbridge_core.so") -Force
    }

    # 3. Build Android APK with Gradle
    Write-Host "[2/3] Building Android APK ($BuildType)..." -ForegroundColor Cyan
    Push-Location (Join-Path $RepoRoot "android\app")
    try {
        $gradleTask = if ($BuildType -eq "release") { "assembleRelease" } else { "assembleDebug" }
        if (Test-Path ".\gradlew.bat") {
            & .\gradlew.bat $gradleTask --no-daemon
        } else {
            $cachedGradle = Get-ChildItem "$env:USERPROFILE\.gradle\wrapper\dists\gradle-8.13-bin" -Recurse -Filter "gradle.bat" | Select-Object -First 1 -ExpandProperty FullName
            if (-not $cachedGradle) { throw "gradlew.bat not found and no cached Gradle 8.13 found." }
            & $cachedGradle $gradleTask --no-daemon
        }
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    } finally {
        Pop-Location
    }

    $apkDir = Join-Path $RepoRoot "android\app\app\build\outputs\apk\$BuildType"
    $apk = Get-ChildItem $apkDir -Filter "*.apk" | Select-Object -First 1
    if ($apk) {
        $distDir = Join-Path $RepoRoot "dist"
        New-Item -ItemType Directory -Force -Path $distDir | Out-Null
        $distApk = Join-Path $distDir "SoundBridge-v1.0.0-Realme5i.apk"
        Copy-Item $apk.FullName $distApk -Force
        $apkMb = [Math]::Round($apk.Length / 1MB, 2)
        Write-Host "[3/3] APK ready: $($apk.FullName) ($apkMb MB) -> copied to dist\SoundBridge-v1.0.0-Realme5i.apk" -ForegroundColor Green
    }
} finally {
    Pop-Location
}
