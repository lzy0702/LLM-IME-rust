use llm_ime_fe_core::{
    KeyModifiers, VK_BACK, VK_ESCAPE, VK_LSHIFT, VK_NEXT, VK_OEM_4, VK_OEM_6, VK_OEM_7,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RSHIFT,
    VK_SHIFT, VK_SPACE, VirtualKey, track_shift_combo,
};

/// `NSEvent.ModifierFlags.capsLock` (1 << 16).
pub const MAC_MOD_CAPS_LOCK: u64 = 1 << 16;
/// `NSEvent.ModifierFlags.shift` (1 << 17).
pub const MAC_MOD_SHIFT: u64 = 1 << 17;
/// `NSEvent.ModifierFlags.control` (1 << 18).
pub const MAC_MOD_CONTROL: u64 = 1 << 18;
/// `NSEvent.ModifierFlags.option` (1 << 19).
pub const MAC_MOD_OPTION: u64 = 1 << 19;
/// `NSEvent.ModifierFlags.command` (1 << 20).
pub const MAC_MOD_COMMAND: u64 = 1 << 20;

const OTHER_MOD_MASK: u64 = MAC_MOD_COMMAND | MAC_MOD_CONTROL | MAC_MOD_OPTION;
const PASSTHROUGH_MASK: u64 = OTHER_MOD_MASK | MAC_MOD_CAPS_LOCK;

/// Maps a Carbon `kVK_*` virtual key code to a shared `llm_ime_fe_core::VirtualKey`.
pub fn map_macos_keycode(key_code: u16) -> Option<VirtualKey> {
    match key_code {
        // Letters (Carbon kVK_ANSI_A..Z)
        0 => Some(VirtualKey(b'A' as u16)),
        1 => Some(VirtualKey(b'S' as u16)),
        2 => Some(VirtualKey(b'D' as u16)),
        3 => Some(VirtualKey(b'F' as u16)),
        4 => Some(VirtualKey(b'H' as u16)),
        5 => Some(VirtualKey(b'G' as u16)),
        6 => Some(VirtualKey(b'Z' as u16)),
        7 => Some(VirtualKey(b'X' as u16)),
        8 => Some(VirtualKey(b'C' as u16)),
        9 => Some(VirtualKey(b'V' as u16)),
        11 => Some(VirtualKey(b'B' as u16)),
        12 => Some(VirtualKey(b'Q' as u16)),
        13 => Some(VirtualKey(b'W' as u16)),
        14 => Some(VirtualKey(b'E' as u16)),
        15 => Some(VirtualKey(b'R' as u16)),
        16 => Some(VirtualKey(b'Y' as u16)),
        17 => Some(VirtualKey(b'T' as u16)),
        31 => Some(VirtualKey(b'O' as u16)),
        32 => Some(VirtualKey(b'U' as u16)),
        34 => Some(VirtualKey(b'I' as u16)),
        35 => Some(VirtualKey(b'P' as u16)),
        37 => Some(VirtualKey(b'L' as u16)),
        38 => Some(VirtualKey(b'J' as u16)),
        40 => Some(VirtualKey(b'K' as u16)),
        45 => Some(VirtualKey(b'N' as u16)),
        46 => Some(VirtualKey(b'M' as u16)),

        // Digits (Carbon kVK_ANSI_0..9)
        18 => Some(VirtualKey(b'1' as u16)),
        19 => Some(VirtualKey(b'2' as u16)),
        20 => Some(VirtualKey(b'3' as u16)),
        21 => Some(VirtualKey(b'4' as u16)),
        22 => Some(VirtualKey(b'6' as u16)),
        23 => Some(VirtualKey(b'5' as u16)),
        25 => Some(VirtualKey(b'9' as u16)),
        26 => Some(VirtualKey(b'7' as u16)),
        28 => Some(VirtualKey(b'8' as u16)),
        29 => Some(VirtualKey(b'0' as u16)),

        // Control keys
        51 => Some(VK_BACK),
        36 | 76 => Some(VK_RETURN),
        53 => Some(VK_ESCAPE),
        49 => Some(VK_SPACE),
        116 => Some(VK_PRIOR),
        121 => Some(VK_NEXT),

        // Punctuation keys
        27 => Some(VK_OEM_MINUS),
        24 => Some(VK_OEM_PLUS),
        33 => Some(VK_OEM_4),
        30 => Some(VK_OEM_6),
        43 => Some(VK_OEM_COMMA),
        47 => Some(VK_OEM_PERIOD),
        39 => Some(VK_OEM_7),
        41 => Some(VirtualKey(0xBA)), // ;
        42 => Some(VirtualKey(0xDC)), // \
        44 => Some(VirtualKey(0xBF)), // /
        50 => Some(VirtualKey(0xC0)), // `

        // Keypad digits and operators
        82 => Some(VirtualKey(0x60)),
        83 => Some(VirtualKey(0x61)),
        84 => Some(VirtualKey(0x62)),
        85 => Some(VirtualKey(0x63)),
        86 => Some(VirtualKey(0x64)),
        87 => Some(VirtualKey(0x65)),
        88 => Some(VirtualKey(0x66)),
        89 => Some(VirtualKey(0x67)),
        91 => Some(VirtualKey(0x68)),
        92 => Some(VirtualKey(0x69)),
        65 => Some(VirtualKey(0x6E)), // decimal .
        67 => Some(VirtualKey(0x6A)), // multiply *
        69 => Some(VirtualKey(0x6B)), // plus +
        75 => Some(VirtualKey(0x6F)), // divide /
        78 => Some(VirtualKey(0x6D)), // minus -

        // Shift keys
        56 => Some(VK_LSHIFT),
        60 => Some(VK_RSHIFT),

        _ => None,
    }
}

