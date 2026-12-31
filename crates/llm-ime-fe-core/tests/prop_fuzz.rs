use llm_ime_fe_core::candidate_layout::{
    CandidateLayoutMode, CandidateMeasure, PointI, RectI, SizeI, build_horizontal_layout,
    build_vertical_layout, candidate_window_pixel_size, hit_test_candidate,
    hit_test_page_navigation, limit_work_area_for_input_pane, place_candidate_window,
    place_candidate_window_with_gap, should_preserve_candidate_window,
};
use llm_ime_fe_core::diagnostics::{format_redacted_worker_metric, should_log_diagnostic};
use llm_ime_fe_core::input_state::{Candidate, InputStateMachine, MAX_RAW_KEYS};
use llm_ime_fe_core::key::{
    KeyModifiers, VK_BACK, VK_ESCAPE, VK_NEXT, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD,
    VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_SPACE, VirtualKey,
};
use llm_ime_fe_core::language_bar::{
    BackendUiState, LanguageBarState, MenuCommand, TF_CONVERSIONMODE_NATIVE,
    build_language_bar_menu, build_language_bar_text, build_language_bar_tooltip,
    conversion_mode_for_ascii,
};
use llm_ime_fe_core::launch::{
    LaunchAction, LaunchProbeInput, decide_launch_action, is_backend_image_name,
};
use llm_ime_proto::{
    CharsetMode, FrontendSettings, PunctStyle, decode_lim2_header, decode_lim2_payload,
};
use proptest::prelude::*;

#[test]
fn horizontal_layout_reserves_nav_on_first_row_and_wraps_long_items() {
    let items = vec![
        CandidateMeasure {
            candidate_index: 0,
            text_width: 220.0,
        },
        CandidateMeasure {
            candidate_index: 1,
            text_width: 240.0,
        },
        CandidateMeasure {
            candidate_index: 2,
            text_width: 600.0,
        },
    ];
    let layout = build_horizontal_layout(80.0, &items, 14.0, true, 420.0, 48.0);
    assert!(layout.width <= 420.0);
    assert_eq!(layout.footer_height, 0.0);
    assert_eq!(layout.items.len(), 3);

    // First item must not overlap the reserved page navigation area on row 0.
    let first = &layout.items[0].bounds;
    assert!(first.right <= layout.previous_page_button.left + 0.01);

    // Second item wraps to the next row.
    let second = &layout.items[1].bounds;
    assert!(second.top >= first.bottom - 0.01);

    // Third item is wider than available width, so it wraps vertically into multiple lines.
    let third = &layout.items[2].bounds;
    let row_height = 14.0 * 1.25;
    assert!(third.bottom - third.top > row_height * 1.5);

    // Hit testing uses half-open intervals [left, right) x [top, bottom).
    assert_eq!(hit_test_candidate(&layout, first.left, first.top), Some(0));
    assert_eq!(hit_test_candidate(&layout, first.right, first.top), None);
    assert_eq!(
        hit_test_page_navigation(
            &layout,
            layout.previous_page_button.left,
            layout.previous_page_button.top
        ),
        Some(false)
    );
    assert_eq!(
        hit_test_page_navigation(
            &layout,
            layout.next_page_button.left,
            layout.next_page_button.top
        ),
        Some(true)
    );
}

#[test]
fn vertical_layout_enforces_min_width_and_footer() {
    let items = vec![
        CandidateMeasure {
            candidate_index: 0,
            text_width: 80.0,
        },
        CandidateMeasure {
            candidate_index: 1,
            text_width: 120.0,
        },
    ];
    let layout = build_vertical_layout(100.0, &items, 16.0, true, 0.0, 48.0);
    assert!(layout.width >= 360.0);
    assert_eq!(layout.footer_height, 22.0);
    assert!(layout.items[1].bounds.top >= layout.items[0].bounds.bottom);
    assert!(layout.previous_page_button.top >= layout.height - layout.footer_height - 0.01);

    let px = candidate_window_pixel_size(&layout, 144);
    assert_eq!(px.width, (layout.width * 1.5).round() as i32);
    assert_eq!(px.height, (layout.height * 1.5).round() as i32);
}

