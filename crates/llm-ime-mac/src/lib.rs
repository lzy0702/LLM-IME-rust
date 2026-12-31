#![cfg(unix)]

pub mod key_map;
pub mod uds_client;

pub use key_map::{
    MAC_MOD_CAPS_LOCK, MAC_MOD_COMMAND, MAC_MOD_CONTROL, MAC_MOD_OPTION, MAC_MOD_SHIFT,
    ShiftTapTracker, build_key_modifiers, map_macos_keycode, should_passthrough_shortcut,
};
pub use uds_client::{
    MacCommandQueue, MacWorkerCommand, UdsClientHandle, UdsWorkerEvent, WireGenMapper,
    current_unix_epoch_ms,
};
