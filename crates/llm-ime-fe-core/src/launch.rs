pub const BACKEND_IMAGE_NAME: &str = "llm_ime_backend.exe";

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