/// Returns `true` when Command, Control, Option, or CapsLock is active and input should pass through.
pub fn should_passthrough_shortcut(modifier_flags: u64) -> bool {
    (modifier_flags & PASSTHROUGH_MASK) != 0
}

/// Converts macOS modifier flags and optional event characters into `KeyModifiers`.
pub fn build_key_modifiers(modifier_flags: u64, chars: Option<&str>) -> KeyModifiers {
    let character = chars.and_then(|s| {
        let mut iter = s.chars();
        match (iter.next(), iter.next()) {
            (Some(c), None) if c.is_ascii_graphic() => Some(c),
            _ => None,
        }
    });
    KeyModifiers {
        control: (modifier_flags & MAC_MOD_CONTROL) != 0,
        alt: (modifier_flags & MAC_MOD_OPTION) != 0,
        win: (modifier_flags & MAC_MOD_COMMAND) != 0,
        shift: (modifier_flags & MAC_MOD_SHIFT) != 0,
        character,
    }
}

/// Tracks lone Shift press/release transitions without falling into the release-reset trap.
///
/// `track_shift_combo` resets `combo_used` to `other_mod_down` whenever passed a Shift VK,
/// so it must only be invoked on Shift press (`0 -> 1`) and on `on_key_down`, never on Shift
/// release (`1 -> 0`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ShiftTapTracker {
    prev_flags: u64,
    shift_tap_armed: bool,
    combo_used: bool,
}

impl ShiftTapTracker {
    pub fn new(initial_flags: u64) -> Self {
        Self {
            prev_flags: initial_flags,
            shift_tap_armed: false,
            combo_used: false,
        }
    }

    pub fn reset(&mut self, flags: u64) {
        self.prev_flags = flags;
        self.shift_tap_armed = false;
        self.combo_used = false;
    }

    /// Processes a macOS `flagsChanged` event.
    ///
    /// Returns `true` only when a lone Shift press transitions back to released (`1 -> 0`)
    /// with no intervening keys, other modifiers, or mouse buttons.
    pub fn on_flags_changed(&mut self, key_code: u16, flags: u64, mouse_buttons: u64) -> bool {
        let was_shift = (self.prev_flags & MAC_MOD_SHIFT) != 0;
        let is_shift = (flags & MAC_MOD_SHIFT) != 0;
        let other_mod = (flags & OTHER_MOD_MASK) != 0;
        let changed_shift_vk = match key_code {
            56 => Some(VK_LSHIFT),
            60 => Some(VK_RSHIFT),
            0 if was_shift != is_shift => Some(VK_SHIFT),
            _ => None,
        };

        let mut should_toggle = false;

        if !was_shift && is_shift {
            // Shift 0 -> 1: arm tap only when Shift is pressed alone.
            let vk = changed_shift_vk.unwrap_or(VK_SHIFT);
            let combo = track_shift_combo(vk, true, other_mod || mouse_buttons != 0, self.combo_used);
            self.combo_used = combo;
            self.shift_tap_armed = !combo;
        } else if was_shift && !is_shift {
            // Shift 1 -> 0: NEVER call track_shift_combo here (it would wipe combo_used).
            should_toggle =
                self.shift_tap_armed && !self.combo_used && !other_mod && mouse_buttons == 0;
            self.shift_tap_armed = false;
            self.combo_used = false;
        } else if was_shift && is_shift {
            // Non-shift modifier or mouse button observed while Shift is held.
            let non_shift_key = key_code != 0 && key_code != 56 && key_code != 60;
            if other_mod || mouse_buttons != 0 || non_shift_key {
                self.combo_used = true;
                self.shift_tap_armed = false;
            }
        } else {
            self.shift_tap_armed = false;
            self.combo_used = false;
        }

        self.prev_flags = flags;
        should_toggle
    }

    /// Processes a macOS `keyDown` event.
    ///
    /// Call unconditionally for every keyDown, passing `VirtualKey(0)` for unmapped keys
    /// (such as Arrow keys), so Shift combinations never falsely toggle Chinese/English mode.
    pub fn on_key_down(&mut self, vk: VirtualKey, flags: u64) {
        let shift_down =
            (flags & MAC_MOD_SHIFT) != 0 || (self.prev_flags & MAC_MOD_SHIFT) != 0 || self.shift_tap_armed;
        let other_mod = (flags & OTHER_MOD_MASK) != 0;
        self.combo_used = track_shift_combo(vk, shift_down, other_mod, self.combo_used);
        if shift_down && !vk.is_shift() {
            self.shift_tap_armed = false;
        }
    }
}
