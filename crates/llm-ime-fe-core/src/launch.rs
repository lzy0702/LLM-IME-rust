pub const BACKEND_IMAGE_NAME: &str = "llm_ime_backend.exe";
pub const LAUNCH_COOLDOWN_FILENAME: &str = "launch-cooldown.stamp";

pub fn parse_launch_cooldown_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

pub fn is_launch_cooldown_active(last_ms: Option<u64>, now_ms: u64, window_ms: u64) -> bool {
    let Some(last) = last_ms else {
        return false;
    };
    if now_ms < last {
        return false;
    }
    now_ms - last < window_ms
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchAction {
    Skip,
    Launch,
    CleanThenLaunch,
    KillThenLaunch,
}

impl LaunchAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Launch => "launch",
            Self::CleanThenLaunch => "clean-then-launch",
            Self::KillThenLaunch => "kill-then-launch",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LaunchProbeInput {
    pub discovery_present: bool,
    pub pid_alive: bool,
    pub image_matches: bool,
    pub healthy: bool,
}

/// Decides whether a backend relaunch should reuse the running instance, drop a
/// stale discovery file, stop a hung backend process, or launch directly.
///
/// When `pid_alive` is true but `image_matches` is false (PID reused by an
/// unrelated process), this returns `Launch` so we never terminate a foreign process.
pub fn decide_launch_action(input: &LaunchProbeInput) -> LaunchAction {
    if !input.discovery_present {
        return LaunchAction::Launch;
    }
    if !input.pid_alive {
        return LaunchAction::CleanThenLaunch;
    }
    if !input.image_matches {
        return LaunchAction::Launch;
    }
    if input.healthy {
        LaunchAction::Skip
    } else {
        LaunchAction::KillThenLaunch
    }
}

pub fn is_backend_image_name(image_path: &str) -> bool {
    let name = image_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(image_path);
    name.eq_ignore_ascii_case(BACKEND_IMAGE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_cooldown_helpers_handle_boundaries_and_clock_skew() {
        assert_eq!(parse_launch_cooldown_ms(" 12345\r\n"), Some(12345));
        assert_eq!(parse_launch_cooldown_ms(""), None);
        assert_eq!(parse_launch_cooldown_ms("abc"), None);

        assert!(!is_launch_cooldown_active(None, 10_000, 15_000));
        assert!(is_launch_cooldown_active(Some(10_000), 10_000, 15_000));
        assert!(is_launch_cooldown_active(Some(10_000), 24_999, 15_000));
        assert!(!is_launch_cooldown_active(Some(10_000), 25_000, 15_000));
        // Backward clock jump expires cooldown instead of deadlocking.
        assert!(!is_launch_cooldown_active(Some(20_000), 10_000, 15_000));
    }
}
