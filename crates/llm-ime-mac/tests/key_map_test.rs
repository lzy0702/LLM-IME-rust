#![cfg(unix)]

use llm_ime_fe_core::{
    VK_BACK, VK_ESCAPE, VK_LSHIFT, VK_NEXT, VK_OEM_4, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RSHIFT, VK_SPACE,
    VirtualKey,
};
use llm_ime_mac::{
    MAC_MOD_CAPS_LOCK, MAC_MOD_COMMAND, MAC_MOD_CONTROL, MAC_MOD_OPTION, MAC_MOD_SHIFT,
    ShiftTapTracker, build_key_modifiers, map_macos_keycode, should_passthrough_shortcut,
};

#[test]
fn maps_all_carbon_letters_digits_control_punctuation_and_keypad() {
    let letters: &[(u16, u8)] = &[
        (0, b'A'),
        (1, b'S'),
        (2, b'D'),
        (3, b'F'),
        (4, b'H'),
        (5, b'G'),
        (6, b'Z'),
        (7, b'X'),
        (8, b'C'),
        (9, b'V'),
        (11, b'B'),
        (12, b'Q'),
        (13, b'W'),
        (14, b'E'),
        (15, b'R'),
        (16, b'Y'),
        (17, b'T'),
        (31, b'O'),
        (32, b'U'),
        (34, b'I'),
        (35, b'P'),
        (37, b'L'),
        (38, b'J'),
        (40, b'K'),
        (45, b'N'),
        (46, b'M'),
    ];
    for &(kc, ch) in letters {
        assert_eq!(map_macos_keycode(kc), Some(VirtualKey(ch as u16)), "letter kc={kc}");
    }

    let digits: &[(u16, u8)] = &[
        (18, b'1'),
        (19, b'2'),
        (20, b'3'),
        (21, b'4'),
        (22, b'6'),
        (23, b'5'),
        (25, b'9'),
        (26, b'7'),
        (28, b'8'),
        (29, b'0'),
    ];
    for &(kc, ch) in digits {
        assert_eq!(map_macos_keycode(kc), Some(VirtualKey(ch as u16)), "digit kc={kc}");
    }

    assert_eq!(map_macos_keycode(51), Some(VK_BACK));
    assert_eq!(map_macos_keycode(36), Some(VK_RETURN));
    assert_eq!(map_macos_keycode(76), Some(VK_RETURN));
    assert_eq!(map_macos_keycode(53), Some(VK_ESCAPE));
    assert_eq!(map_macos_keycode(49), Some(VK_SPACE));
    assert_eq!(map_macos_keycode(116), Some(VK_PRIOR));
    assert_eq!(map_macos_keycode(121), Some(VK_NEXT));

    assert_eq!(map_macos_keycode(27), Some(VK_OEM_MINUS));
    assert_eq!(map_macos_keycode(24), Some(VK_OEM_PLUS));
    assert_eq!(map_macos_keycode(33), Some(VK_OEM_4));
    assert_eq!(map_macos_keycode(30), Some(VK_OEM_6));
    assert_eq!(map_macos_keycode(43), Some(VK_OEM_COMMA));
    assert_eq!(map_macos_keycode(47), Some(VK_OEM_PERIOD));
    assert_eq!(map_macos_keycode(39), Some(VK_OEM_7));

    // Critical extended punctuation keys: ; \ / `
    assert_eq!(map_macos_keycode(41), Some(VirtualKey(0xBA)));
    assert_eq!(map_macos_keycode(42), Some(VirtualKey(0xDC)));
    assert_eq!(map_macos_keycode(44), Some(VirtualKey(0xBF)));
    assert_eq!(map_macos_keycode(50), Some(VirtualKey(0xC0)));

    // Keypad digits and operators
    for offset in 0u16..=7 {
        assert_eq!(
            map_macos_keycode(82 + offset),
            Some(VirtualKey(0x60 + offset)),
            "keypad digit offset={offset}"
        );
    }
    assert_eq!(map_macos_keycode(91), Some(VirtualKey(0x68)));
    assert_eq!(map_macos_keycode(92), Some(VirtualKey(0x69)));
    assert_eq!(map_macos_keycode(65), Some(VirtualKey(0x6E)));
    assert_eq!(map_macos_keycode(67), Some(VirtualKey(0x6A)));
    assert_eq!(map_macos_keycode(69), Some(VirtualKey(0x6B)));
    assert_eq!(map_macos_keycode(75), Some(VirtualKey(0x6F)));
    assert_eq!(map_macos_keycode(78), Some(VirtualKey(0x6D)));

    assert_eq!(map_macos_keycode(56), Some(VK_LSHIFT));
    assert_eq!(map_macos_keycode(60), Some(VK_RSHIFT));

    // Arrow keys intentionally unmapped
    assert_eq!(map_macos_keycode(123), None);
    assert_eq!(map_macos_keycode(124), None);
    assert_eq!(map_macos_keycode(125), None);
    assert_eq!(map_macos_keycode(126), None);
}

