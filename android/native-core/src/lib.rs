//! SoundBridge Android Native Core (`libsoundbridge_core.so`).
//!
//! Exports JNI bindings consumed by the ultra-thin Kotlin shell while keeping 100% of
//! networking, ChaCha20 decryption, jitter buffering, Opus NEON decoding, and AAudio playback
//! strictly inside native Rust (zero JVM Garbage Collection pauses!).

pub mod engine;

#[cfg(target_os = "android")]
mod audio_out;
#[cfg(target_os = "android")]
mod jni_bridge;
