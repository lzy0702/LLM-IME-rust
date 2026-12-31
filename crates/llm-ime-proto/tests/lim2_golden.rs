use llm_ime_proto::{
    CharsetMode, ClientFrame, ClientMsg, FrontendSettings, FrontendSettingsPatch, LIM2_MAGIC,
    LIM2_PROTO_VERSION, MAX_FRAME_BYTES, PageKeySettings, ProtoError, PunctStyle, RpcError,
    RpcErrorCode, ServerFrame, ServerPush, ServerResp, WireCandidate, decode_lim2_header,
    decode_lim2_payload, encode_lim2_frame,
};

fn roundtrip_client(frame: &ClientFrame) {
    let bytes = encode_lim2_frame(frame).expect("encode client frame");
    let len = decode_lim2_header(bytes[..8].try_into().unwrap()).expect("decode client header");
    assert_eq!(len, bytes.len() - 8);
    let decoded: ClientFrame = decode_lim2_payload(&bytes[8..]).expect("decode client payload");
    assert_eq!(&decoded, frame);
}

fn roundtrip_server(frame: &ServerFrame) {
    let bytes = encode_lim2_frame(frame).expect("encode server frame");
    let len = decode_lim2_header(bytes[..8].try_into().unwrap()).expect("decode server header");
    assert_eq!(len, bytes.len() - 8);
    let decoded: ServerFrame = decode_lim2_payload(&bytes[8..]).expect("decode server payload");
    assert_eq!(&decoded, frame);
}

#[test]
fn lim2_constants_match_spec() {
    assert_eq!(LIM2_MAGIC, *b"LIM2");
    assert_eq!(LIM2_PROTO_VERSION, 1);
    assert_eq!(MAX_FRAME_BYTES, 4 * 1024 * 1024);
}

#[test]
fn lim2_client_frame_all_variants_roundtrip() {
    let patch = FrontendSettingsPatch {
        fuzzy: Some(true),
        jianpin: Some(false),
        auto_correct: Some(true),
        shuangpin: Some(false),
        camel_case_english: Some(true),
        charset: Some(CharsetMode::Traditional),
        punct_style: Some(PunctStyle::Auto),
        page_size: Some(7),
        font_size: Some(16),
        page_keys: Some(PageKeySettings {
            comma_period: false,
            minus_equal: true,
            brackets: true,
            page_up_down: false,
        }),
    };

    let frames = vec![
        ClientFrame {
            req_id: 1,
            msg: ClientMsg::Hello {
                proto_ver: LIM2_PROTO_VERSION,
                session_id: "s1".to_string(),
                warmup: true,
            },
        },
        ClientFrame {
            req_id: 2,
            msg: ClientMsg::QueryCandidates {
                session_id: "s1".to_string(),
                generation: 42,
                raw_keys: "nihao".to_string(),
                limit: 512,
            },
        },
        ClientFrame {
            req_id: 3,
            msg: ClientMsg::CancelGeneration {
                session_id: "s1".to_string(),
                up_to_generation: 41,
            },
        },
        ClientFrame {
            req_id: 4,
            msg: ClientMsg::Commit {
                session_id: "s1".to_string(),
                text: "你好".to_string(),
                is_new: true,
                update: true,
                learn: true,
            },
        },
        ClientFrame {
            req_id: 5,
            msg: ClientMsg::ResetSession {
                session_id: "s1".to_string(),
            },
        },
        ClientFrame {
            req_id: 6,
            msg: ClientMsg::GetSettings,
        },
        ClientFrame {
            req_id: 7,
            msg: ClientMsg::PatchSettings(patch),
        },
        ClientFrame {
            req_id: 8,
            msg: ClientMsg::Ping,
        },
    ];

    for frame in &frames {
        roundtrip_client(frame);
    }
}

