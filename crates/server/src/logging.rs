//! Logging: `tracing` to stderr, filtered by `--log` / `UNIWRT_LOG` (`EnvFilter` syntax), and
//! the same lines, without colors, into the controller's log tail ([`tail`]) for the support
//! bundle (D-144). A global panic hook logs every panic with its thread and location through
//! `tracing`, then lets the default hook print it as before.

use std::{
    io::{self, IsTerminal as _},
    sync::OnceLock,
};

use anyhow::{Context as _, anyhow};
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt as _, util::SubscriberInitExt as _};
use uniwrt_api::LogTail;

static TAIL: OnceLock<LogTail> = OnceLock::new();

/// The log tail, once [`init`] installed the logger.
pub(crate) fn tail() -> Option<LogTail> {
    TAIL.get().cloned()
}

/// Writes into the tail.
struct TailWriter(LogTail);

impl io::Write for TailWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn init(filter: &str) -> anyhow::Result<()> {
    let filter =
        EnvFilter::try_new(filter).with_context(|| format!("invalid log filter {filter:?}"))?;
    let tail = LogTail::new();
    let ring = tail.clone();
    tracing_subscriber::registry()
        .with(filter)
        .with(
            fmt::layer()
                .with_writer(io::stderr)
                .with_ansi(io::stderr().is_terminal()),
        )
        .with(
            fmt::layer()
                .with_ansi(false)
                .with_writer(move || TailWriter(ring.clone())),
        )
        .try_init()
        .map_err(|err| anyhow!("cannot install the logger: {err}"))?;
    let _ = TAIL.set(tail);
    Ok(())
}

/// Logs panics through `tracing`, so they also reach the support bundle's log tail, while
/// keeping the default hook's report on stderr. Call once before any work that may panic; the
/// subscriber may be installed later (the hook resolves it when a panic happens).
pub(crate) fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_owned();
        let location = info
            .location()
            .map_or_else(|| "unknown location".to_owned(), ToString::to_string);
        let message = panic_message(info.payload());
        tracing::error!(
            thread = %thread,
            location = %location,
            panic = %message,
            "panic"
        );
        previous(info);
    }));
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::panic_message;

    #[test]
    fn panic_messages_read_str_and_string_payloads() {
        assert_eq!(panic_message(&"boom"), "boom");
        assert_eq!(panic_message(&String::from("owned boom")), "owned boom");
        assert_eq!(panic_message(&42u32), "non-string panic payload");
    }
}
