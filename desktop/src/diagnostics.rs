use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn log(component: &str, message: impl AsRef<str>) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    eprintln!(
        "[{:>6}.{:03}] {:<10} {}",
        now.as_secs(),
        now.subsec_millis(),
        component,
        message.as_ref()
    );
}
