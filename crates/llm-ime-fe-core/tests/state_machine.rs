use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use llm_ime_fe_core::{
    CANDIDATE_REFRESH_WAIT, Candidate, FrontendSettings, InputPhase, InputStateMachine, KeyAction,
    KeyDecision, KeyModifiers, MAX_CANDIDATES, MAX_RAW_KEYS, PunctStyle, SpecialInputMode, VK_BACK,
    VK_ESCAPE, VK_LSHIFT, VK_NEXT, VK_OEM_4, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS,
    VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RSHIFT, VK_SHIFT, VK_SPACE, VirtualKey,
    track_shift_combo, wait_for_candidate_refresh,
};

fn vk(ch: char) -> VirtualKey {
    VirtualKey(ch as u16)
}

fn mods_char(ch: char) -> KeyModifiers {
    KeyModifiers {
        character: Some(ch),
        ..Default::default()
    }
}

fn apply_key(input: &mut InputStateMachine, key: VirtualKey, mods: &KeyModifiers) -> KeyDecision {
    let decision = input.preview_key(key, mods);
    input.apply(&decision);
    decision
}

fn apply_plain(input: &mut InputStateMachine, ch: char) -> KeyDecision {
    apply_key(input, vk(ch), &KeyModifiers::default())
}

fn apply_vk(input: &mut InputStateMachine, key: VirtualKey) -> KeyDecision {
    apply_key(input, key, &KeyModifiers::default())
}

fn apply_direct(input: &mut InputStateMachine, ch: char) -> KeyDecision {
    apply_key(input, vk(ch), &mods_char(ch))
}

#[test]
fn input_state_core_lifecycle() {
    let mut input = InputStateMachine::new();
    assert_eq!(input.phase(), InputPhase::Empty);

    let empty_digit = input.preview_key(vk('1'), &mods_char('1'));
    assert_eq!(empty_digit.action, KeyAction::CommitPunctuation);
    assert_eq!(empty_digit.commit_text, "1");

    assert!(
        !input
            .preview_key(
                vk('A'),
                &KeyModifiers {
                    control: true,
                    ..Default::default()
                }
            )
            .eaten()
    );
    assert!(
        !input
            .preview_key(
                vk('A'),
                &KeyModifiers {
                    shift: true,
                    ..Default::default()
                }
            )
            .eaten()
    );

    let first = input.preview_key(vk('N'), &KeyModifiers::default());
    let repeated = input.preview_key(vk('N'), &KeyModifiers::default());
    assert_eq!(first.action, KeyAction::Append);
    assert_eq!(first.ascii, repeated.ascii);
    assert!(input.raw_keys().is_empty());

    input.apply(&first);
    assert_eq!(input.raw_keys(), "n");
    assert_eq!(input.generation(), 1);
    assert_eq!(input.phase(), InputPhase::Composing);

    apply_plain(&mut input, 'I');
    assert_eq!(input.raw_keys(), "ni");
    assert_eq!(input.generation(), 2);

    assert!(!input.apply_candidates(1, "n", &[Candidate::new("陈旧", 1)]));
    assert!(!input.apply_candidates(2, "na", &[Candidate::new("错误", 2)]));

    let gen_before_apply = input.generation();
    assert!(input.apply_candidates(
        2,
        "ni",
        &[
            Candidate::new("部分", 1),
            Candidate::new("你", 2),
            Candidate::new("呢", 2),
            Candidate::new("你", 2),
            Candidate::new("", 2),
            Candidate::new("超长", 3),
        ],
    ));
    assert_eq!(input.generation(), gen_before_apply + 1);
    assert_eq!(input.phase(), InputPhase::Selecting);
    assert_eq!(input.candidates().len(), 3);
    assert_eq!(input.candidates()[0].word, "部分");
    assert_eq!(input.candidates()[1].word, "你");
    assert_eq!(input.candidates()[2].word, "呢");

    let selected = apply_plain(&mut input, '2');
    assert_eq!(selected.action, KeyAction::CommitCandidate);
    assert_eq!(selected.commit_text, "你");
    assert_eq!(input.phase(), InputPhase::Empty);
    assert!(input.raw_keys().is_empty());
    assert!(!input.apply_candidates(2, "ni", &[Candidate::new("陈旧", 2)]));

    apply_plain(&mut input, 'N');
    apply_plain(&mut input, 'I');
    apply_vk(&mut input, VK_BACK);
    assert_eq!(input.raw_keys(), "n");
    let cancel = apply_vk(&mut input, VK_ESCAPE);
    assert_eq!(cancel.action, KeyAction::Cancel);
    assert!(input.raw_keys().is_empty());

    apply_plain(&mut input, 'A');
    let gen_before_offline = input.generation();
    assert!(input.set_offline(gen_before_offline, "a"));
    assert_eq!(input.generation(), gen_before_offline);
    assert!(input.offline());
    assert!(!input.loading());
    let enter = apply_vk(&mut input, VK_RETURN);
    assert_eq!(enter.action, KeyAction::CommitRaw);
    assert_eq!(enter.commit_text, "a");

    apply_plain(&mut input, 'B');
    let space = apply_vk(&mut input, VK_SPACE);
    assert_eq!(space.commit_text, "b ");

    apply_plain(&mut input, 'C');
    let digit = apply_plain(&mut input, '3');
    assert_eq!(digit.action, KeyAction::CommitRaw);
    assert_eq!(digit.commit_text, "c3");

    input.set_ascii_mode(true);
    assert!(!input.preview_key(vk('A'), &KeyModifiers::default()).eaten());
    input.set_ascii_mode(false);

    input.set_enabled(false);
    assert_eq!(input.phase(), InputPhase::Disabled);
    assert!(!input.preview_key(vk('A'), &KeyModifiers::default()).eaten());
    input.set_enabled(true);
    assert_eq!(input.phase(), InputPhase::Empty);
}

