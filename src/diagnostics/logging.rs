use crate::config::types::{MeetingCaptureError, Result};
use std::path::Path;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;

const MAX_DAILY_LOG_FILES: usize = 14;

pub struct LoggingGuard {
    _file_guard: WorkerGuard,
}

/// Initializes daily rolling file logging in `logs_dir` (retaining up to 14 daily log files).
///
/// Returns `Ok(Some(LoggingGuard))` when this call installed the global subscriber,
/// or `Ok(None)` if a global subscriber was already registered (e.g., during tests).
pub fn init_logging(logs_dir: &Path) -> Result<Option<LoggingGuard>> {
    std::fs::create_dir_all(logs_dir)?;

    let file_appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("meeting_capture.log")
        .max_log_files(MAX_DAILY_LOG_FILES)
        .build(logs_dir)
        .map_err(|e| MeetingCaptureError::Config(format!("Failed to init log appender: {e}")))?;
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    let init_res = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(non_blocking)
        .with_ansi(false)
        .try_init();

    match init_res {
        Ok(()) => Ok(Some(LoggingGuard { _file_guard: guard })),
        Err(_) => {
            drop(guard);
            Ok(None)
        }
    }
}

/// Initializes lightweight test logging to the test writer; safe to call repeatedly.
pub fn init_test_logging() {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_test_writer()
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_logging_is_idempotent_in_tests() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("mc_log_test_{}_{}", std::process::id(), nanos));

        let g1 = init_logging(&dir).unwrap();
        let g2 = init_logging(&dir).unwrap();
        assert!(dir.exists());
        drop(g2);
        drop(g1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
