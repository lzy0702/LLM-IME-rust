use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use llm_ime_proto::{
    BackendSettings, BackendSettingsPatch, CharsetMode, DevicePreference, FrontendSettings,
    FrontendSettingsPatch, ModelCatalog, NextModelSource, PageKeySettings, ProtoError, PunctStyle,
    normalize_device_preference, resolve_next_model, scan_model_catalog,
};
use serde_json::json;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "llm-ime-proto-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn env_from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    let map: HashMap<&'a str, &'a str> = pairs.iter().copied().collect();
    move |key| map.get(key).map(|v| (*v).to_string())
}

#[test]
fn backend_defaults_differ_from_frontend_charset() {
    let be = BackendSettings::default();
    let fe = FrontendSettings::default();

    assert_eq!(be.charset, CharsetMode::Simplified);
    assert_eq!(fe.charset, CharsetMode::Off);
    assert_eq!(be.punct_style, PunctStyle::Full);
    assert_eq!(be.page_size, 9);
    assert_eq!(be.font_size, 14);
    assert_eq!(be.device, DevicePreference::Auto);
    assert_eq!(be.model, "");
    assert_eq!(be.context_size, 4096);
    assert_eq!(be.context_slots, 4);
    assert!(!be.fuzzy);
    assert!(be.jianpin);
    assert!(be.auto_correct);
    assert!(!be.shuangpin);
    assert!(!be.camel_case_english);
    assert_eq!(
        be.page_keys,
        PageKeySettings {
            comma_period: true,
            minus_equal: true,
            brackets: false,
            page_up_down: true,
        }
    );
}

#[test]
fn normalize_device_preference_maps_aliases_case_insensitively() {
    assert_eq!(
        normalize_device_preference("auto"),
        Some(DevicePreference::Auto)
    );
    assert_eq!(
        normalize_device_preference("CPU"),
        Some(DevicePreference::Cpu)
    );
    assert_eq!(
        normalize_device_preference("igpu"),
        Some(DevicePreference::IGpu)
    );
    assert_eq!(
        normalize_device_preference("npu"),
        Some(DevicePreference::Npu)
    );
    assert_eq!(
        normalize_device_preference("dgpu"),
        Some(DevicePreference::DGpu)
    );
    assert_eq!(
        normalize_device_preference("CUDA"),
        Some(DevicePreference::DGpu)
    );
    assert_eq!(
        normalize_device_preference("gpu"),
        Some(DevicePreference::IGpu)
    );
    assert_eq!(
        normalize_device_preference("Vulkan"),
        Some(DevicePreference::IGpu)
    );
    assert_eq!(normalize_device_preference(""), None);
    assert_eq!(normalize_device_preference("tpu"), None);
}

#[test]
fn to_and_apply_frontend_settings_round_trip() {
    let mut be = BackendSettings::default();
    let patch = FrontendSettingsPatch {
        fuzzy: Some(true),
        jianpin: Some(false),
        auto_correct: Some(false),
        shuangpin: Some(true),
        camel_case_english: Some(true),
        charset: Some(CharsetMode::Traditional),
        punct_style: Some(PunctStyle::Auto),
        page_size: Some(12), // clamped to 9
        font_size: Some(4),  // clamped to 8
        page_keys: Some(PageKeySettings {
            comma_period: false,
            minus_equal: false,
            brackets: true,
            page_up_down: false,
        }),
    };
    be.apply_frontend_patch(&patch);

    assert!(be.fuzzy);
    assert!(!be.jianpin);
    assert!(!be.auto_correct);
    assert!(be.shuangpin);
    assert!(be.camel_case_english);
    assert_eq!(be.page_size, 9);
    assert_eq!(be.font_size, 8);

    let fe = be.to_frontend_settings();
    assert_eq!(fe.charset, CharsetMode::Traditional);
    assert_eq!(fe.punct_style, PunctStyle::Auto);
    assert_eq!(fe.page_size, 9);
    assert_eq!(fe.font_size, 8);
    assert!(fe.camel_case_english);
    assert_eq!(fe.page_keys, patch.page_keys.unwrap());
}

