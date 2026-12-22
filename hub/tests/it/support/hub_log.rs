//! The hub's log as the tests read it. The subscriber is global to the program, so every test module
//! shares this one and every test's lines land in it: pick a line by something only that test
//! writes (a user, a phone's display name), never by its position or a bare count.

use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Default)]
pub struct HubLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for HubLog {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for HubLog {
    type Writer = HubLog;
    fn make_writer(&'a self) -> HubLog {
        self.clone()
    }
}

/// Starts the capture (once per program). Call it before the code whose lines the test reads.
pub fn hub_log() -> &'static HubLog {
    static LOG: OnceLock<HubLog> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = HubLog::default();
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(log.clone())
            .init();
        log
    })
}

/// Everything logged so far.
pub fn log_text() -> String {
    String::from_utf8_lossy(&hub_log().0.lock().unwrap()).into_owned()
}
