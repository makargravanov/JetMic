mod app;
mod audio;
mod transport;

use anyhow::Result;

fn main() -> Result<()> {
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
