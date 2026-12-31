use crate::key::VirtualKey;

/// Tracks whether a Shift key press was combined with another key or modifier.
///
/// When a Shift key itself is pressed, the combo flag resets to `other_mod_down`.
/// For any other key, the combo flag becomes `combo_used || shift_down`.
/// Only a lone Shift press/release (returning `false`) toggles Chinese/English mode.
pub fn track_shift_combo(
    vk: VirtualKey,
    shift_down: bool,
    other_mod_down: bool,
    combo_used: bool,
) -> bool {
    if vk.is_shift() {
        return other_mod_down;
    }
    combo_used || shift_down
}