#[test]
fn apply_candidates_caps_at_max_candidates() {
    let mut input = InputStateMachine::new();
    apply_plain(&mut input, 'A');
    let many: Vec<Candidate> = (0..(MAX_CANDIDATES + 25))
        .map(|i| Candidate::new(format!("w{i}"), 1))
        .collect();
    assert!(input.apply_candidates(input.generation(), "a", &many));
    assert_eq!(input.candidates().len(), MAX_CANDIDATES);
}

#[test]
fn apply_candidates_increments_generation_while_set_offline_preserves_it() {
    let mut input = InputStateMachine::new();
    apply_plain(&mut input, 'N');
    let g1 = input.generation();
    assert!(input.set_offline(g1, "n"));
    assert_eq!(input.generation(), g1);
    assert!(input.offline());
    assert!(!input.has_fresh_candidates());

    assert!(input.apply_candidates(g1, "n", &[Candidate::new("你", 1)]));
    assert_eq!(input.generation(), g1 + 1);
    assert!(!input.offline());
    assert!(input.has_fresh_candidates());
}

#[test]
fn camel_case_english_gate_and_overflow() {
    let mut input = InputStateMachine::new();
    assert!(
        !input
            .preview_key(
                vk('A'),
                &KeyModifiers {
                    shift: true,
                    ..Default::default()
                }
            )
            .eaten()
    );
    apply_plain(&mut input, 'N');
    assert_eq!(input.raw_keys(), "n");

    let mut camel = InputStateMachine::new();
    camel.set_camel_case_english(true);
    let upper_start = camel.preview_key(
        vk('G'),
        &KeyModifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(upper_start.action, KeyAction::Append);
    assert_eq!(upper_start.ascii, Some('G'));
    camel.apply(&upper_start);
    apply_plain(&mut camel, 'E');
    let upper_mid = camel.preview_key(
        vk('T'),
        &KeyModifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(upper_mid.action, KeyAction::Append);
    assert_eq!(upper_mid.ascii, Some('T'));
    camel.apply(&upper_mid);
    apply_plain(&mut camel, 'Y');
    assert_eq!(camel.raw_keys(), "GeTy");

    // Shift+U/V with camelCase enabled appends uppercase rather than special mode.
    let mut camel_uv = InputStateMachine::new();
    camel_uv.set_camel_case_english(true);
    let shift_u = camel_uv.preview_key(
        vk('U'),
        &KeyModifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(shift_u.action, KeyAction::Append);
    assert_eq!(shift_u.ascii, Some('U'));
    assert_eq!(shift_u.special_mode, SpecialInputMode::None);

    camel.set_camel_case_english(false);
    assert!(
        !camel
            .preview_key(
                vk('U'),
                &KeyModifiers {
                    shift: true,
                    ..Default::default()
                }
            )
            .eaten()
    );
    assert_eq!(camel.raw_keys(), "GeTy");

    let mut full = InputStateMachine::new();
    full.set_camel_case_english(true);
    for _ in 0..MAX_RAW_KEYS {
        apply_plain(&mut full, 'A');
    }
    let overflow = full.preview_key(
        vk('B'),
        &KeyModifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(overflow.action, KeyAction::CommitRaw);
    assert_eq!(overflow.commit_text, format!("{}B", "a".repeat(MAX_RAW_KEYS)));

    let mut sep = InputStateMachine::new();
    apply_plain(&mut sep, 'X');
    apply_plain(&mut sep, 'I');
    let apo = apply_vk(&mut sep, VK_OEM_7);
    assert_eq!(apo.action, KeyAction::Append);
    assert_eq!(apo.ascii, Some('\''));
    apply_plain(&mut sep, 'A');
    apply_plain(&mut sep, 'N');
    assert_eq!(sep.raw_keys(), "xi'an");
}

#[test]
fn shift_combo_tracking_matches_cpp_truth_table() {
    assert!(!track_shift_combo(VK_SHIFT, false, false, false));
    assert!(!track_shift_combo(VK_LSHIFT, true, false, true));
    assert!(!track_shift_combo(VK_RSHIFT, true, false, false));
    assert!(track_shift_combo(vk('/'), true, false, false));
    assert!(track_shift_combo(VK_SHIFT, true, true, false));
    assert!(!track_shift_combo(vk('A'), false, false, false));
    assert!(track_shift_combo(vk('A'), false, true, true));
}

#[test]
fn candidate_wait_constant_and_lost_wakeup_guard() {
    assert_eq!(CANDIDATE_REFRESH_WAIT, Duration::from_millis(400));

    let fresh = |input: &mut InputStateMachine| {
        let generation = input.generation();
        let raw = input.raw_keys().to_string();
        assert!(input.apply_candidates(generation, &raw, &[Candidate::new("你", 1)]));
    };

    // Already fresh returns immediately without waiting.
    {
        let mut input = InputStateMachine::new();
        apply_plain(&mut input, 'A');
        fresh(&mut input);
        let mut waits = 0;
        assert!(wait_for_candidate_refresh(
            &mut input,
            |_| {},
            || 0,
            |_, _| {
                waits += 1;
                true
            },
            Duration::from_millis(250),
        ));
        assert_eq!(waits, 0);
    }

    // Drain delivers candidates before wait is called.
    {
        let mut input = InputStateMachine::new();
        apply_plain(&mut input, 'A');
        assert!(input.loading() && input.composing());
        let mut waits = 0;
        let mut drains = 0;
        assert!(wait_for_candidate_refresh(
            &mut input,
            |inp| {
                drains += 1;
                fresh(inp);
            },
            || 0,
            |_, remaining| {
                waits += 1;
                assert!(remaining <= Duration::from_millis(250));
                true
            },
            Duration::from_millis(250),
        ));
        assert_eq!(waits, 0);
        assert_eq!(drains, 1);
        let decision = input.preview_key(VK_SPACE, &KeyModifiers::default());
        assert_eq!(decision.action, KeyAction::CommitCandidate);
        assert_eq!(decision.commit_text, "你");
    }

    // Lost-wakeup regression: seq already moved before drain, so snapshot_seq MUST
    // happen BEFORE drain() or wait_since would dead-wait.
    {
        let mut input = InputStateMachine::new();
        apply_plain(&mut input, 'A');
        let enqueued_seq = 7u64;
        let order = RefCell::new(Vec::new());
        let mut waits = 0;
        let mut drains = 0;
        let refreshed = wait_for_candidate_refresh(
            &mut input,
            |inp| {
                order.borrow_mut().push("drain");
                drains += 1;
                fresh(inp);
            },
            || {
                order.borrow_mut().push("snapshot");
                enqueued_seq
            },
            |observed, _| {
                waits += 1;
                observed != enqueued_seq
            },
            Duration::from_millis(250),
        );
        assert!(refreshed);
        assert_eq!(waits, 0);
        assert_eq!(drains, 1);
        assert_eq!(*order.borrow(), vec!["snapshot", "drain"]);
    }

    // Timed-out wait returns false and preserves raw commit fallback.
    {
        let mut input = InputStateMachine::new();
        apply_plain(&mut input, 'A');
        let mut waits = 0;
        let mut drains = 0;
        let refreshed = wait_for_candidate_refresh(
            &mut input,
            |_| {
                drains += 1;
            },
            || 0,
            |_, _| {
                waits += 1;
                false
            },
            Duration::from_millis(250),
        );
        assert!(!refreshed);
        assert_eq!(waits, 1);
        assert_eq!(drains, 1);
        assert_eq!(
            input.preview_key(VK_SPACE, &KeyModifiers::default()).action,
            KeyAction::CommitRaw
        );
    }

    // Real wait wakes up and drains on next loop iteration.
    {
        let mut input = InputStateMachine::new();
        apply_plain(&mut input, 'A');
        let mut waited = Duration::ZERO;
        let calls = Cell::new(0);
        let refreshed = wait_for_candidate_refresh(
            &mut input,
            |inp| {
                if calls.get() > 0 {
                    fresh(inp);
                }
            },
            || 0,
            |_, remaining| {
                calls.set(calls.get() + 1);
                waited = remaining;
                std::thread::sleep(Duration::from_millis(10));
                true
            },
            Duration::from_millis(250),
        );
        assert!(refreshed);
        assert!(waited > Duration::ZERO && waited <= Duration::from_millis(250));
    }

    // Empty and offline states do not wait.
    {
        let mut input = InputStateMachine::new();
        let mut waits = 0;
        assert!(!wait_for_candidate_refresh(
            &mut input,
            |_| {},
            || 0,
            |_, _| {
                waits += 1;
                true
            },
            Duration::from_millis(250),
        ));
        apply_plain(&mut input, 'A');
        let g = input.generation();
        assert!(input.set_offline(g, "a"));
        assert!(input.composing() && !input.loading());
        assert!(!wait_for_candidate_refresh(
            &mut input,
            |_| {},
            || 0,
            |_, _| {
                waits += 1;
                true
            },
            Duration::from_millis(250),
        ));
        assert_eq!(waits, 0);
    }

    // Slow refresh respects timeout budget.
    {
        let mut input = InputStateMachine::new();
        apply_plain(&mut input, 'A');
        let start = Instant::now();
        let refreshed = wait_for_candidate_refresh(
            &mut input,
            |_| {},
            || 0,
            |_, remaining| {
                std::thread::sleep(remaining);
                false
            },
            Duration::from_millis(40),
        );
        assert!(!refreshed);
        assert!(start.elapsed() >= Duration::from_millis(35));
    }
}

#[test]
fn candidate_paging_and_all_page_keys() {
    let mut input = InputStateMachine::new();
    input.set_page_size(3);
    apply_plain(&mut input, 'A');
    assert!(input.loading());

    let candidates: Vec<Candidate> = ['甲', '乙', '丙', '丁', '戊', '己', '庚', '辛']
        .iter()
        .map(|c| Candidate::new(c.to_string(), 1))
        .collect();
    assert!(input.apply_candidates(1, "a", &candidates));
    assert!(!input.loading());
    assert_eq!(input.page_count(), 3);
    assert_eq!(input.page_start(), 0);
    assert!(!input.preview_candidate(3).eaten());

    let gen_before_paging = input.generation();
    let next = apply_vk(&mut input, VK_NEXT);
    assert_eq!(next.action, KeyAction::PageNext);
    assert_eq!(input.page_start(), 3);
    assert_eq!(input.selected_index(), 3);
    assert!(!input.loading());
    assert_eq!(input.generation(), gen_before_paging);

    let selected = apply_plain(&mut input, '2');
    assert_eq!(selected.action, KeyAction::CommitCandidate);
    assert_eq!(selected.candidate_index, 4);

    apply_plain(&mut input, 'A');
    input.apply_candidates(input.generation(), "a", &candidates);
    apply_vk(&mut input, VK_OEM_PLUS);
    assert_eq!(input.page_start(), 3);
    apply_vk(&mut input, VK_OEM_MINUS);
    assert_eq!(input.page_start(), 0);
    let space = input.preview_key(VK_SPACE, &KeyModifiers::default());
    assert_eq!(space.action, KeyAction::CommitCandidate);
    assert_eq!(space.candidate_index, 0);

    input.set_page_keys(false, false, true, false);
    assert!(!input.preview_key(VK_NEXT, &KeyModifiers::default()).eaten());
    assert!(!input.preview_key(VK_OEM_PLUS, &KeyModifiers::default()).eaten());

    // All 4 page-key groups
    let mut all = InputStateMachine::new();
    all.set_page_size(2);
    all.set_page_keys(true, true, true, true);
    apply_plain(&mut all, 'A');
    let six: Vec<Candidate> = ['甲', '乙', '丙', '丁', '戊', '己']
        .iter()
        .map(|c| Candidate::new(c.to_string(), 1))
        .collect();
    assert!(all.apply_candidates(1, "a", &six));
    let previous = [VK_PRIOR, VK_OEM_MINUS, VK_OEM_COMMA, VK_OEM_4];
    let next_keys = [VK_NEXT, VK_OEM_PLUS, VK_OEM_PERIOD, VK_OEM_6];
    for i in 0..4 {
        let forward = apply_vk(&mut all, next_keys[i]);
        assert_eq!(forward.action, KeyAction::PageNext);
        assert_eq!(all.page_start(), 2);
        let backward = apply_vk(&mut all, previous[i]);
        assert_eq!(backward.action, KeyAction::PagePrevious);
        assert_eq!(all.page_start(), 0);
    }
    all.set_page_keys(false, false, false, false);
    for key in next_keys {
        assert!(!all.preview_key(key, &KeyModifiers::default()).eaten());
    }
}

#[test]
fn partial_commit_and_punctuation_rules() {
    let mut partial = InputStateMachine::new();
    for ch in "QUANJIAO".chars() {
        apply_plain(&mut partial, ch);
    }
    assert_eq!(partial.raw_keys(), "quanjiao");
    assert!(partial.apply_candidates(
        partial.generation(),
        "quanjiao",
        &[Candidate::new("拳脚", 4), Candidate::new("全角", 8)],
    ));
    let prefix = apply_plain(&mut partial, '1');
    assert_eq!(prefix.consumed_keys, 4);
    assert_eq!(prefix.learning_text, "拳脚");
    assert_eq!(partial.raw_keys(), "jiao");
    assert!(partial.loading());

    assert!(partial.apply_candidates(
        partial.generation(),
        "jiao",
        &[Candidate::new("脚", 4)],
    ));
    let final_commit = apply_plain(&mut partial, '1');
    assert_eq!(final_commit.consumed_keys, 4);
    assert_eq!(final_commit.learning_text, "脚");
    assert_eq!(partial.phase(), InputPhase::Empty);

    let mut input = InputStateMachine::new();
    assert_eq!(apply_direct(&mut input, '3').commit_text, "3");
    assert!(input.last_commit_digit());
    assert_eq!(apply_direct(&mut input, '.').commit_text, ".");

    apply_direct(&mut input, '1');
    apply_direct(&mut input, '4');
    assert_eq!(apply_direct(&mut input, ',').commit_text, "，");

    assert_eq!(apply_direct(&mut input, '\'').commit_text, "‘");
    assert_eq!(apply_direct(&mut input, '\'').commit_text, "’");
    assert_eq!(apply_direct(&mut input, '"').commit_text, "“");
    assert_eq!(apply_direct(&mut input, '"').commit_text, "”");

    let expected = [
        ('/', "/"),
        ('|', "|"),
        ('`', "`"),
        ('~', "~"),
        ('@', "@"),
        ('#', "#"),
        ('$', "$"),
        ('%', "%"),
        ('&', "&"),
        ('*', "*"),
        ('-', "-"),
        ('+', "+"),
        ('=', "="),
        ('\\', "、"),
        ('^', "……"),
        ('_', "——"),
        ('(', "（"),
        (')', "）"),
        ('[', "【"),
        (']', "】"),
        ('<', "《"),
        ('>', "》"),
    ];
    for (ch, out) in expected {
        assert_eq!(apply_direct(&mut input, ch).commit_text, out, "for {ch}");
    }

    input.set_page_keys(false, false, false, false);
    apply_plain(&mut input, 'N');
    assert!(input.apply_candidates(input.generation(), "n", &[Candidate::new("你", 1)]));
    let comma = mods_char(',');
    let decision = input.preview_key(VK_OEM_COMMA, &comma);
    assert_eq!(decision.action, KeyAction::CommitPunctuation);
    assert_eq!(decision.commit_text, "你，");
    assert_eq!(decision.learning_text, "你");
    input.apply(&decision);

    input.set_punct_style(PunctStyle::Half);
    apply_plain(&mut input, 'N');
    input.apply_candidates(input.generation(), "n", &[Candidate::new("你", 1)]);
    let half = input.preview_key(VK_OEM_COMMA, &comma);
    assert_eq!(half.commit_text, "你,");
    assert_eq!(half.learning_text, "你");
    input.apply(&half);

    input.set_punct_style(PunctStyle::Auto);
    assert_eq!(apply_direct(&mut input, ',').commit_text, "，");
    apply_direct(&mut input, '3');
    assert!(input.last_commit_ascii());
    assert_eq!(apply_direct(&mut input, ',').commit_text, ",");
}

#[test]
fn special_input_modes_and_normal_wu_lv() {
    let mut normal = InputStateMachine::new();
    apply_plain(&mut normal, 'W');
    apply_plain(&mut normal, 'U');
    assert_eq!(normal.raw_keys(), "wu");
    assert_eq!(normal.special_mode(), SpecialInputMode::None);
    normal.cancel();
    apply_plain(&mut normal, 'L');
    apply_plain(&mut normal, 'V');
    assert_eq!(normal.raw_keys(), "lv");
    assert_eq!(normal.special_mode(), SpecialInputMode::None);

    let mut input = InputStateMachine::new();
    let start = input.preview_key(vk('U'), &KeyModifiers::default());
    assert_eq!(start.action, KeyAction::StartSpecial);
    assert_eq!(start.special_mode, SpecialInputMode::Symbols);
    input.apply(&start);
    for ch in "ALPHA".chars() {
        apply_plain(&mut input, ch);
    }
    assert_eq!(input.raw_keys(), "ualpha");
    assert_eq!(input.special_mode(), SpecialInputMode::Symbols);
    assert!(input.apply_candidates(
        input.generation(),
        "ualpha",
        &[Candidate {
            word: "α".to_string(),
            consumed_keys: 6,
            local: true,
            informational: false,
        }],
    ));
    let selected = input.preview_key(vk('1'), &KeyModifiers::default());
    assert_eq!(selected.action, KeyAction::CommitCandidate);
    assert_eq!(selected.commit_text, "α");
    assert!(selected.learning_text.is_empty());
    input.apply(&selected);
    assert!(input.raw_keys().is_empty());
    assert_eq!(input.special_mode(), SpecialInputMode::None);

    apply_plain(&mut input, 'U');
    apply_plain(&mut input, 'A');
    apply_vk(&mut input, VK_BACK);
    assert_eq!(input.raw_keys(), "u");
    assert_eq!(input.special_mode(), SpecialInputMode::Symbols);
    apply_vk(&mut input, VK_BACK);
    assert!(input.raw_keys().is_empty());
    assert_eq!(input.special_mode(), SpecialInputMode::None);

    apply_plain(&mut input, 'U');
    apply_vk(&mut input, VK_ESCAPE);
    assert!(input.raw_keys().is_empty());
    assert_eq!(input.special_mode(), SpecialInputMode::None);
}

#[test]
fn apply_settings_updates_machine() {
    let mut input = InputStateMachine::new();
    let mut settings = FrontendSettings {
        page_size: 5,
        punct_style: PunctStyle::Auto,
        camel_case_english: true,
        ..Default::default()
    };
    settings.page_keys.page_up_down = false;
    settings.page_keys.minus_equal = false;
    settings.page_keys.comma_period = false;
    settings.page_keys.brackets = true;

    input.apply_settings(&settings);
    assert_eq!(input.page_size(), 5);
    assert_eq!(input.punct_style(), PunctStyle::Auto);
    assert!(
        input
            .preview_key(
                vk('G'),
                &KeyModifiers {
                    shift: true,
                    ..Default::default()
                }
            )
            .eaten()
    );
}

/// Review Focus #5: UX Fixes #1 & #3
#[test]
fn v_mode_live_operators_and_informational_or_local_punct_guards() {
    // 1. v2016.8.8 (including '.' when fresh candidates are present)
    {
        let mut input = InputStateMachine::new();
        let start = apply_plain(&mut input, 'V');
        assert_eq!(start.action, KeyAction::StartSpecial);
        assert_eq!(start.special_mode, SpecialInputMode::Numbers);
        for ch in "2016".chars() {
            assert_eq!(apply_plain(&mut input, ch).action, KeyAction::Append);
        }
        assert!(input.apply_candidates(
            input.generation(),
            "v2016",
            &[Candidate {
                word: "2016".to_string(),
                consumed_keys: 5,
                local: true,
                informational: false,
            }],
        ));
        let dot = input.preview_key(VK_OEM_PERIOD, &mods_char('.'));
        assert_eq!(dot.action, KeyAction::Append);
        assert_eq!(dot.ascii, Some('.'));
        input.apply(&dot);
        assert_eq!(apply_plain(&mut input, '8').action, KeyAction::Append);
        let dot2 = input.preview_key(VK_OEM_PERIOD, &mods_char('.'));
        assert_eq!(dot2.action, KeyAction::Append);
        input.apply(&dot2);
        assert_eq!(apply_plain(&mut input, '8').action, KeyAction::Append);
        assert_eq!(input.raw_keys(), "v2016.8.8");
    }

    // 2. v12:34
    {
        let mut input = InputStateMachine::new();
        apply_plain(&mut input, 'V');
        for ch in "12".chars() {
            apply_plain(&mut input, ch);
        }
        let colon = apply_key(
            &mut input,
            VirtualKey(0xBA),
            &KeyModifiers {
                shift: true,
                character: Some(':'),
                ..Default::default()
            },
        );
        assert_eq!(colon.action, KeyAction::Append);
        assert_eq!(colon.ascii, Some(':'));
        apply_plain(&mut input, '3');
        apply_plain(&mut input, '4');
        assert_eq!(input.raw_keys(), "v12:34");
    }

    // 3. v1+2*3 (Shift+= -> '+', Shift+8 -> '*', plus '-'/'/'/'^'/'!'/'('/')')
    {
        let mut input = InputStateMachine::new();
        apply_plain(&mut input, 'V');
        apply_plain(&mut input, '1');
        assert!(input.apply_candidates(
            input.generation(),
            "v1",
            &[Candidate {
                word: "1".to_string(),
                consumed_keys: 2,
                local: true,
                informational: false,
            }],
        ));
        let plus = apply_key(
            &mut input,
            VK_OEM_PLUS,
            &KeyModifiers {
                shift: true,
                character: Some('+'),
                ..Default::default()
            },
        );
        assert_eq!(plus.action, KeyAction::Append);
        assert_eq!(plus.ascii, Some('+'));
        apply_plain(&mut input, '2');
        let mul = apply_key(
            &mut input,
            vk('8'),
            &KeyModifiers {
                shift: true,
                character: Some('*'),
                ..Default::default()
            },
        );
        assert_eq!(mul.action, KeyAction::Append);
        assert_eq!(mul.ascii, Some('*'));
        apply_plain(&mut input, '3');
        assert_eq!(input.raw_keys(), "v1+2*3");

        // All remaining v-mode live operators also return Append even with fresh candidates.
        for (key, shift, ch) in [
            (VK_OEM_MINUS, false, '-'),
            (VirtualKey(0xBF), false, '/'),
            (vk('6'), true, '^'),
            (vk('1'), true, '!'),
            (vk('9'), true, '('),
            (vk('0'), true, ')'),
        ] {
            let cur = input.raw_keys().to_string();
            assert!(input.apply_candidates(
                input.generation(),
                &cur,
                &[Candidate {
                    word: "x".to_string(),
                    consumed_keys: cur.len(),
                    local: true,
                    informational: false,
                }],
            ));
            let d = apply_key(
                &mut input,
                key,
                &KeyModifiers {
                    shift,
                    character: Some(ch),
                    ..Default::default()
                },
            );
            assert_eq!(d.action, KeyAction::Append, "expected Append for '{ch}'");
            assert_eq!(d.ascii, Some(ch));
        }
    }

    // 4. Normal pinyin mode: Shift + VK_OEM_PLUS must NOT trigger PageNext.
    {
        let mut input = InputStateMachine::new();
        input.set_page_size(2);
        apply_plain(&mut input, 'N');
        assert!(input.apply_candidates(
            input.generation(),
            "n",
            &[
                Candidate::new("你", 1),
                Candidate::new("呢", 1),
                Candidate::new("年", 1),
            ],
        ));
        let shift_plus = input.preview_key(
            VK_OEM_PLUS,
            &KeyModifiers {
                shift: true,
                character: Some('+'),
                ..Default::default()
            },
        );
        assert_ne!(shift_plus.action, KeyAction::PageNext);
        assert_eq!(shift_plus.action, KeyAction::CommitPunctuation);
    }

    // 5. Informational banner on 'u' + ',' commits "u，" with empty learning_text.
    {
        let mut input = InputStateMachine::new();
        input.set_page_keys(false, false, false, false);
        apply_plain(&mut input, 'U');
        let banner = "U模式输入。支持笔画（h/横，s/竖，p/撇，n/捺，z/折）、拆分（水+水+水=>淼）、笔画拆分混合输入，以及符号输入。";
        assert!(input.apply_candidates(
            input.generation(),
            "u",
            &[Candidate {
                word: banner.to_string(),
                consumed_keys: 1,
                local: true,
                informational: true,
            }],
        ));
        let comma = input.preview_key(VK_OEM_COMMA, &mods_char(','));
        assert_eq!(comma.action, KeyAction::CommitPunctuation);
        assert_eq!(comma.commit_text, "u，");
        assert!(comma.learning_text.is_empty());
    }

    // 6. Informational banner on 'v' + ',' commits "v，" with empty learning_text.
    {
        let mut input = InputStateMachine::new();
        input.set_page_keys(false, false, false, false);
        apply_plain(&mut input, 'V');
        let banner = "V模式输入。支持多种格式的数字、日期、时间以及公式等的输入。";
        assert!(input.apply_candidates(
            input.generation(),
            "v",
            &[Candidate {
                word: banner.to_string(),
                consumed_keys: 1,
                local: true,
                informational: true,
            }],
        ));
        let comma = input.preview_key(VK_OEM_COMMA, &mods_char(','));
        assert_eq!(comma.action, KeyAction::CommitPunctuation);
        assert_eq!(comma.commit_text, "v，");
        assert!(comma.learning_text.is_empty());
    }

    // 7. Inline local symbol candidate '①' + '。' commits "①。" with empty learning_text.
    {
        let mut input = InputStateMachine::new();
        input.set_page_keys(false, false, false, false);
        apply_plain(&mut input, 'Y');
        apply_plain(&mut input, 'I');
        assert!(input.apply_candidates(
            input.generation(),
            "yi",
            &[Candidate {
                word: "①".to_string(),
                consumed_keys: 2,
                local: true,
                informational: false,
            }],
        ));
        let period = input.preview_key(VK_OEM_PERIOD, &mods_char('.'));
        assert_eq!(period.action, KeyAction::CommitPunctuation);
        assert_eq!(period.commit_text, "①。");
        assert!(period.learning_text.is_empty());
    }
}

#[test]
fn shifted_digits_while_composing_emit_punctuation_not_candidate_selection() {
    for (digit, ch, expected_punct) in [
        ('1', '!', "！"),
        ('6', '^', "……"),
        ('9', '(', "（"),
    ] {
        let mut input = InputStateMachine::new();
        apply_plain(&mut input, 'N');
        apply_plain(&mut input, 'I');
        let cands: Vec<Candidate> = (1..=9)
            .map(|idx| Candidate::new(format!("词{idx}"), 2))
            .collect();
        assert!(input.apply_candidates(input.generation(), "ni", &cands));

        let shifted = input.preview_key(
            vk(digit),
            &KeyModifiers {
                shift: true,
                character: Some(ch),
                ..Default::default()
            },
        );
        assert_eq!(
            shifted.action,
            KeyAction::CommitPunctuation,
            "Shift+{digit} ({ch}) should commit punctuation"
        );
        assert_eq!(shifted.punctuation, expected_punct);
        assert_eq!(shifted.commit_text, format!("词1{expected_punct}"));
        assert_eq!(shifted.learning_text, "词1");

        // Unshifted digit still selects the matching candidate.
        let unshifted = input.preview_key(vk(digit), &mods_char(digit));
        assert_eq!(unshifted.action, KeyAction::CommitCandidate);
        assert_eq!(unshifted.commit_text, format!("词{digit}"));
    }

    // While loading (no fresh candidates), Shift+1 also commits raw+punctuation rather than "ni1".
    let mut loading_input = InputStateMachine::new();
    apply_plain(&mut loading_input, 'N');
    apply_plain(&mut loading_input, 'I');
    let loading_bang = loading_input.preview_key(
        vk('1'),
        &KeyModifiers {
            shift: true,
            character: Some('!'),
            ..Default::default()
        },
    );
    assert_eq!(loading_bang.action, KeyAction::CommitPunctuation);
    assert_eq!(loading_bang.commit_text, "ni！");
}