#[test]
fn lim2_server_frame_all_variants_roundtrip() {
    let settings = FrontendSettings {
        page_size: 5,
        font_size: 18,
        page_keys: PageKeySettings {
            comma_period: true,
            minus_equal: false,
            brackets: true,
            page_up_down: true,
        },
        camel_case_english: true,
        punct_style: PunctStyle::Half,
        charset: CharsetMode::Simplified,
    };

    let frames = vec![
        ServerFrame::Response {
            req_id: 1,
            settings_epoch: 10,
            result: Ok(ServerResp::Welcome {
                proto_ver: LIM2_PROTO_VERSION,
                session_id: "s1".to_string(),
                settings: settings.clone(),
            }),
        },
        ServerFrame::Response {
            req_id: 2,
            settings_epoch: 10,
            result: Ok(ServerResp::Candidates {
                generation: 42,
                total: 2,
                items: vec![
                    WireCandidate {
                        word: "你好".to_string(),
                        consumed_keys: 5,
                    },
                    WireCandidate {
                        word: "你".to_string(),
                        consumed_keys: 2,
                    },
                ],
                punct_style: PunctStyle::Full,
            }),
        },
        ServerFrame::Response {
            req_id: 3,
            settings_epoch: 10,
            result: Ok(ServerResp::Cancelled { generation: 41 }),
        },
        ServerFrame::Response {
            req_id: 4,
            settings_epoch: 11,
            result: Ok(ServerResp::Committed {
                committed_text: Some("你好".to_string()),
                punct_style: PunctStyle::Auto,
            }),
        },
        ServerFrame::Response {
            req_id: 5,
            settings_epoch: 11,
            result: Ok(ServerResp::Settings(settings.clone())),
        },
        ServerFrame::Response {
            req_id: 6,
            settings_epoch: 11,
            result: Ok(ServerResp::Ack),
        },
        ServerFrame::Response {
            req_id: 7,
            settings_epoch: 11,
            result: Err(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: "bad req".to_string(),
            }),
        },
        ServerFrame::Response {
            req_id: 8,
            settings_epoch: 11,
            result: Err(RpcError {
                code: RpcErrorCode::VersionMismatch,
                message: "mismatch".to_string(),
            }),
        },
        ServerFrame::Response {
            req_id: 9,
            settings_epoch: 11,
            result: Err(RpcError {
                code: RpcErrorCode::InvalidSettingsPatch,
                message: "invalid patch".to_string(),
            }),
        },
        ServerFrame::Response {
            req_id: 10,
            settings_epoch: 11,
            result: Err(RpcError {
                code: RpcErrorCode::PermissionDenied,
                message: "low integrity".to_string(),
            }),
        },
        ServerFrame::Response {
            req_id: 11,
            settings_epoch: 11,
            result: Err(RpcError {
                code: RpcErrorCode::EngineFailure,
                message: "engine error".to_string(),
            }),
        },
        ServerFrame::Response {
            req_id: 12,
            settings_epoch: 11,
            result: Err(RpcError {
                code: RpcErrorCode::Internal,
                message: "internal".to_string(),
            }),
        },
        ServerFrame::Push(ServerPush::SettingsChanged {
            settings_epoch: 12,
            settings,
        }),
    ];

    for frame in &frames {
        roundtrip_server(frame);
    }
}

#[test]
fn lim2_rejects_4mib_plus_1_without_alloc() {
    let over: [u8; 8] = [b'L', b'I', b'M', b'2', 0x01, 0x00, 0x40, 0x00];
    assert_eq!(decode_lim2_header(over), Err(ProtoError::FrameTooLarge));

    let exact: [u8; 8] = [b'L', b'I', b'M', b'2', 0x00, 0x00, 0x40, 0x00];
    assert_eq!(decode_lim2_header(exact), Ok(4_194_304));

    let bad_magic: [u8; 8] = [b'L', b'I', b'M', b'1', 0x00, 0x00, 0x00, 0x00];
    assert_eq!(decode_lim2_header(bad_magic), Err(ProtoError::BadMagic));
}

