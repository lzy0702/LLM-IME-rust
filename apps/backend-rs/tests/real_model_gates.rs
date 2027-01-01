//! Phase 2 Task 13: Real-model & 708k-dictionary performance/quality gates.
//!
//! All tests are `#[ignore]` and driven by:
//! - `LLM_IME_GATE_MODEL`
//! - `LLM_IME_GATE_ASSETS`
//! - `LLM_IME_GATE_BACKEND_EXE`
//! - optional `LLM_IME_GATE_DEVICE` (defaults to `"cpu"`).

use std::fs;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use llm_ime_be_core::user_lexicon::{MAX_WORD_COUNT, NGRAM_MAX_PAIRS};
use llm_ime_be_core::{
    compute_retained_user_tokens, CandidateEngine, CharIndex, Dict, PinyinOptions, UserLexicon,
};

fn env_path(name: &str) -> PathBuf {
    std::env::var(name).map(PathBuf::from).unwrap_or_default()
}

fn temp_gate_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "llm_ime_real_gate_{tag}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&dir);
    dir
}

struct DirCleanup(PathBuf);

impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn p95(mut samples: Vec<f64>) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((0.95 * (samples.len() as f64)).ceil() as usize)
        .saturating_sub(1)
        .min(samples.len() - 1);
    samples[idx]
}

fn current_rss_mb() -> f64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(kb) = line
                    .strip_prefix("VmRSS:")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|kb_str| kb_str.parse::<f64>().ok())
                {
                    return kb / 1024.0;
                }
            }
        }
        0.0
    }
    #[cfg(windows)]
    {
        use std::mem::size_of;
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        counters.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok = unsafe {
            K32GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        };
        if ok != 0 {
            (counters.WorkingSetSize as f64) / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
    #[cfg(all(not(target_os = "linux"), not(windows)))]
    {
        0.0
    }
}

#[cfg(windows)]
#[derive(Debug)]
struct ReplayCase {
    id: String,
    keys: String,
    context: String,
    must_contain: Vec<String>,
    must_not_contain: Vec<String>,
    category: String,
    profile: String,
}

#[cfg(windows)]
fn split_semi(s: &str) -> Vec<String> {
    s.split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "-")
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(windows)]
fn load_replay_cases(path: &std::path::Path) -> Vec<ReplayCase> {
    let content = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let mut out = Vec::new();
    for line in content.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        assert!(
            parts.len() >= 7,
            "replay case expects >=7 tab-separated columns: {line}"
        );
        let profile = parts
            .get(7)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_owned();
        out.push(ReplayCase {
            id: parts[0].trim().to_owned(),
            keys: parts[1].to_owned(),
            context: parts[2].trim().to_owned(),
            must_contain: split_semi(parts[3]),
            must_not_contain: split_semi(parts[4]),
            category: parts[5].trim().to_owned(),
            profile,
        });
    }
    out
}

fn fill_full_lexicon(lex: &mut UserLexicon) {
    const FIRST: [char; 32] = [
        '你', '我', '中', '今', '人', '北', '开', '测', '公', '政', '音', '线', '季', '苹', '安',
        '银', '上', '下', '大', '小', '天', '地', '风', '云', '山', '水', '火', '木', '金', '土',
        '东', '西',
    ];
    const BODY: [char; 16] = [
        '一', '二', '三', '四', '五', '六', '七', '八', '九', '十', '百', '千', '万', '亿', '零',
        '元',
    ];
    for i in 0..MAX_WORD_COUNT {
        // 4-char CJK words (injective over 0..16,384) whose characters all exist in 8105.dict.yaml
        // so first-syllable buckets (512 words/bucket) are genuinely populated.
        let c0 = FIRST[i & 0x1F];
        let c1 = BODY[(i >> 5) & 0xF];
        let c2 = BODY[(i >> 9) & 0xF];
        let c3 = BODY[(i >> 13) & 0xF];
        let word = format!("{c0}{c1}{c2}{c3}");
        lex.counts_mut().insert(word, ((i % 100) + 1) as u32);
    }
    for i in 0..NGRAM_MAX_PAIRS {
        // Must satisfy `ctx <= 3 chars` and `<= 8 next entries per ctx`: 512 * 8 = 4,096 pairs.
        let ctx = format!("{:03x}", i / 8);
        let next = format!("下词{}", BODY[i % 8]);
        lex.ngrams_mut()
            .entry(ctx)
            .or_default()
            .insert(next, ((i % 16) + 1) as u32);
    }
}

