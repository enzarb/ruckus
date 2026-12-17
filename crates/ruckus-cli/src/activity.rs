//! Terminal activity reports (OSC 7501), so a host such as an enzarb sandbox can tell whether
//! ruckus is working, waiting for an answer, or idle.
//!
//! Off unless `RUCKUS_OSC7501=on` and stdout is a terminal. The payload is one state word and never
//! free text: hosts match known words anywhere in it.

use std::io::{self, IsTerminal, Write};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Working,
    Waiting,
    Done,
    Failed,
}

impl Activity {
    fn word(self) -> &'static str {
        match self {
            Activity::Working => "working",
            Activity::Waiting => "waiting",
            Activity::Done => "done",
            Activity::Failed => "failed",
        }
    }

    fn sequence(self) -> String {
        format!("\x1b]7501;{}\x07", self.word())
    }
}

pub struct ActivityReporter {
    enabled: bool,
    last: Mutex<Option<Activity>>,
}

impl ActivityReporter {
    pub fn from_env() -> Self {
        let on = std::env::var("RUCKUS_OSC7501").is_ok_and(|v| v.eq_ignore_ascii_case("on"));
        Self {
            enabled: on && io::stdout().is_terminal(),
            last: Mutex::new(None),
        }
    }

    /// Report `activity` if it differs from the last report.
    pub fn set(&self, activity: Activity) {
        if !self.enabled {
            return;
        }
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if *last == Some(activity) {
            return;
        }
        *last = Some(activity);
        let mut out = io::stdout().lock();
        let _ = out.write_all(activity.sequence().as_bytes());
        let _ = out.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_is_a_bare_state_word() {
        assert_eq!(Activity::Working.sequence(), "\x1b]7501;working\x07");
        assert_eq!(Activity::Waiting.sequence(), "\x1b]7501;waiting\x07");
    }
}
