use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static ASSET_LOCK: Mutex<()> = Mutex::new(());

/// Ensures a readable test assets directory exists on Linux even when the
/// untracked `apps/server/assets/dict/ms_dict.tsv` file is absent.
///
/// When `apps/server/assets/dict/ms_dict.tsv` exists, returns `apps/server/assets`.
/// Otherwise synthesizes `target/test-assets/dict/ms_dict.tsv` from committed
/// `word_freq.tsv` + `pinyin/{8105,41448}.dict.yaml` and links `pinyin`, `charset`,
/// and `dict/en_words.txt` into `target/test-assets`.
pub fn ensure_linux_test_assets() -> PathBuf {
    let _guard = ASSET_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("llm-ime-be-core must live at <repo>/crates/llm-ime-be-core");
    let src_assets = repo_root.join("apps/server/assets");
    if src_assets.join("dict/ms_dict.tsv").exists() {
        return src_assets;
    }

    let out_dir = repo_root.join("target/test-assets");
    let out_dict = out_dir.join("dict");
    fs::create_dir_all(&out_dict).expect("create target/test-assets/dict");

    link_or_copy_dir(&src_assets.join("pinyin"), &out_dir.join("pinyin"));
    link_or_copy_dir(&src_assets.join("charset"), &out_dir.join("charset"));
    link_or_copy_file(
        &src_assets.join("dict/en_words.txt"),
        &out_dict.join("en_words.txt"),
    );
    link_or_copy_file(
        &src_assets.join("dict/word_freq.tsv"),
        &out_dict.join("word_freq.tsv"),
    );

    let ms_dict_path = out_dict.join("ms_dict.tsv");
    if !ms_dict_path.exists()
        || fs::metadata(&ms_dict_path)
            .map(|m| m.len() == 0)
            .unwrap_or(true)
    {
        synthesize_ms_dict(
            &src_assets.join("dict/word_freq.tsv"),
            &src_assets.join("pinyin/8105.dict.yaml"),
            &src_assets.join("pinyin/41448.dict.yaml"),
            &ms_dict_path,
        );
    }

    out_dir
}

fn link_or_copy_dir(src: &Path, dst: &Path) {
    if dst.exists() {
        return;
    }
    #[cfg(unix)]
    {
        if std::os::unix::fs::symlink(src, dst).is_ok() {
            return;
        }
    }
    let _ = fs::create_dir_all(dst);
    if let Ok(entries) = fs::read_dir(src) {
        for entry in entries.flatten() {
            let from = entry.path();
            let to = dst.join(entry.file_name());
            if from.is_file() {
                let _ = fs::copy(&from, &to);
            }
        }
    }
}

fn link_or_copy_file(src: &Path, dst: &Path) {
    if dst.exists() {
        return;
    }
    #[cfg(unix)]
    {
        if std::os::unix::fs::symlink(src, dst).is_ok() {
            return;
        }
    }
    let _ = fs::copy(src, dst);
}

fn load_first_readings(yaml8105: &Path, yaml41448: &Path) -> HashMap<char, String> {
    let mut map = HashMap::new();
    for path in [yaml8105, yaml41448] {
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        for raw in content.lines() {
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((zi, rest)) = line.split_once('\t') else {
                continue;
            };
            let mut chars = zi.chars();
            let (Some(ch), None) = (chars.next(), chars.next()) else {
                continue;
            };
            let py = rest
                .split_once('\t')
                .map(|(h, _)| h)
                .unwrap_or(rest)
                .trim();
            if py.is_empty() {
                continue;
            }
            map.entry(ch).or_insert_with(|| py.to_string());
        }
    }
    map
}

fn curated_polyphones() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("中国", "zhong guo"),
        ("中文", "zhong wen"),
        ("银行", "yin hang"),
        ("重新", "chong xin"),
        ("重要", "zhong yao"),
        ("快乐", "kuai le"),
        ("音乐", "yin yue"),
        ("长度", "chang du"),
        ("什么", "shen me"),
        ("怎么", "zen me"),
        ("这么", "zhe me"),
        ("那么", "na me"),
        ("我们", "wo men"),
        ("你好", "ni hao"),
        ("世界", "shi jie"),
        ("北京", "bei jing"),
        ("上海", "shang hai"),
        ("发展", "fa zhan"),
        ("工作", "gong zuo"),
        ("时间", "shi jian"),
        ("知识", "zhi shi"),
        ("苹果", "ping guo"),
    ])
}

fn is_han(cp: char) -> bool {
    let c = cp as u32;
    (0x4E00..=0x9FFF).contains(&c)
        || (0x3400..=0x4DBF).contains(&c)
        || (0x20000..=0x2A6DF).contains(&c)
        || (0x2A700..=0x2EBEF).contains(&c)
        || (0xF900..=0xFAFF).contains(&c)
        || (0x2F800..=0x2FA1F).contains(&c)
        || c == 0x3007
}

fn synthesize_ms_dict(word_freq: &Path, yaml8105: &Path, yaml41448: &Path, out_path: &Path) {
    let readings = load_first_readings(yaml8105, yaml41448);
    let polyphones = curated_polyphones();
    let content = fs::read_to_string(word_freq).expect("read word_freq.tsv");

    let tmp_path = out_path.with_extension(format!("tsv.tmp.{}", std::process::id()));
    let mut file = fs::File::create(&tmp_path).expect("create temp ms_dict.tsv");
    let mut buf = String::with_capacity(64 * 1024);

    for raw in content.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((word, freq_str)) = line.split_once('\t') else {
            continue;
        };
        if word.is_empty() || word.contains(':') || !word.chars().all(is_han) {
            continue;
        }
        let py_joined = if let Some(&canonical) = polyphones.get(word) {
            canonical.to_string()
        } else {
            let mut pys = Vec::with_capacity(word.chars().count());
            let mut complete = true;
            for ch in word.chars() {
                match readings.get(&ch) {
                    Some(py) => pys.push(py.as_str()),
                    None => {
                        complete = false;
                        break;
                    }
                }
            }
            if !complete {
                continue;
            }
            pys.join(" ")
        };
        buf.push_str(word);
        buf.push('\t');
        buf.push_str(&py_joined);
        buf.push('\t');
        buf.push_str(freq_str.trim());
        buf.push('\n');
        if buf.len() >= 60 * 1024 {
            file.write_all(buf.as_bytes()).expect("write ms_dict.tsv");
            buf.clear();
        }
    }
    if !buf.is_empty() {
        file.write_all(buf.as_bytes()).expect("write ms_dict.tsv");
    }
    file.flush().expect("flush ms_dict.tsv");
    drop(file);
    fs::rename(&tmp_path, out_path).expect("rename temp ms_dict.tsv");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_linux_test_assets_provides_all_required_files() {
        let dir = ensure_linux_test_assets();
        assert!(dir.join("dict/ms_dict.tsv").exists());
        assert!(dir.join("dict/en_words.txt").exists());
        assert!(dir.join("pinyin/8105.dict.yaml").exists());
        assert!(dir.join("pinyin/41448.dict.yaml").exists());
        assert!(dir.join("charset/t2s.tsv").exists());
        assert!(dir.join("charset/s2t.tsv").exists());
        let len = fs::metadata(dir.join("dict/ms_dict.tsv")).unwrap().len();
        assert!(len > 1024, "synthesized ms_dict.tsv should be non-trivial");
    }
}