#[test]
fn load_lenient_reads_env_and_legacy_aliases_then_json_overlay() {
    let dir = TempDir::new("env-overlay");
    let path = dir.path().join("settings.json");

    // Legacy aliases apply when primary env vars are unset.
    let s = BackendSettings::load_lenient(
        &path,
        env_from(&[
            ("LLM_IME_FUZZY", "TRUE"),
            ("LLM_IME_JIANPIN", "0"),
            ("LLM_IME_BACKEND", "cuda"),
            ("LLM_IME_CONTEXT_SIZE", "2048"),
            ("LLM_IME_SLOTS", "3"),
            ("LLM_IME_CHARSET", "traditional"),
            ("LLM_IME_PUNCT_STYLE", "half"),
            ("LLM_IME_PAGE_SIZE", "5"),
            ("LLM_IME_FONT_SIZE", "20"),
        ]),
    );
    assert!(s.fuzzy);
    assert!(!s.jianpin);
    assert_eq!(s.device, DevicePreference::DGpu);
    assert_eq!(s.context_size, 2048);
    assert_eq!(s.context_slots, 3);
    assert_eq!(s.charset, CharsetMode::Traditional);
    assert_eq!(s.punct_style, PunctStyle::Half);
    assert_eq!(s.page_size, 5);
    assert_eq!(s.font_size, 20);

    // Primary env vars override legacy aliases.
    let s2 = BackendSettings::load_lenient(
        &path,
        env_from(&[
            ("LLM_IME_DEVICE", "vulkan"),
            ("LLM_IME_BACKEND", "cpu"),
            ("LLM_IME_CTX", "6144"),
            ("LLM_IME_CONTEXT_SIZE", "1024"),
        ]),
    );
    assert_eq!(s2.device, DevicePreference::IGpu);
    assert_eq!(s2.context_size, 6144);

    // settings.json overrides env, including empty model string clearing a prior value.
    fs::write(
        &path,
        r#"{"device":"gpu","contextSize":3072,"model":"custom.gguf","fuzzy":false}"#,
    )
    .unwrap();
    let s3 = BackendSettings::load_lenient(
        &path,
        env_from(&[
            ("LLM_IME_FUZZY", "1"),
            ("LLM_IME_DEVICE", "cpu"),
            ("LLM_IME_CTX", "5000"),
        ]),
    );
    assert!(!s3.fuzzy);
    assert_eq!(s3.device, DevicePreference::IGpu);
    assert_eq!(s3.context_size, 3072);
    assert_eq!(s3.model, "custom.gguf");

    fs::write(&path, r#"{"model":""}"#).unwrap();
    let s4 = BackendSettings::load_lenient(&path, env_from(&[]));
    assert_eq!(s4.model, "");
}

#[test]
fn settings_clamp64_overflow_and_corrupt_json_fallback() {
    let dir = TempDir::new("clamp64");
    let path = dir.path().join("settings.json");

    for raw_ctx in ["4294967296", "99999999999999999999", "1e30"] {
        fs::write(&path, format!(r#"{{"contextSize":{raw_ctx}}}"#)).unwrap();
        let s = BackendSettings::load_lenient(&path, env_from(&[]));
        assert_eq!(
            s.context_size, 8192,
            "contextSize={raw_ctx} must saturate to 8192, not wrap"
        );
    }

    for raw_ctx in ["-1", "-4294967296", "-1e30", "0", "512"] {
        fs::write(&path, format!(r#"{{"contextSize":{raw_ctx}}}"#)).unwrap();
        let s = BackendSettings::load_lenient(&path, env_from(&[]));
        assert_eq!(
            s.context_size, 1024,
            "contextSize={raw_ctx} must clamp to 1024"
        );
    }

    // Corrupt JSON falls back cleanly to env defaults.
    fs::write(&path, "{not-valid-json").unwrap();
    let s = BackendSettings::load_lenient(&path, env_from(&[("LLM_IME_PAGE_SIZE", "6")]));
    assert_eq!(s.page_size, 6);
    assert_eq!(s.context_size, 4096);

    // Wrong field types fall back individually.
    fs::write(
        &path,
        r#"{"contextSize":"big","device":"unknown","charset":"big5","pageSize":7,"model":123}"#,
    )
    .unwrap();
    let s = BackendSettings::load_lenient(&path, env_from(&[]));
    assert_eq!(s.context_size, 4096);
    assert_eq!(s.device, DevicePreference::Auto);
    assert_eq!(s.charset, CharsetMode::Simplified);
    assert_eq!(s.page_size, 7);
    assert_eq!(s.model, "");
}

#[test]
fn save_atomic_writes_and_replaces_without_leaving_tmp() {
    let dir = TempDir::new("save-atomic");
    let nested = dir.path().join("nested").join("settings.json");
    let settings = BackendSettings {
        fuzzy: true,
        device: DevicePreference::DGpu,
        model: "a.gguf".to_string(),
        context_size: 2048,
        ..BackendSettings::default()
    };
    settings.save_atomic(&nested).expect("save_atomic succeeds");
    assert!(!nested.with_extension("json.tmp").exists());
    let reloaded = BackendSettings::load_lenient(&nested, env_from(&[]));
    assert_eq!(reloaded, settings);

    // Verify ProtoError::Io is Clone + PartialEq + Eq.
    let io_err = ProtoError::Io("disk full".into());
    assert_eq!(io_err.clone(), ProtoError::Io("disk full".into()));
}

#[test]
fn settings_clamp64_overflow_and_strict_http_patch_validation() {
    let model_dir = TempDir::new("patch-models");
    fs::write(model_dir.path().join("alpha.gguf"), b"1234").unwrap();
    let catalog = scan_model_catalog(Some(model_dir.path()), None);

    // Valid patch with model selection.
    let patch = BackendSettingsPatch::validate_http_strict(
        &json!({
            "fuzzy": true,
            "charset": "traditional",
            "punctStyle": "half",
            "pageSize": 5,
            "fontSize": 18,
            "contextSize": 2048,
            "contextSlots": 1,
            "device": "dgpu",
            "model": "alpha.gguf",
            "pageKeys": { "commaPeriod": false }
        }),
        Some(&catalog),
    )
    .expect("valid patch");

    let mut s = BackendSettings::default();
    s.apply_backend_patch(&patch);
    assert!(s.fuzzy);
    assert_eq!(s.charset, CharsetMode::Traditional);
    assert_eq!(s.punct_style, PunctStyle::Half);
    assert_eq!(s.page_size, 5);
    assert_eq!(s.font_size, 18);
    assert_eq!(s.context_size, 2048);
    assert_eq!(s.context_slots, 1);
    assert_eq!(s.device, DevicePreference::DGpu);
    assert_eq!(s.model, "alpha.gguf");
    assert!(!s.page_keys.comma_period);
    assert!(s.page_keys.minus_equal);

    // Empty model string clears override.
    let clear = BackendSettingsPatch::validate_http_strict(&json!({"model": ""}), Some(&catalog))
        .expect("empty model allowed");
    s.apply_backend_patch(&clear);
    assert_eq!(s.model, "");

    // contextSlots in 1..=8 are all accepted and applied cleanly.
    for slots in 1u8..=8 {
        let p = BackendSettingsPatch::validate_http_strict(
            &json!({"contextSlots": slots}),
            Some(&catalog),
        )
        .unwrap_or_else(|e| panic!("contextSlots={slots} should be valid: {e}"));
        assert_eq!(p.context_slots, Some(slots));
        s.apply_backend_patch(&p);
        assert_eq!(s.context_slots, slots);
    }

    // Invalid payloads rejected.
    for bad in [
        json!([]),
        json!({"pageSize": 4.5}),
        json!({"pageSize": 0}),
        json!({"pageSize": 10}),
        json!({"fontSize": 7}),
        json!({"fontSize": 33}),
        json!({"contextSize": 512}),
        json!({"contextSize": 9000}),
        json!({"contextSlots": 0}),
        json!({"contextSlots": 9}),
        json!({"device": "cuda"}),
        json!({"device": "tpu"}),
        json!({"charset": "big5"}),
        json!({"punctStyle": "mixed"}),
        json!({"model": "../evil.gguf"}),
        json!({"model": "sub/alpha.gguf"}),
        json!({"model": "missing.gguf"}),
        json!({"fuzzy": "true"}),
        json!({"pageKeys": {"brackets": 1}}),
    ] {
        assert!(
            BackendSettingsPatch::validate_http_strict(&bad, Some(&catalog)).is_err(),
            "expected error for {bad}"
        );
    }

    // Without catalog, traversal is still rejected while safe filename is allowed.
    assert!(BackendSettingsPatch::validate_http_strict(&json!({"model": "../evil.gguf"}), None).is_err());
    assert!(BackendSettingsPatch::validate_http_strict(&json!({"model": "alpha.gguf"}), None).is_ok());
}

#[test]
fn scan_model_catalog_sorts_strips_crlf_and_handles_fallbacks() {
    let dir = TempDir::new("catalog");
    let model_dir = dir.path().join("model");
    fs::create_dir_all(&model_dir).unwrap();
    fs::write(model_dir.join("zeta.GGUF"), b"12345").unwrap();
    fs::write(model_dir.join("alpha.gguf"), b"12").unwrap();
    fs::write(model_dir.join("notes.txt"), b"ignore").unwrap();
    let default_file = dir.path().join("model-default.txt");
    fs::write(&default_file, "  zeta.GGUF\t\r\n").unwrap();

    let catalog = scan_model_catalog(Some(&model_dir), Some(&default_file));
    assert!(catalog.error.is_empty());
    assert_eq!(catalog.entries.len(), 2);
    assert_eq!(catalog.entries[0].id, "alpha.gguf");
    assert_eq!(catalog.entries[0].name, "alpha");
    assert_eq!(catalog.entries[0].size_bytes, 2);
    assert!(!catalog.entries[0].is_default);
    assert_eq!(catalog.entries[1].id, "zeta.GGUF");
    assert_eq!(catalog.entries[1].name, "zeta");
    assert_eq!(catalog.entries[1].size_bytes, 5);
    assert!(catalog.entries[1].is_default);
    assert_eq!(catalog.default_id, "zeta.GGUF");

    assert!(catalog.is_model_id("alpha.gguf"));
    assert!(!catalog.is_model_id("../alpha.gguf"));
    assert!(!catalog.is_model_id(""));

    // Path outside catalog dir with same leaf name returns None.
    let inside = model_dir.join("alpha.gguf").to_string_lossy().to_string();
    let outside = dir.path().join("alpha.gguf").to_string_lossy().to_string();
    assert_eq!(
        catalog.catalog_id_for_path(&inside),
        Some("alpha.gguf".to_string())
    );
    assert_eq!(catalog.catalog_id_for_path(&outside), None);

    // Missing or nonexistent default falls back to first sorted entry.
    fs::write(&default_file, "does-not-exist.gguf\r\n").unwrap();
    let fallback = scan_model_catalog(Some(&model_dir), Some(&default_file));
    assert_eq!(fallback.default_id, "alpha.gguf");
    assert!(fallback.entries[0].is_default);

    // Empty dir falls back to historical MNN model ID and sets error.
    let empty_dir = TempDir::new("empty-models");
    let empty = scan_model_catalog(Some(empty_dir.path()), None);
    assert!(!empty.error.is_empty());
    assert_eq!(empty.default_id, "MNN-Pocket-0.3B-Instruct-Q4_1.gguf");
    assert!(empty.entries.is_empty());

    // Unresolved dir sets error.
    let unresolved = scan_model_catalog(None, None);
    assert!(!unresolved.error.is_empty());
    assert_eq!(unresolved, ModelCatalog {
        dir: String::new(),
        error: unresolved.error.clone(),
        entries: Vec::new(),
        default_id: String::new(),
    });
}

#[test]
fn resolve_next_model_follows_vbs_priority() {
    let dir = TempDir::new("next-model");
    let model_dir = dir.path().join("model");
    fs::create_dir_all(&model_dir).unwrap();
    fs::write(model_dir.join("pkg.gguf"), b"1").unwrap();
    let catalog = scan_model_catalog(Some(&model_dir), None);

    let pkg_env = dir.path().join("package.env");
    let ses_env = dir.path().join("session.env");

    // 1. model-default when neither env file exists
    let r = resolve_next_model(&catalog, Some(&pkg_env), Some(&ses_env));
    assert_eq!(r.source, NextModelSource::ModelDefault);
    assert_eq!(
        PathBuf::from(&r.path),
        model_dir.join("pkg.gguf")
    );

    // 2. package-env overrides model-default
    fs::write(&pkg_env, "LLM_IME_MODEL=C:\\pkg\\override.gguf\r\n").unwrap();
    let r = resolve_next_model(&catalog, Some(&pkg_env), Some(&ses_env));
    assert_eq!(r.source, NextModelSource::PackageEnv);
    assert_eq!(r.path, "C:\\pkg\\override.gguf");

    // 3. session-env overrides package-env
    fs::write(&ses_env, "LLM_IME_MODEL=C:\\session\\chosen.gguf\n").unwrap();
    let r = resolve_next_model(&catalog, Some(&pkg_env), Some(&ses_env));
    assert_eq!(r.source, NextModelSource::SessionEnv);
    assert_eq!(r.path, "C:\\session\\chosen.gguf");

    // 4. empty catalog dir with no env yields None
    let empty_catalog = ModelCatalog::default();
    let r = resolve_next_model(&empty_catalog, None, None);
    assert_eq!(r.source, NextModelSource::None);
    assert_eq!(r.path, "");
}

#[test]
fn resolve_unix_socket_path_falls_back_over_100_utf8_bytes_and_preserves_slash_in_launch_config() {
    use llm_ime_proto::{
        BackendLaunchConfig, DevicePreference, MAX_UNIX_SOCKET_PATH_BYTES,
        default_macos_data_dir, normalize_device_preference, resolve_unix_socket_path,
    };

    assert_eq!(
        normalize_device_preference("metal"),
        Some(DevicePreference::IGpu)
    );
    assert_eq!(
        normalize_device_preference("METAL"),
        Some(DevicePreference::IGpu)
    );
    assert_eq!(
        default_macos_data_dir(Some("/Users/alice")),
        Some(PathBuf::from(
            "/Users/alice/Library/Application Support/llm-ime"
        ))
    );
    assert_eq!(default_macos_data_dir(Some("   ")), None);
    assert_eq!(default_macos_data_dir(None), None);

    let short_dir = Path::new("/Users/al/Library/Application Support/llm-ime");
    let preferred = resolve_unix_socket_path(short_dir, 501, None);
    assert_eq!(preferred, short_dir.join("runtime/lim2.sock"));
    assert!(preferred.as_os_str().as_encoded_bytes().len() <= MAX_UNIX_SOCKET_PATH_BYTES);

    let long_user = "u".repeat(70);
    let long_dir = PathBuf::from(format!(
        "/Users/{long_user}/Library/Application Support/llm-ime"
    ));
    let fallback = resolve_unix_socket_path(&long_dir, 501, None);
    assert_eq!(fallback, PathBuf::from("/tmp/llm-ime-501/lim2.sock"));

    let overridden = resolve_unix_socket_path(&long_dir, 501, Some(" /custom/test.sock \n"));
    assert_eq!(overridden, PathBuf::from("/custom/test.sock"));

    let launch_txt = "/Users/a/Library/Input Methods/LlmIme.app/Contents/Resources/start-backend.sh\n\
                      /Users/a/Library/Input Methods/LlmIme.app/Contents/Helpers\n\
                      # llm-ime-installer\n\
                      /Users/a/Library/Application Support/llm-ime\n\
                      /Users/a/Library/Application Support/llm-ime/runtime/lim2.sock\n";
    let cfg = BackendLaunchConfig::parse_and_retarget(launch_txt, None).unwrap();
    assert_eq!(
        cfg.pipe_path,
        "/Users/a/Library/Application Support/llm-ime/runtime/lim2.sock"
    );
}

#[test]
fn dual_dir_model_catalog_preserves_json_schema_and_resolves_bundled_default_without_external_override()
 {
    use llm_ime_proto::{NextModelSource, resolve_next_model, scan_model_catalog_multi};

    let tmp = TempDir::new("dual-catalog");
    let user_dir = tmp.path().join("user-models");
    let bundled_dir = tmp.path().join("Resources/model");
    fs::create_dir_all(&user_dir).unwrap();
    fs::create_dir_all(&bundled_dir).unwrap();

    // Bundled default + duplicate overridden in user_dir
    let bundled_only = bundled_dir.join("Qwen3-0.6B-IQ4_XS.gguf");
    let bundled_dup = bundled_dir.join("shared.gguf");
    let user_dup = user_dir.join("SHARED.gguf");
    fs::write(&bundled_only, b"1234").unwrap();
    fs::write(&bundled_dup, b"12").unwrap();
    fs::write(&user_dup, b"12345678").unwrap();
    let bundled_default_txt = bundled_dir.join("model-default.txt");
    fs::write(&bundled_default_txt, "Qwen3-0.6B-IQ4_XS.gguf\n").unwrap();

    let catalog = scan_model_catalog_multi(
        &user_dir,
        &[&user_dir, &bundled_dir],
        &[&user_dir.join("model-default.txt"), &bundled_default_txt],
    );
    assert!(catalog.error.is_empty());
    assert_eq!(catalog.dir, user_dir.to_string_lossy());
    assert_eq!(catalog.entries.len(), 2);
    assert_eq!(catalog.default_id, "Qwen3-0.6B-IQ4_XS.gguf");

    // User dir wins on case-insensitive collision and carries 8-byte size
    let shared_entry = catalog
        .entries
        .iter()
        .find(|e| e.id.eq_ignore_ascii_case("shared.gguf"))
        .unwrap();
    assert_eq!(shared_entry.size_bytes, 8);
    assert_eq!(
        catalog.resolved_path_for_id(&shared_entry.id),
        Some(user_dup)
    );

    // Bundled model resolves cleanly without tripping external-override detection
    assert_eq!(
        catalog.resolved_path_for_id("Qwen3-0.6B-IQ4_XS.gguf"),
        Some(bundled_only.clone())
    );
    assert_eq!(
        catalog.catalog_id_for_path(&bundled_only.to_string_lossy()),
        Some("Qwen3-0.6B-IQ4_XS.gguf".to_string())
    );
    let next = resolve_next_model(&catalog, None, None);
    assert_eq!(next.source, NextModelSource::ModelDefault);
    assert_eq!(PathBuf::from(&next.path), bundled_only);

    // JSON output must NOT leak resolvedPath
    let json_val = serde_json::to_value(&catalog).unwrap();
    assert!(json_val["entries"][0].get("resolvedPath").is_none());
    assert!(json_val["entries"][0].get("resolved_path").is_none());
}

