# JetMic

JetMic is a low-latency Android-to-desktop microphone bridge over USB.

The v1 architecture is intentionally modern and narrow:

- Android 14+ only.
- Microphone capture only.
- Android Open Accessory over USB; no TCP, Bluetooth, or codec fallback.
- Raw PCM, 48 kHz, mono, signed 16-bit samples.
- Rust shared protocol code.
- Desktop receiver in Rust with egui.

## Repository Layout

- `android/` - Android app shell and foreground microphone USB service.
- `android/native/` - Rust JNI/AAudio native library.
- `desktop/` - Rust egui desktop receiver.
- `crates/protocol/` - Shared binary packet protocol.
- `crates/ringbuf/` - Real-time-oriented overwrite ring buffer.

## Local Toolchain Notes

This repository expects Android SDK 36 and NDK 29. The checked-in Cargo config points at:

`C:/Users/Alex/AppData/Local/Android/Sdk/ndk/29.0.14206865`

Install the Android Rust target before building the native Android library:

```powershell
rustup target add aarch64-linux-android
```

Run shared Rust tests:

```powershell
cargo test -p jetmic-protocol -p jetmic-ringbuf
```

Run the desktop app:

```powershell
cargo run -p jetmic-desktop
```