#[test]
fn place_candidate_window_handles_negative_secondary_monitor_without_overflow() {
    let work = RectI {
        left: -32000,
        top: -1800,
        right: -29440,
        bottom: -360,
    };
    let win = SizeI {
        width: 400,
        height: 160,
    };
    // Caret near bottom-right of negative monitor forces flip above and left clamp.
    let caret = RectI {
        left: -29500,
        top: -420,
        right: -29498,
        bottom: -400,
    };
    let (pt, flipped) = place_candidate_window_with_gap(caret, win, work, 4);
    assert!(flipped);
    assert_eq!(pt.x, -29440 - 400);
    assert_eq!(pt.y, -420 - 160 - 4);
    assert_eq!(place_candidate_window(caret, win, work), pt);

    // Extreme i32 coordinates must not overflow.
    let extreme_work = RectI {
        left: i32::MIN + 1000,
        top: i32::MIN + 1000,
        right: i32::MIN + 3000,
        bottom: i32::MIN + 2000,
    };
    let extreme_caret = RectI {
        left: i32::MIN + 1200,
        top: i32::MIN + 1200,
        right: i32::MIN + 1202,
        bottom: i32::MIN + 1220,
    };
    let p = place_candidate_window(extreme_caret, win, extreme_work);
    assert!(p.x >= extreme_work.left && p.y >= extreme_work.top);
}

#[test]
fn limit_work_area_for_input_pane_clips_soft_keyboard() {
    let work = RectI {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let bottom_pane = RectI {
        left: 0,
        top: 700,
        right: 1920,
        bottom: 1080,
    };
    let clipped = limit_work_area_for_input_pane(work, bottom_pane);
    assert_eq!(clipped.bottom, 700);
    assert_eq!(clipped.top, 0);

    // Empty pane leaves work area unchanged.
    let empty = RectI {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    assert_eq!(limit_work_area_for_input_pane(work, empty), work);

    assert!(should_preserve_candidate_window(true, true, false, true, true));
    assert!(!should_preserve_candidate_window(false, true, false, true, true));
    assert!(!should_preserve_candidate_window(true, true, true, true, true));
    assert!(!should_preserve_candidate_window(true, true, false, true, false));
}

#[test]
fn decide_launch_action_covers_all_five_states_without_killing_foreign_pid() {
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: false,
            pid_alive: false,
            image_matches: false,
            healthy: false,
        }),
        LaunchAction::Launch
    );
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: true,
            pid_alive: false,
            image_matches: false,
            healthy: false,
        }),
        LaunchAction::CleanThenLaunch
    );
    // Foreign process reused the same PID: must NOT kill it.
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: true,
            pid_alive: true,
            image_matches: false,
            healthy: false,
        }),
        LaunchAction::Launch
    );
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: true,
            pid_alive: true,
            image_matches: true,
            healthy: true,
        }),
        LaunchAction::Skip
    );
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: true,
            pid_alive: true,
            image_matches: true,
            healthy: false,
        }),
        LaunchAction::KillThenLaunch
    );

    assert!(is_backend_image_name(
        r"C:\Program Files\LLM IME\backend\LLM_IME_BACKEND.EXE"
    ));
    assert!(!is_backend_image_name(r"C:\Windows\System32\notepad.exe"));
}

#[test]
fn language_bar_menu_has_eleven_entries_with_expected_checkmarks() {
    let state = LanguageBarState {
        ascii_mode: true,
        punct_style: PunctStyle::Auto,
        charset: CharsetMode::Traditional,
        backend: BackendUiState::Online,
        vertical: true,
    };
    let settings = FrontendSettings {
        punct_style: PunctStyle::Auto,
        charset: CharsetMode::Traditional,
        ..FrontendSettings::default()
    };
    let entries = build_language_bar_menu(&state, &settings, CandidateLayoutMode::Vertical);
    assert_eq!(entries.len(), 11);
    assert_eq!(entries[0].command, Some(MenuCommand::ToggleMode));
    assert_eq!(entries[0].text, "切到中文");
    assert!(entries[1].separator);
    assert!(!entries[2].checked); // Full
    assert!(!entries[3].checked); // Half
    assert!(entries[4].checked); // Auto
    assert!(!entries[5].checked); // Off
    assert!(!entries[6].checked); // Simplified
    assert!(entries[7].checked); // Traditional
    assert_eq!(entries[8].command, Some(MenuCommand::StartBackend));
    assert_eq!(entries[9].command, Some(MenuCommand::ToggleLayout));
    assert_eq!(entries[9].text, "切到横排候选");
    assert_eq!(entries[10].command, Some(MenuCommand::OpenSettings));

    assert_eq!(build_language_bar_text(&state), "英");
    assert!(build_language_bar_tooltip(&state).contains("后端：在线"));
    assert_eq!(
        conversion_mode_for_ascii(0x0009, true),
        0x0009 & !TF_CONVERSIONMODE_NATIVE
    );
    assert_eq!(
        conversion_mode_for_ascii(0x0008, false),
        0x0008 | TF_CONVERSIONMODE_NATIVE
    );
}

