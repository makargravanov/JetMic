#[cfg(target_os = "android")]
mod android;

#[cfg(target_os = "android")]
pub use android::*;

#[cfg(not(target_os = "android"))]
#[unsafe(no_mangle)]
pub extern "C" fn jetmic_android_native_host_stub() {}