fn fill_t8_worst_case_ngrams(lex: &mut UserLexicon) {
    // Spec §4.7 / §5 T8 persistence gate: 4,096 legal worst-case n-gram pairs
    // (3-char ctx, 8-char astral/CJK next, 8 entries per ctx, 10-digit count).
    lex.counts_mut().insert("词零".to_owned(), 1);
    for i in 0..NGRAM_MAX_PAIRS {
        let ctx = format!("{:03x}", i / 8);
        let next = format!("𠮷𠮷𠮷𠮷𠮷𠮷𠮷{}", i % 8);
        lex.ngrams_mut()
            .entry(ctx)
            .or_default()
            .insert(next, 2_147_483_647);
    }
}

#[test]
#[ignore = "requires 708k ms_dict.tsv in LLM_IME_GATE_ASSETS"]
fn user_words_t1_to_t10_full_708k_dict() {
    let assets = env_path("LLM_IME_GATE_ASSETS");
    let ms_dict_path = assets.join("dict").join("ms_dict.tsv");
    assert!(
        ms_dict_path.is_file(),
        "LLM_IME_GATE_ASSETS/dict/ms_dict.tsv not found: {}",
        ms_dict_path.display()
    );

    let dir = temp_gate_dir("user_words");
    let _cleanup = DirCleanup(dir.clone());

    let dict = Dict::load(&ms_dict_path).expect("load 708k ms_dict.tsv");
    let ci = CharIndex::load(&assets.join("pinyin")).expect("load pinyin CharIndex");

    // Cold static word set build: < 300ms and delta RSS < 64 MB.
    let rss_before = current_rss_mb();
    let cold_start = Instant::now();
    assert!(dict.contains_word("你好"), "T8 cold contains_word failed");
    let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;
    let rss_delta = (current_rss_mb() - rss_before).max(0.0);
    println!("T8 cold static set build: {cold_ms:.2} ms, delta RSS={rss_delta:.2} MB");
    assert!(cold_ms < 300.0, "cold static set build exceeded 300ms: {cold_ms:.2}ms");
    assert!(
        rss_delta < 64.0,
        "cold static set delta RSS exceeded 64MB: {rss_delta:.2}MB"
    );

    // T1: prompt words cap 50, count desc / word asc, V2 drops static duplicates.
    let mut t1 = UserLexicon::new(true);
    for i in 0..61 {
        t1.counts_mut().insert(format!("w{i:02}"), i as u32 + 1);
    }
    let top = t1.build_prompt_words(&dict, 50);
    assert_eq!(top.len(), 50, "T1 cap 50");
    assert_eq!(top[0], "w60", "T1 highest count first");

    let mut t1_dup = UserLexicon::new(true);
    t1_dup.counts_mut().insert("你好".to_owned(), 50);
    t1_dup.counts_mut().insert("自造新词".to_owned(), 10);
    let filtered = t1_dup.build_prompt_words(&dict, 50);
    assert!(!filtered.contains(&"你好".to_owned()), "T1 V2 drops static dup");
    assert!(filtered.contains(&"自造新词".to_owned()), "T1 V2 keeps non-dict");

    let mut t1_v1 = UserLexicon::new(false);
    t1_v1.counts_mut().insert("你好".to_owned(), 50);
    assert!(
        t1_v1.build_prompt_words(&dict, 50).contains(&"你好".to_owned()),
        "T1 V2=0 keeps static words"
    );

    // T2: observe_commit learns words and conditional n-grams.
    let mut t2 = UserLexicon::new(true);
    assert!(t2.observe_commit("今天", "测试新词", &ci));
    assert_eq!(t2.counts().get("测试新词").copied().unwrap_or(0), 1);

    // T3: monotonic stack delta and n-gram confidence.
    assert!(UserLexicon::stack_delta(10) > UserLexicon::stack_delta(1));
    assert!(UserLexicon::ngram_confidence(4) > UserLexicon::ngram_confidence(1));

    // T4: global 4096 n-gram cap.
    let mut t4 = UserLexicon::new(true);
    for i in 0..4097 {
        t4.add_ngram(&format!("c{i:04}"), "目标词");
    }
    let t4_pairs: usize = t4.ngrams().values().map(|m| m.len()).sum();
    assert_eq!(t4_pairs, NGRAM_MAX_PAIRS, "T4 global n-gram cap 4096");

    // T5-T7: corrupted JSON resilience (clears lexicon, does not panic, returns true).
    let bad_path = dir.join("bad_user_words.json");
    fs::write(&bad_path, "{broken json").expect("write bad json");
    let mut t_bad = UserLexicon::new(true);
    t_bad.counts_mut().insert("残留词".to_owned(), 9);
    assert!(
        t_bad.load(&bad_path, Some(&ci)),
        "T5-T7 load on corrupt JSON should handle gracefully"
    );
    assert!(
        t_bad.counts().is_empty(),
        "T5-T7 corrupt JSON load must clear stale counts"
    );
    assert!(
        t_bad.ngrams().is_empty(),
        "T5-T7 corrupt JSON load must keep ngrams empty"
    );

    // T8 (spec §4.7 / §5): 4,096 worst-case N-grams section <= 384 KiB and persist+load P95 < 30ms.
    let mut worst_ng = UserLexicon::new(true);
    fill_t8_worst_case_ngrams(&mut worst_ng);
    assert_eq!(
        worst_ng.ngrams().values().map(|m| m.len()).sum::<usize>(),
        NGRAM_MAX_PAIRS
    );
    let worst_path = dir.join("t8_worst_ngrams.json");
    worst_ng
        .persist(&worst_path, None)
        .expect("persist T8 worst ngrams");
    let worst_bytes = fs::metadata(&worst_path).expect("stat T8 worst").len();
    assert!(
        worst_bytes <= 384 * 1024 + 1024,
        "T8 worst-case n-gram JSON exceeded budget: {worst_bytes} B"
    );
    let mut persist_load_ms = Vec::with_capacity(20);
    for i in 0..20u32 {
        worst_ng.counts_mut().insert("词零".to_owned(), i + 1);
        let start = Instant::now();
        worst_ng
            .persist(&worst_path, None)
            .expect("persist T8 worst lexicon");
        let mut reloaded = UserLexicon::new(true);
        assert!(reloaded.load(&worst_path, None), "reload T8 worst lexicon");
        assert_eq!(
            reloaded.ngrams().values().map(|m| m.len()).sum::<usize>(),
            NGRAM_MAX_PAIRS
        );
        persist_load_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let pl_p95 = p95(persist_load_ms);
    println!("T8 worst-case 4,096 n-grams persist+load P95: {pl_p95:.2} ms ({worst_bytes} B)");
    assert!(
        pl_p95 < 30.0,
        "T8 persist+load P95 exceeded 30ms: {pl_p95:.2}ms"
    );

    // T8 full capacity: 16,384 words + 4,096 N-grams cold index init <= 300ms.
    let mut full = UserLexicon::new(true);
    fill_full_lexicon(&mut full);
    assert_eq!(full.counts().len(), MAX_WORD_COUNT);
    let full_pairs: usize = full.ngrams().values().map(|m| m.len()).sum();
    assert_eq!(full_pairs, NGRAM_MAX_PAIRS);

    let cold_start = Instant::now();
    let cold_hits = full.lookup_by_first_syllable(&ci, &["ce".to_owned()]);
    let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;
    println!("T8 cold index init: {cold_ms:.2} ms (hits={})", cold_hits.len());
    assert!(
        !cold_hits.is_empty() && cold_ms <= 300.0,
        "T8 cold index init failed or exceeded 300ms: {cold_ms:.2}ms"
    );

    // T8: per-key CandidateEngine::generate delta (full vs empty) P95 <= 0.5ms.
    let engine = CandidateEngine::new(&dict, &ci, None);
    let empty = UserLexicon::new(true);
    let op = PinyinOptions {
        jianpin: true,
        auto_correct: true,
        fuzzy: false,
        shuangpin: false,
    };
    let probes = [
        "nihao",
        "women",
        "zhongguo",
        "jintiantianqi",
        "rengongzhineng",
        "beijing",
        "kaifa",
        "ceshi",
    ];
    let mut empty_samples = Vec::with_capacity(probes.len() * 5);
    let mut full_samples = Vec::with_capacity(probes.len() * 5);
    for _ in 0..5 {
        for key in probes {
            let s0 = Instant::now();
            let _ = engine.generate(key, &op, None, None, Some(&empty), Some("今天"));
            empty_samples.push(s0.elapsed().as_secs_f64() * 1000.0);

            let s1 = Instant::now();
            let _ = engine.generate(key, &op, None, None, Some(&full), Some("今天"));
            full_samples.push(s1.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let empty_p95 = p95(empty_samples);
    let full_p95 = p95(full_samples);
    let delta_p95 = full_p95 - empty_p95;
    println!(
        "T8 generate P95 empty={empty_p95:.3}ms full={full_p95:.3}ms delta={delta_p95:.3}ms"
    );
    assert!(
        delta_p95 <= 0.5,
        "T8 per-key latency delta exceeded 0.5ms: {delta_p95:.3}ms"
    );

    // T9-T10: idempotent round-trip of persisted full lexicon.
    let snap = full.take_snapshot();
    let json_a = UserLexicon::serialize_snapshot(&snap);
    let t10_path = dir.join("t10_roundtrip.json");
    UserLexicon::write_atomic(&t10_path, &json_a).expect("T9 atomic write");
    let mut t10 = UserLexicon::new(true);
    assert!(t10.load(&t10_path, Some(&ci)), "T10 reload");
    assert_eq!(t10.counts().len(), MAX_WORD_COUNT);
    assert_eq!(
        t10.ngrams().values().map(|m| m.len()).sum::<usize>(),
        NGRAM_MAX_PAIRS
    );
}

#[cfg(windows)]
mod gate_proc {
    use std::fs::{self, File};
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    pub struct BackendInstance {
        pub port: u16,
        pub data_dir: PathBuf,
        child: Child,
    }

    impl Drop for BackendInstance {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = fs::remove_dir_all(&self.data_dir);
        }
    }

    impl BackendInstance {
        pub fn spawn(
            exe: &Path,
            model: &Path,
            assets: &Path,
            device: &str,
            ctx: &str,
            base_port: u16,
        ) -> Self {
            Self::spawn_with_options(exe, model, assets, device, ctx, None, None, base_port)
        }

        #[allow(clippy::too_many_arguments)]
        pub fn spawn_with_options(
            exe: &Path,
            model: &Path,
            assets: &Path,
            device: &str,
            ctx: &str,
            slots: Option<&str>,
            user_words_fixture: Option<&Path>,
            base_port: u16,
        ) -> Self {
            let pid = std::process::id();
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let data_dir =
                std::env::temp_dir().join(format!("llm_ime_replay_gate_{pid}_{nanos}"));
            let _ = fs::create_dir_all(&data_dir);
            if let Some(fixture) = user_words_fixture.filter(|p| p.is_file()) {
                fs::copy(fixture, data_dir.join("user-words.json"))
                    .expect("stage user-words.json fixture");
            }
            let pipe = format!(r"\\.\pipe\llm_ime_replay_gate_{pid}_{nanos}");
            let requested_port = base_port + (pid as u16 % 400);
            let log_path = data_dir.join("backend.log");
            let stdout_file = File::create(&log_path).expect("create backend log");
            let stderr_file = stdout_file.try_clone().expect("clone backend log");

            let mut cmd = Command::new(exe);
            cmd.env("LLM_IME_PIPE", &pipe)
                .env("LLM_IME_PORT", requested_port.to_string())
                .env("LLM_IME_DATA_DIR", &data_dir)
                .env("LLM_IME_MODEL_PATH", model)
                .env("LLM_IME_MODEL", model)
                .env("LLM_IME_ASSETS_DIR", assets)
                .env("LLM_IME_DEVICE", device)
                .env("LLM_IME_CTX", ctx)
                .stdout(Stdio::from(stdout_file))
                .stderr(Stdio::from(stderr_file));
            if let Some(s) = slots {
                cmd.env("LLM_IME_SLOTS", s);
            }
            let child = cmd.spawn().expect("spawn llm_ime_backend.exe");

            let mut inst = Self {
                port: requested_port,
                data_dir,
                child,
            };
            inst.wait_ready();
            inst
        }

        fn wait_ready(&mut self) {
            let discovery = self.data_dir.join("runtime").join("server.json");
            let deadline = Instant::now() + Duration::from_secs(90);
            while Instant::now() < deadline {
                if let Ok(Some(status)) = self.child.try_wait() {
                    let log = fs::read_to_string(self.data_dir.join("backend.log"))
                        .unwrap_or_default();
                    panic!("backend exited early ({status}): {log}");
                }
                if let Some(val) = discovery
                    .is_file()
                    .then(|| fs::read_to_string(&discovery).ok())
                    .flatten()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                {
                    if let Some(p) = val.get("port").and_then(|v| v.as_u64()) {
                        self.port = p as u16;
                    }
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            panic!("backend ready timeout waiting for {}", discovery.display());
        }
    }

    pub fn http_json(port: u16, method: &str, path: &str, body: &str) -> serde_json::Value {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("HTTP connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .expect("set_read_timeout");
        let req = if body.is_empty() {
            format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            )
        } else {
            format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        stream.write_all(req.as_bytes()).expect("HTTP write");
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).expect("HTTP read");
        let text = String::from_utf8_lossy(&resp).into_owned();
        let idx = text.find("\r\n\r\n").expect("HTTP header end");
        serde_json::from_str(&text[idx + 4..]).expect("HTTP JSON body")
    }
}

#[test]
#[ignore = "requires Windows real model, assets, and compiled llm_ime_backend.exe"]
fn real_model_replay_gate() {
    #[cfg(not(windows))]
    {
        eprintln!("skipping real_model_replay_gate on non-Windows host");
    }
    #[cfg(windows)]
    {
        let model = env_path("LLM_IME_GATE_MODEL");
        let assets = env_path("LLM_IME_GATE_ASSETS");
        let exe = env_path("LLM_IME_GATE_BACKEND_EXE");
        let device = std::env::var("LLM_IME_GATE_DEVICE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "cpu".to_owned());

        let replay_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("backend-cpp")
            .join("test")
            .join("replay");
        let cases_path = replay_dir.join("cases.tsv");
        let fixture_path = replay_dir.join("fixtures").join("user_words.json");
        let cases = load_replay_cases(&cases_path);
        assert!(!cases.is_empty(), "no replay cases loaded");

        let backend = gate_proc::BackendInstance::spawn_with_options(
            &exe,
            &model,
            &assets,
            &device,
            "4096",
            Some("4"),
            Some(&fixture_path),
            42100,
        );
        let mut positive = 0usize;
        let mut acc1 = 0usize;
        let mut hit5 = 0usize;
        let mut positive_forbidden_fires = 0usize;
        let mut redline_cases = 0usize;
        let mut redline_fires = 0usize;

        for case in &cases {
            let fuzzy = case.profile == "fuzzy";
            let shuangpin = case.profile == "shuangpin";
            let _ = gate_proc::http_json(
                backend.port,
                "POST",
                "/api/settings",
                &format!(
                    "{{\"fuzzy\":{fuzzy},\"shuangpin\":{shuangpin},\"camelCaseEnglish\":false}}"
                ),
            );
            let session_body = serde_json::json!({ "sessionId": "replay-gate" }).to_string();
            let _ = gate_proc::http_json(backend.port, "POST", "/api/ime/reset", &session_body);
            if case.context != "-" {
                let body = serde_json::json!({
                    "sessionId": "replay-gate",
                    "text": case.context,
                    "new": true,
                    "learn": false
                })
                .to_string();
                let _ = gate_proc::http_json(backend.port, "POST", "/api/ime/commit", &body);
            }
            let cand_body = serde_json::json!({
                "sessionId": "replay-gate",
                "keys": case.keys
            })
            .to_string();
            let resp = gate_proc::http_json(backend.port, "POST", "/api/ime/candidates", &cand_body);
            let top5: Vec<String> = resp["candidates"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .take(5)
                        .filter_map(|item| item.get("word").and_then(|w| w.as_str()))
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();

            if case.category == "positive" {
                positive += 1;
                let is_acc1 = top5
                    .first()
                    .map(|w| case.must_contain.iter().any(|m| m == w))
                    .unwrap_or(false);
                let is_hit5 = case.must_contain.iter().any(|m| top5.contains(m));
                let forbidden_fired = case.must_not_contain.iter().any(|m| top5.contains(m));
                if is_acc1 {
                    acc1 += 1;
                }
                if is_hit5 {
                    hit5 += 1;
                }
                if forbidden_fired {
                    positive_forbidden_fires += 1;
                }
                println!(
                    "model {:<16} positive top5={top5:?} {}{}",
                    case.id,
                    if is_acc1 {
                        "ACC1"
                    } else if is_hit5 {
                        "HIT5"
                    } else {
                        "MISS"
                    },
                    if forbidden_fired { " [MUST_NOT_FIRE]" } else { "" }
                );
            } else {
                redline_cases += 1;
                let fired = case.must_not_contain.iter().any(|m| top5.contains(m));
                if fired {
                    redline_fires += 1;
                }
                println!(
                    "model {:<16} redline top5={top5:?} {}",
                    case.id,
                    if fired { "FIRE" } else { "INTACT" }
                );
            }
        }

        println!(
            "SUMMARY model: positive={positive} acc1={acc1}/{positive} hit5={hit5}/{positive} pos_forbidden_fires={positive_forbidden_fires} redline_cases={redline_cases} redline_fires={redline_fires}/{redline_cases}"
        );
        assert!(acc1 >= 16, "real-model replay acc1 below gate: {acc1}/17");
        assert_eq!(hit5, 17, "real-model replay hit5 below gate: {hit5}/17");
        assert_eq!(
            positive_forbidden_fires, 0,
            "real-model positive must_not_contain fired: {positive_forbidden_fires}"
        );
        assert_eq!(
            redline_fires, 0,
            "real-model replay redline fired: {redline_fires}/11"
        );
    }
}

#[test]
#[ignore = "requires Windows real model (MiniCPM5 or MNN), assets, and compiled llm_ime_backend.exe"]
fn real_model_chat_template_and_context_25pct_retention() {
    // Verify exact hysteresis retention formula from llm-ime-be-core:
    // - At n_ctx=4096 (max_count=4032), 25% target is 1008 > prompt_len(120) + 512(floor) = 632,
    //   so retained user tokens == 1008 - 120 = 888.
    let retained_4096 = compute_retained_user_tokens(120, 4096);
    assert_eq!(
        retained_4096, 888,
        "retained_4096 should match 25% target minus prompt_len"
    );
    // - At n_ctx=1024 (max_count=960), trigger=864, hysteresis=192, safe_ceiling=672;
    //   floor target max(240, 120+512)=632 <= 672, so retained user tokens == 632 - 120 = 512.
    let retained_1024 = compute_retained_user_tokens(120, 1024);
    assert_eq!(
        retained_1024, 512,
        "retained_1024 should match 512-token user tail floor capped by safe_ceiling"
    );

    #[cfg(not(windows))]
    {
        eprintln!("skipping live chat template & trim gate on non-Windows host");
    }
    #[cfg(windows)]
    {
        let model = env_path("LLM_IME_GATE_MODEL");
        let assets = env_path("LLM_IME_GATE_ASSETS");
        let exe = env_path("LLM_IME_GATE_BACKEND_EXE");
        let device = std::env::var("LLM_IME_GATE_DEVICE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "cpu".to_owned());

        // Use ctx 1024 so a ~10.6KB CJK commit crosses the 90% trim threshold.
        // Also verifies GGUF models with large tokenizer.chat_template (e.g. MiniCPM5 9,062 bytes)
        // tokenize the system prompt cleanly (> 0 context tokens) and decode candidates normally.
        use std::io::Read;
        let mut model_prefix = Vec::new();
        fs::File::open(&model)
            .unwrap_or_else(|e| panic!("LLM_IME_GATE_MODEL missing or unreadable ({}): {e}", model.display()))
            .take(16 * 1024 * 1024)
            .read_to_end(&mut model_prefix)
            .unwrap_or_else(|e| panic!("failed reading GGUF header ({}): {e}", model.display()));
        let has_chat_template_key = model_prefix
            .windows(b"tokenizer.chat_template".len())
            .any(|w| w == b"tokenizer.chat_template");
        println!(
            "chat_template gate: model={} has_tokenizer_chat_template_key={has_chat_template_key}",
            model.display()
        );
        assert!(
            !model_prefix.is_empty(),
            "LLM_IME_GATE_MODEL is missing or empty: {}",
            model.display()
        );

        let backend = gate_proc::BackendInstance::spawn(&exe, &model, &assets, &device, "1024", 42200);
        let status_before = gate_proc::http_json(backend.port, "GET", "/api/status", "");
        let ctx_before = status_before
            .get("contextTokenCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        assert!(
            ctx_before > 0,
            "chat template prompt tokenization returned 0 contextTokenCount"
        );

        let base = "今天天气很好我们去北京旅游看看国宝博物馆和长城还有吃炸酱面吃烤串再去后海吃海鲜\
还有出租车和高铁票都要提前买好酒店也要提前预定出行前查天气预报带雨衣防晒霜帽子和防晒衣\
都要带上给孩子带水带零食和湿巾记得带上身份证和充电卡手机充电器移动电源照片移动硬盘办公包";
        let mut big_text = base.to_owned();
        for _ in 0..5 {
            big_text.push_str(&big_text.clone());
        }
        let commit_body = serde_json::json!({
            "sessionId": "template-trim-gate",
            "text": big_text,
            "new": true,
            "learn": false
        })
        .to_string();
        let _ = gate_proc::http_json(backend.port, "POST", "/api/ime/commit", &commit_body);

        let status_after = gate_proc::http_json(backend.port, "GET", "/api/status", "");
        let ctx_after = status_after
            .get("contextTokenCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let cand_body = serde_json::json!({
            "sessionId": "template-trim-gate",
            "keys": "nihao"
        })
        .to_string();
        let cand_resp =
            gate_proc::http_json(backend.port, "POST", "/api/ime/candidates", &cand_body);
        let cand_count = cand_resp["candidates"].as_array().map(|a| a.len()).unwrap_or(0);
        assert!(cand_count > 0, "candidates empty after chat-template decode and trim");
        assert!(
            ctx_after < 1024 && ctx_after >= ctx_before,
            "expected trim to retain context within hysteresis bounds: before={ctx_before} after={ctx_after}"
        );
    }
}

#[test]
#[ignore = "requires Windows real model, assets, and compiled llm_ime_backend.exe"]
fn real_model_multislot_focus_and_mode_d_gate() {
    assert!(
        !llm_ime_be_core::BASE_PROMPT
            .to_ascii_lowercase()
            .contains("nvidia"),
        "BASE_PROMPT must not contain overfitted nvidia example"
    );

    #[cfg(not(windows))]
    {
        eprintln!("skipping real_model_multislot_focus_and_mode_d_gate on non-Windows host");
    }
    #[cfg(windows)]
    {
        let model = env_path("LLM_IME_GATE_MODEL");
        let assets = env_path("LLM_IME_GATE_ASSETS");
        let exe = env_path("LLM_IME_GATE_BACKEND_EXE");
        let device = std::env::var("LLM_IME_GATE_DEVICE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "cpu".to_owned());

        let backend = gate_proc::BackendInstance::spawn_with_options(
            &exe,
            &model,
            &assets,
            &device,
            "2048",
            Some("4"),
            None,
            42300,
        );

        let settings_resp = gate_proc::http_json(backend.port, "GET", "/api/settings", "");
        let slots = settings_resp["settings"]["contextSlots"]
            .as_u64()
            .unwrap_or(0);
        assert_eq!(slots, 4, "expected 4 configured resident focus slots");

        let commit_ctx = |sid: &str, text: &str| {
            let body = serde_json::json!({
                "sessionId": sid,
                "text": text,
                "new": true,
                "learn": false
            })
            .to_string();
            let _ = gate_proc::http_json(backend.port, "POST", "/api/ime/commit", &body);
        };
        let warmup_sid = |sid: &str| -> serde_json::Value {
            let body = serde_json::json!({ "sessionId": sid }).to_string();
            gate_proc::http_json(backend.port, "POST", "/api/ime/warmup", &body)
        };
        let query_cands = |sid: &str, keys: &str| -> Vec<(String, Option<f64>)> {
            let body = serde_json::json!({ "sessionId": sid, "keys": keys }).to_string();
            let resp = gate_proc::http_json(backend.port, "POST", "/api/ime/candidates", &body);
            resp["candidates"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .take(5)
                        .filter_map(|item| {
                            let w = item.get("word")?.as_str()?.to_owned();
                            let mp = item.get("modelProb").and_then(|v| v.as_f64());
                            Some((w, mp))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let read_ctx_text = || -> (String, String) {
            let snap = gate_proc::http_json(backend.port, "GET", "/api/context", "");
            let sid = snap["sessionId"].as_str().unwrap_or("").to_owned();
            let text: String = snap["context"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| e.get("t").and_then(|t| t.as_str()))
                        .collect()
                })
                .unwrap_or_default();
            (sid, text)
        };

        // 1. Populate 3 resident focus slots (`tsf-focus-math`, `tsf-focus-meeting`, `tsf-focus-en`).
        commit_ctx("tsf-focus-math", "论文严格推导了质能方程的数学");
        commit_ctx("tsf-focus-meeting", "经过三轮磋商双方终于达成了广泛");
        commit_ctx("tsf-focus-en", "clear the ");

        // Switch back to resident `tsf-focus-math` -> 0ms resident slot hit (`restoredFromSnapshot=true`).
        let sw_math = warmup_sid("tsf-focus-math");
        assert_eq!(sw_math["activated"].as_bool(), Some(true));
        assert_eq!(sw_math["restoredFromSnapshot"].as_bool(), Some(true));
        let took_math_ms = sw_math["tookMs"].as_f64().unwrap_or(999.0);
        println!("resident switch -> tsf-focus-math tookMs={took_math_ms:.3}ms");
        assert!(
            took_math_ms < 10.0,
            "resident slot switch should be near-0ms without KV deserialization, took {took_math_ms:.3}ms"
        );
        let (active_sid, math_ctx) = read_ctx_text();
        assert_eq!(active_sid, "tsf-focus-math");
        assert!(math_ctx.contains("质能方程"), "math slot lost its context: {math_ctx}");
        assert!(
            !math_ctx.contains("三轮磋商") && !math_ctx.contains("clear the"),
            "cross-slot KV context bleed into math slot: {math_ctx}"
        );
        let math_cands = query_cands("tsf-focus-math", "gongshi");
        println!("tsf-focus-math gongshi top5={math_cands:?}");
        assert!(
            math_cands.iter().any(|(w, mp)| w == "公式" && mp.is_some()),
            "expected scored 公式 in math focus session: {math_cands:?}"
        );

        // Switch to resident `tsf-focus-en` -> English boundary context preserved independently.
        let sw_en = warmup_sid("tsf-focus-en");
        assert_eq!(sw_en["restoredFromSnapshot"].as_bool(), Some(true));
        let en_cands = query_cands("tsf-focus-en", "cache");
        println!("tsf-focus-en cache top5={en_cands:?}");
        assert_eq!(
            en_cands.first().map(|(w, _)| w.as_str()),
            Some("cache"),
            "English tail context must promote cache to top-1 in tsf-focus-en: {en_cands:?}"
        );

        // 2. Overflow 4 resident slots (`default` + 3 focus + 2 extra = 6 sessions) to exercise LRU
        // slot eviction into the cold snapshot cache and clean restore back into a resident slot.
        commit_ctx("tsf-focus-extra-1", "第一份额外后台窗口上下文");
        commit_ctx("tsf-focus-extra-2", "第二份额外后台窗口上下文");
        let sw_meeting = warmup_sid("tsf-focus-meeting");
        assert_eq!(
            sw_meeting["restoredFromSnapshot"].as_bool(),
            Some(true),
            "evicted/resident session must restore cleanly from snapshot: {sw_meeting}"
        );
        let (active_meeting, meeting_ctx) = read_ctx_text();
        assert_eq!(active_meeting, "tsf-focus-meeting");
        assert!(
            meeting_ctx.contains("达成了广泛") && !meeting_ctx.contains("额外后台"),
            "restored meeting session context mismatch: {meeting_ctx}"
        );

        // 3. Mode D verification: multi-seg rescoring, incremental SpeculativeTrieCache reuse
        // without mutating resident slot token count, and full-string mixed trailing-EN scoring.
        let reset_body = serde_json::json!({ "sessionId": "mode-d-gate" }).to_string();
        let _ = gate_proc::http_json(backend.port, "POST", "/api/ime/reset", &reset_body);
        let tokens_before = gate_proc::http_json(backend.port, "GET", "/api/status", "")
            ["contextTokenCount"]
            .as_u64()
            .unwrap_or(0);

        let multi_seg = query_cands("mode-d-gate", "muqianganjue");
        println!("mode-d muqianganjue top5={multi_seg:?}");
        assert_eq!(
            multi_seg.first().map(|(w, _)| w.as_str()),
            Some("目前感觉"),
            "multi-seg Mode D should rank 目前感觉 at top-1: {multi_seg:?}"
        );
        assert!(
            multi_seg.first().and_then(|(_, mp)| *mp).unwrap_or(0.0) > 0.0,
            "expected Mode D joint modelProb > 0 on 目前感觉: {multi_seg:?}"
        );

        for step_keys in [
            "jintian",
            "jintiantian",
            "jintiantianqi",
            "jintiantianqihen",
            "jintiantianqihenhao",
        ] {
            let step_cands = query_cands("mode-d-gate", step_keys);
            assert!(!step_cands.is_empty(), "empty candidates on {step_keys}");
            if step_keys == "jintiantianqihenhao" {
                println!("mode-d incremental jintiantianqihenhao top5={step_cands:?}");
                assert_eq!(
                    step_cands.first().map(|(w, _)| w.as_str()),
                    Some("今天天气很好")
                );
                assert!(
                    step_cands.first().and_then(|(_, mp)| *mp).unwrap_or(0.0) > 0.0,
                    "expected Mode D modelProb on incremental sentence: {step_cands:?}"
                );
            }
        }

        let mixed_flagship = query_cands("mode-d-gate", "renleigpushejidejixianbuzainvidia");
        println!("mode-d flagship mixed top5={mixed_flagship:?}");
        let top_mixed = mixed_flagship.first().expect("non-empty mixed flagship");
        assert!(
            (top_mixed.0 == "人类gpu设计的极限不在nvidia"
                || top_mixed.0 == "人类gpu设计的极限不再nvidia")
                && top_mixed.1.unwrap_or(0.0) > 0.0,
            "Mode D must attach joint modelProb > 0 to full trailing-EN multi-run mixed sentence: {mixed_flagship:?}"
        );
        if model.to_string_lossy().contains("MNN-Pocket") {
            assert_eq!(
                top_mixed.0, "人类gpu设计的极限不在nvidia",
                "MNN-Pocket Mode D must rank 人类gpu设计的极限不在nvidia at top-1 without prompt overfitting: {mixed_flagship:?}"
            );
        }

        let tokens_after = gate_proc::http_json(backend.port, "GET", "/api/status", "")
            ["contextTokenCount"]
            .as_u64()
            .unwrap_or(0);
        assert_eq!(
            tokens_before, tokens_after,
            "speculative Mode D queries must never mutate resident slot token count ({tokens_before} != {tokens_after})"
        );
    }
}