#[test]
fn lim2_golden_bytes_lock_variant_discriminants() {
    // ClientMsg::Hello { proto_ver: 1, session_id: "s1", warmup: true } (variant 0)
    let hello = ClientFrame {
        req_id: 1,
        msg: ClientMsg::Hello {
            proto_ver: 1,
            session_id: "s1".to_string(),
            warmup: true,
        },
    };
    assert_eq!(
        encode_lim2_frame(&hello).unwrap(),
        vec![
            b'L', b'I', b'M', b'2', 7, 0, 0, 0, // header (len = 7)
            1, // req_id = 1
            0, // ClientMsg::Hello discriminant = 0
            1, // proto_ver = 1
            2, b's', b'1', // session_id = "s1"
            1,    // warmup = true
        ]
    );

    // ClientMsg::QueryCandidates { session_id: "s1", generation: 1, raw_keys: "a", limit: 512 } (variant 1)
    let query = ClientFrame {
        req_id: 2,
        msg: ClientMsg::QueryCandidates {
            session_id: "s1".to_string(),
            generation: 1,
            raw_keys: "a".to_string(),
            limit: 512,
        },
    };
    assert_eq!(
        encode_lim2_frame(&query).unwrap(),
        vec![
            b'L', b'I', b'M', b'2', 10, 0, 0, 0, // header (len = 10)
            2, // req_id = 2
            1, // ClientMsg::QueryCandidates discriminant = 1
            2, b's', b'1', // session_id = "s1"
            1,    // generation = 1
            1, b'a', // raw_keys = "a"
            0x80, 0x04, // limit = 512 (ULEB128)
        ]
    );

    // ClientMsg::CancelGeneration { session_id: "s1", up_to_generation: 1 } (variant 2)
    let cancel = ClientFrame {
        req_id: 3,
        msg: ClientMsg::CancelGeneration {
            session_id: "s1".to_string(),
            up_to_generation: 1,
        },
    };
    assert_eq!(
        encode_lim2_frame(&cancel).unwrap(),
        vec![
            b'L', b'I', b'M', b'2', 6, 0, 0, 0, // header (len = 6)
            3, // req_id = 3
            2, // ClientMsg::CancelGeneration discriminant = 2
            2, b's', b'1', // session_id = "s1"
            1,    // up_to_generation = 1
        ]
    );

    // ClientMsg::Commit { session_id: "s1", text: "a", is_new: true, update: true, learn: false } (variant 3)
    let commit = ClientFrame {
        req_id: 4,
        msg: ClientMsg::Commit {
            session_id: "s1".to_string(),
            text: "a".to_string(),
            is_new: true,
            update: true,
            learn: false,
        },
    };
    assert_eq!(
        encode_lim2_frame(&commit).unwrap(),
        vec![
            b'L', b'I', b'M', b'2', 10, 0, 0, 0, // header (len = 10)
            4, // req_id = 4
            3, // ClientMsg::Commit discriminant = 3
            2, b's', b'1', // session_id = "s1"
            1, b'a', // text = "a"
            1,    // is_new = true
            1,    // update = true
            0,    // learn = false
        ]
    );

    // RpcErrorCode::PermissionDenied (variant 3) inside ServerFrame::Response
    let perm_denied = ServerFrame::Response {
        req_id: 7,
        settings_epoch: 1,
        result: Err(RpcError {
            code: RpcErrorCode::PermissionDenied,
            message: "no".to_string(),
        }),
    };
    assert_eq!(
        encode_lim2_frame(&perm_denied).unwrap(),
        vec![
            b'L', b'I', b'M', b'2', 8, 0, 0, 0, // header (len = 8)
            0, // ServerFrame::Response discriminant = 0
            7, // req_id = 7
            1, // settings_epoch = 1
            1, // Result::Err discriminant = 1
            3, // RpcErrorCode::PermissionDenied discriminant = 3
            2, b'n', b'o', // message = "no"
        ]
    );
}

