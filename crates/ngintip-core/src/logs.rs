//! Validating and filtering the app log, kept separate from the IPC layer because both
//! front ends write log lines and both need the same answer to "is this a level?".

/// The log levels the Logs view can filter on, as the `&'static str` [`proxy::Ctx::log`]
/// wants. Anything else is rejected rather than quietly stored.
pub fn log_level(level: &str) -> Option<&'static str> {
    ["error", "warn", "info", "debug"].into_iter().find(|l| *l == level)
}

/// Cut a string to at most `max` chars (not bytes, so a multi-byte char is never split).
pub fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((cut, _)) => s[..cut].to_string(),
        None => s.to_string(),
    }
}