#[test]
fn should_log_diagnostic_blocks_raw_pinyin_and_cjk_and_keeps_failures() {
    assert!(!should_log_diagnostic("query raw=nihao cand=你好", false));
    assert!(!should_log_diagnostic("commit text=今天天气不错", false));
    assert!(!should_log_diagnostic("result ok offline=0 hr=0x00000000", false));

    assert!(should_log_diagnostic("backend event=launch action=skip", false));
    assert!(should_log_diagnostic("pipe connect failed hr=0x80070002", false));
    assert!(should_log_diagnostic("request failed offline=1", false));
    assert!(should_log_diagnostic("query wait=timeout", false));
    assert!(should_log_diagnostic("backend result offline", false));
    assert!(should_log_diagnostic("any routine line", true));

    let metric = format_redacted_worker_metric("query\nok", 7, 12, 5, false);
    assert!(metric.contains("gen=7"));
    assert!(metric.contains("elapsedMs=12"));
    assert!(metric.contains("count=5"));
    assert!(metric.contains("offline=0"));
    assert!(!metric.contains('\n'));
}

fn arb_virtual_key() -> impl Strategy<Value = (VirtualKey, KeyModifiers)> {
    prop_oneof![
        (b'a'..=b'z').prop_map(|b| (
            VirtualKey(u16::from(b.to_ascii_uppercase())),
            KeyModifiers {
                character: Some(b as char),
                ..KeyModifiers::default()
            }
        )),
        (b'0'..=b'9').prop_map(|b| (
            VirtualKey(u16::from(b)),
            KeyModifiers {
                character: Some(b as char),
                ..KeyModifiers::default()
            }
        )),
        Just((VK_SPACE, KeyModifiers::default())),
        Just((VK_BACK, KeyModifiers::default())),
        Just((VK_RETURN, KeyModifiers::default())),
        Just((VK_ESCAPE, KeyModifiers::default())),
        Just((VK_PRIOR, KeyModifiers::default())),
        Just((VK_NEXT, KeyModifiers::default())),
        Just((VK_OEM_COMMA, KeyModifiers::default())),
        Just((VK_OEM_PERIOD, KeyModifiers::default())),
        Just((VK_OEM_MINUS, KeyModifiers::default())),
        Just((VK_OEM_PLUS, KeyModifiers::default())),
    ]
}

proptest! {
    #[test]
    fn input_state_machine_invariants_hold_for_random_key_sequences(
        keys in prop::collection::vec(arb_virtual_key(), 0..320),
        candidate_count in 0usize..20,
    ) {
        let mut sm = InputStateMachine::new();
        for (idx, (vk, mods)) in keys.into_iter().enumerate() {
            let preview = sm.preview_key(vk, &mods);
            let preview_again = sm.preview_key(vk, &mods);
            prop_assert_eq!(&preview, &preview_again);
            sm.apply(&preview);
            prop_assert!(sm.raw_keys().len() <= MAX_RAW_KEYS);

            if idx % 5 == 0 && sm.composing() && candidate_count > 0 {
                let raw = sm.raw_keys().to_string();
                let cands: Vec<Candidate> = (0..candidate_count)
                    .map(|i| Candidate::new(format!("c{i}"), raw.len().max(1)))
                    .collect();
                sm.apply_candidates(sm.generation(), &raw, &cands);
            }

            if !sm.candidates().is_empty() {
                prop_assert!(sm.selected_index() < sm.candidates().len());
            } else {
                prop_assert_eq!(sm.selected_index(), 0);
            }
        }
    }

    #[test]
    fn lim2_decoder_never_panics_on_arbitrary_bytes(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
        if bytes.len() >= 8 {
            let mut hdr = [0u8; 8];
            hdr.copy_from_slice(&bytes[..8]);
            let _ = decode_lim2_header(hdr);
        }
        let _ = decode_lim2_payload::<llm_ime_proto::ServerFrame>(&bytes);
    }
}

#[allow(dead_code)]
fn _point_is_send_sync(_p: PointI) {}