fn lim2_client_mjs_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("scripts/lib/lim2-client.mjs")
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn run_node_encode(json_spec: &str) -> Vec<u8> {
    let script = lim2_client_mjs_path();
    let out = std::process::Command::new("node")
        .arg(&script)
        .arg("--selftest-encode")
        .arg(json_spec)
        .output()
        .expect("spawn node for --selftest-encode");
    assert!(
        out.status.success(),
        "node --selftest-encode failed (status={}): stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let hex = String::from_utf8(out.stdout)
        .expect("utf8 stdout")
        .trim()
        .to_string();
    assert_eq!(hex.len() % 2, 0, "odd hex length: {hex}");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn run_node_decode(payload: &[u8]) -> serde_json::Value {
    let script = lim2_client_mjs_path();
    let out = std::process::Command::new("node")
        .arg(&script)
        .arg("--selftest-decode")
        .arg(to_hex(payload))
        .output()
        .expect("spawn node for --selftest-decode");
    assert!(
        out.status.success(),
        "node --selftest-decode failed (status={}): stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("utf8 stdout");
    serde_json::from_str(&text).expect("valid json from node --selftest-decode")
}

#[test]
fn lim2_node_encode_matches_rust_golden_bytes() {
    let cases: Vec<(&str, ClientFrame)> = vec![
        (
            r#"{"reqId":1,"msg":{"type":"Hello","protoVer":1,"sessionId":"s1","warmup":true}}"#,
            ClientFrame {
                req_id: 1,
                msg: ClientMsg::Hello {
                    proto_ver: LIM2_PROTO_VERSION,
                    session_id: "s1".to_string(),
                    warmup: true,
                },
            },
        ),
        (
            r#"{"reqId":2,"msg":{"type":"QueryCandidates","sessionId":"sess-α","generation":300,"rawKeys":"nihao","limit":512}}"#,
            ClientFrame {
                req_id: 2,
                msg: ClientMsg::QueryCandidates {
                    session_id: "sess-α".to_string(),
                    generation: 300,
                    raw_keys: "nihao".to_string(),
                    limit: 512,
                },
            },
        ),
        (
            r#"{"reqId":3,"msg":{"type":"CancelGeneration","sessionId":"s1","upToGeneration":41}}"#,
            ClientFrame {
                req_id: 3,
                msg: ClientMsg::CancelGeneration {
                    session_id: "s1".to_string(),
                    up_to_generation: 41,
                },
            },
        ),
        (
            r#"{"reqId":4,"msg":{"type":"Commit","sessionId":"s1","text":"你好世界","isNew":true,"update":true,"learn":false}}"#,
            ClientFrame {
                req_id: 4,
                msg: ClientMsg::Commit {
                    session_id: "s1".to_string(),
                    text: "你好世界".to_string(),
                    is_new: true,
                    update: true,
                    learn: false,
                },
            },
        ),
        (
            r#"{"reqId":5,"msg":{"type":"GetSettings"}}"#,
            ClientFrame {
                req_id: 5,
                msg: ClientMsg::GetSettings,
            },
        ),
        (
            r#"{"reqId":6,"msg":{"type":"Ping"}}"#,
            ClientFrame {
                req_id: 6,
                msg: ClientMsg::Ping,
            },
        ),
    ];

    for (json_spec, expected_frame) in cases {
        let rust_bytes = encode_lim2_frame(&expected_frame).expect("rust encode");
        let node_bytes = run_node_encode(json_spec);
        assert_eq!(
            node_bytes, rust_bytes,
            "byte mismatch for case: {json_spec}"
        );
    }
}

#[test]
fn lim2_node_decode_matches_rust_server_frames() {
    let settings = FrontendSettings {
        page_size: 7,
        font_size: 16,
        page_keys: PageKeySettings {
            comma_period: true,
            minus_equal: false,
            brackets: true,
            page_up_down: true,
        },
        camel_case_english: true,
        punct_style: PunctStyle::Half,
        charset: CharsetMode::Traditional,
    };

    // Welcome
    let welcome = ServerFrame::Response {
        req_id: 1,
        settings_epoch: 10,
        result: Ok(ServerResp::Welcome {
            proto_ver: LIM2_PROTO_VERSION,
            session_id: "s1".to_string(),
            settings: settings.clone(),
        }),
    };
    let welcome_frame = encode_lim2_frame(&welcome).unwrap();
    let decoded_welcome = run_node_decode(&welcome_frame[8..]);
    assert_eq!(decoded_welcome["kind"], "Response");
    assert_eq!(decoded_welcome["reqId"], 1);
    assert_eq!(decoded_welcome["settingsEpoch"], 10);
    assert_eq!(decoded_welcome["ok"]["type"], "Welcome");
    assert_eq!(decoded_welcome["ok"]["protoVer"], 1);
    assert_eq!(decoded_welcome["ok"]["sessionId"], "s1");
    assert_eq!(decoded_welcome["ok"]["settings"]["pageSize"], 7);
    assert_eq!(decoded_welcome["ok"]["settings"]["fontSize"], 16);
    assert_eq!(decoded_welcome["ok"]["settings"]["pageKeys"]["commaPeriod"], true);
    assert_eq!(decoded_welcome["ok"]["settings"]["pageKeys"]["minusEqual"], false);
    assert_eq!(decoded_welcome["ok"]["settings"]["pageKeys"]["brackets"], true);
    assert_eq!(decoded_welcome["ok"]["settings"]["pageKeys"]["pageUpDown"], true);
    assert_eq!(decoded_welcome["ok"]["settings"]["camelCaseEnglish"], true);
    assert_eq!(decoded_welcome["ok"]["settings"]["punctStyle"], "half");
    assert_eq!(decoded_welcome["ok"]["settings"]["charset"], "traditional");

    // Candidates (multi-byte Chinese UTF-8 & PunctStyle)
    let candidates = ServerFrame::Response {
        req_id: 2,
        settings_epoch: 10,
        result: Ok(ServerResp::Candidates {
            generation: 300,
            total: 2,
            items: vec![
                WireCandidate {
                    word: "你好世界".to_string(),
                    consumed_keys: 11,
                },
                WireCandidate {
                    word: "我们".to_string(),
                    consumed_keys: 5,
                },
            ],
            punct_style: PunctStyle::Auto,
        }),
    };
    let cand_frame = encode_lim2_frame(&candidates).unwrap();
    let decoded_cand = run_node_decode(&cand_frame[8..]);
    assert_eq!(decoded_cand["kind"], "Response");
    assert_eq!(decoded_cand["ok"]["type"], "Candidates");
    assert_eq!(decoded_cand["ok"]["generation"], 300);
    assert_eq!(decoded_cand["ok"]["total"], 2);
    assert_eq!(decoded_cand["ok"]["punctStyle"], "auto");
    assert_eq!(decoded_cand["ok"]["items"][0]["word"], "你好世界");
    assert_eq!(decoded_cand["ok"]["items"][0]["consumedKeys"], 11);
    assert_eq!(decoded_cand["ok"]["items"][1]["word"], "我们");
    assert_eq!(decoded_cand["ok"]["items"][1]["consumedKeys"], 5);

    // Cancelled
    let cancelled = ServerFrame::Response {
        req_id: 3,
        settings_epoch: 10,
        result: Ok(ServerResp::Cancelled { generation: 41 }),
    };
    let cancel_frame = encode_lim2_frame(&cancelled).unwrap();
    let decoded_cancel = run_node_decode(&cancel_frame[8..]);
    assert_eq!(decoded_cancel["kind"], "Response");
    assert_eq!(decoded_cancel["ok"]["type"], "Cancelled");
    assert_eq!(decoded_cancel["ok"]["generation"], 41);

    // Committed
    let committed = ServerFrame::Response {
        req_id: 4,
        settings_epoch: 11,
        result: Ok(ServerResp::Committed {
            committed_text: Some("你好".to_string()),
            punct_style: PunctStyle::Full,
        }),
    };
    let commit_frame = encode_lim2_frame(&committed).unwrap();
    let decoded_commit = run_node_decode(&commit_frame[8..]);
    assert_eq!(decoded_commit["kind"], "Response");
    assert_eq!(decoded_commit["ok"]["type"], "Committed");
    assert_eq!(decoded_commit["ok"]["committedText"], "你好");
    assert_eq!(decoded_commit["ok"]["punctStyle"], "full");

    // Push(SettingsChanged)
    let push = ServerFrame::Push(ServerPush::SettingsChanged {
        settings_epoch: 12,
        settings,
    });
    let push_frame = encode_lim2_frame(&push).unwrap();
    let decoded_push = run_node_decode(&push_frame[8..]);
    assert_eq!(decoded_push["kind"], "Push");
    assert_eq!(decoded_push["push"]["type"], "SettingsChanged");
    assert_eq!(decoded_push["push"]["settingsEpoch"], 12);
    assert_eq!(decoded_push["push"]["settings"]["punctStyle"], "half");
    assert_eq!(decoded_push["push"]["settings"]["charset"], "traditional");

    // Err(RpcError { code: PermissionDenied, .. })
    let err_frame = ServerFrame::Response {
        req_id: 7,
        settings_epoch: 13,
        result: Err(RpcError {
            code: RpcErrorCode::PermissionDenied,
            message: "low integrity denied".to_string(),
        }),
    };
    let err_bytes = encode_lim2_frame(&err_frame).unwrap();
    let decoded_err = run_node_decode(&err_bytes[8..]);
    assert_eq!(decoded_err["kind"], "Response");
    assert_eq!(decoded_err["reqId"], 7);
    assert_eq!(decoded_err["settingsEpoch"], 13);
    assert_eq!(decoded_err["err"]["code"], "PermissionDenied");
    assert_eq!(decoded_err["err"]["message"], "low integrity denied");
}