#[test]
fn shortcut_passthrough_and_modifier_character_extraction() {
    assert!(!should_passthrough_shortcut(0));
    assert!(!should_passthrough_shortcut(MAC_MOD_SHIFT));
    assert!(should_passthrough_shortcut(MAC_MOD_COMMAND));
    assert!(should_passthrough_shortcut(MAC_MOD_CONTROL));
    assert!(should_passthrough_shortcut(MAC_MOD_OPTION));
    assert!(should_passthrough_shortcut(MAC_MOD_CAPS_LOCK));

    let m = build_key_modifiers(MAC_MOD_SHIFT, Some("?"));
    assert!(m.shift);
    assert!(!m.control);
    assert!(!m.alt);
    assert!(!m.win);
    assert_eq!(m.character, Some('?'));

    for sym in [";", ":", "/", "?", "\\", "|", "~", ".", "+", "-", "*", "^", "!", "(", ")"] {
        let km = build_key_modifiers(0, Some(sym));
        assert_eq!(km.character, sym.chars().next());
    }

    assert_eq!(build_key_modifiers(0, Some(" ")).character, None);
    assert_eq!(build_key_modifiers(0, Some("ab")).character, None);
    assert_eq!(build_key_modifiers(0, None).character, None);
}

#[test]
fn shift_tap_tracker_ignores_shift_letter_punctuation_and_mouse_drag() {
    // Lone Left Shift press & release -> toggle
    let mut tracker = ShiftTapTracker::new(0);
    assert!(!tracker.on_flags_changed(56, MAC_MOD_SHIFT, 0));
    assert!(tracker.on_flags_changed(56, 0, 0));

    // Lone Right Shift press & release -> toggle
    assert!(!tracker.on_flags_changed(60, MAC_MOD_SHIFT, 0));
    assert!(tracker.on_flags_changed(60, 0, 0));

    // Remote desktop key_code == 0 inferred from prev_flags ^ flags -> toggle
    assert!(!tracker.on_flags_changed(0, MAC_MOD_SHIFT, 0));
    assert!(tracker.on_flags_changed(0, 0, 0));

    // Shift + A -> no toggle
    tracker.reset(0);
    assert!(!tracker.on_flags_changed(56, MAC_MOD_SHIFT, 0));
    tracker.on_key_down(map_macos_keycode(0).unwrap(), MAC_MOD_SHIFT);
    assert!(!tracker.on_flags_changed(56, 0, 0));

    // Shift + 1 (!) -> no toggle
    assert!(!tracker.on_flags_changed(56, MAC_MOD_SHIFT, 0));
    tracker.on_key_down(map_macos_keycode(18).unwrap(), MAC_MOD_SHIFT);
    assert!(!tracker.on_flags_changed(56, 0, 0));

    // Shift + / (?) -> no toggle
    assert!(!tracker.on_flags_changed(56, MAC_MOD_SHIFT, 0));
    tracker.on_key_down(map_macos_keycode(44).unwrap(), MAC_MOD_SHIFT);
    assert!(!tracker.on_flags_changed(56, 0, 0));

    // Shift + ; (:) -> no toggle
    assert!(!tracker.on_flags_changed(56, MAC_MOD_SHIFT, 0));
    tracker.on_key_down(map_macos_keycode(41).unwrap(), MAC_MOD_SHIFT);
    assert!(!tracker.on_flags_changed(56, 0, 0));

    // Shift + unmapped LeftArrow (VirtualKey(0)) -> no toggle
    assert!(!tracker.on_flags_changed(56, MAC_MOD_SHIFT, 0));
    tracker.on_key_down(VirtualKey(0), MAC_MOD_SHIFT);
    assert!(!tracker.on_flags_changed(56, 0, 0));

    // Shift + Click (mouse_buttons = 1) -> no toggle
    assert!(!tracker.on_flags_changed(56, MAC_MOD_SHIFT, 0));
    assert!(!tracker.on_flags_changed(56, 0, 1));

    // Shift + Command / Control / Option -> no toggle
    for other in [MAC_MOD_COMMAND, MAC_MOD_CONTROL, MAC_MOD_OPTION] {
        tracker.reset(0);
        assert!(!tracker.on_flags_changed(56, MAC_MOD_SHIFT, 0));
        assert!(!tracker.on_flags_changed(55, MAC_MOD_SHIFT | other, 0));
        assert!(!tracker.on_flags_changed(55, MAC_MOD_SHIFT, 0));
        assert!(!tracker.on_flags_changed(56, 0, 0));
    }

    // Releasing Shift after combo does not poison the next lone Shift tap
    assert!(!tracker.on_flags_changed(56, MAC_MOD_SHIFT, 0));
    assert!(tracker.on_flags_changed(56, 0, 0));
}
