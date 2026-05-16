mod app;
mod audio;
mod diagnostics;
mod transport;

use anyhow::Result;

fn main() -> Result<()> {
    rusb::set_log_level(rusb::LogLevel::Debug);
    diagnostics::log(
        "main",
        format!(
            "JetMic desktop starting; args={:?}",
            std::env::args().collect::<Vec<_>>()
        ),
    );
    if std::env::args().any(|arg| arg == "--probe-usb") {
        return transport::probe_usb();
    }
    if std::env::args().any(|arg| arg == "--list-audio-devices") {
        return audio::list_audio_devices();
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([900.0, 560.0])
            .with_min_inner_size([720.0, 440.0])
            .with_title("JetMic"),
        ..Default::default()
    };

    eframe::run_native(
        "JetMic",
        options,
        Box::new(|creation_context| Ok(Box::new(app::JetMicApp::new(creation_context)))),
    )
    .map_err(|err| anyhow::anyhow!(err.to_string()))
}
