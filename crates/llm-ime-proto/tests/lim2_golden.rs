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
