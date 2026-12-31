use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::read_env_file_value;

pub const DEFAULT_FALLBACK_MODEL_ID: &str = "MNN-Pocket-0.3B-Instruct-Q4_1.gguf";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogEntry {
    pub id: String,
    pub name: String,
    pub size_bytes: u64,
    pub is_default: bool,
    #[serde(skip)]
    pub resolved_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalog {
    pub dir: String,
    pub error: String,
    pub entries: Vec<ModelCatalogEntry>,
    pub default_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NextModelSource {
    SessionEnv,
    PackageEnv,
    ModelDefault,
    None,
}

impl NextModelSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionEnv => "session-env",
            Self::PackageEnv => "package-env",
            Self::ModelDefault => "model-default",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextModelResolution {
    pub path: String,
    pub source: NextModelSource,
}

fn has_path_chars(id: &str) -> bool {
    id.contains('/') || id.contains('\\') || id.contains(':')
}

fn is_safe_leaf_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !has_path_chars(name)
}

fn normalize_path_key(raw: &str) -> String {
    // Normalize separators so Windows-style paths compare consistently on Linux too.
    let unified = raw.replace('\\', "/");
    let mut parts: Vec<String> = Vec::new();
    let is_abs = unified.starts_with('/');
    for comp in Path::new(&unified).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(last) if last != "..") {
                    parts.pop();
                } else if !is_abs {
                    parts.push("..".to_string());
                }
            }
            Component::Normal(seg) => parts.push(seg.to_string_lossy().to_ascii_lowercase()),
            Component::RootDir => {}
            Component::Prefix(p) => parts.push(p.as_os_str().to_string_lossy().to_ascii_lowercase()),
        }
    }
    if is_abs {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

fn same_path_no_case(a: &Path, b: &Path) -> bool {
    normalize_path_key(&a.to_string_lossy()) == normalize_path_key(&b.to_string_lossy())
}

fn read_default_name(default_file: &Path) -> String {
    fs::read_to_string(default_file)
        .ok()
        .map(|raw| {
            raw.trim()
                .chars()
                .filter(|&c| c != '\r' && c != '\n' && c != '\t')
                .collect::<String>()
        })
        .unwrap_or_default()
}

fn collect_gguf_entries(dir: &Path, seen_ids: &mut HashSet<String>, out: &mut Vec<ModelCatalogEntry>) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for item in read_dir.flatten() {
        let path = item.path();
        let Ok(meta) = item.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(ext_os) = path.extension() else {
            continue;
        };
        let ext = ext_os.to_string_lossy();
        if ext != "gguf" && ext != "GGUF" {
            continue;
        }
        let Some(id_os) = path.file_name() else {
            continue;
        };
        let id = id_os.to_string_lossy().to_string();
        if !seen_ids.insert(id.to_ascii_lowercase()) {
            continue;
        }
        let name_len = id.len().saturating_sub(ext.len() + 1);
        let name = id[..name_len].to_string();
        out.push(ModelCatalogEntry {
            id,
            name,
            size_bytes: meta.len(),
            is_default: false,
            resolved_path: Some(path),
        });
    }
}

impl ModelCatalog {
    pub fn is_model_id(&self, id: &str) -> bool {
        if !is_safe_leaf_name(id) {
            return false;
        }
        self.entries.iter().any(|entry| entry.id == id)
    }

    pub fn resolved_path_for_id(&self, id: &str) -> Option<PathBuf> {
        if !is_safe_leaf_name(id) {
            return None;
        }
        let entry = self.entries.iter().find(|e| e.id == id)?;
        if let Some(ref resolved) = entry.resolved_path {
            return Some(resolved.clone());
        }
        if self.dir.is_empty() {
            None
        } else {
            Some(Path::new(&self.dir).join(&entry.id))
        }
    }

    pub fn catalog_id_for_path(&self, path: &str) -> Option<String> {
        if path.is_empty() {
            return None;
        }
        let target = Path::new(path);
        for entry in &self.entries {
            if let Some(ref resolved) = entry.resolved_path {
                if same_path_no_case(target, resolved) {
                    return Some(entry.id.clone());
                }
            } else if !self.dir.is_empty() {
                let candidate: PathBuf = Path::new(&self.dir).join(&entry.id);
                if same_path_no_case(target, &candidate) {
                    return Some(entry.id.clone());
                }
            }
        }
        None
    }
}

pub fn scan_model_catalog(model_dir: Option<&Path>, default_file: Option<&Path>) -> ModelCatalog {
    let mut catalog = ModelCatalog::default();
    let Some(dir) = model_dir else {
        catalog.error =
            "未解析到模型目录（设置 LLM_IME_MODEL_DIR，或确认 backend\\model 与后端可执行文件同包）"
                .to_string();
        return catalog;
    };
    let dir_str = dir.to_string_lossy().to_string();
    if dir_str.is_empty() {
        catalog.error =
            "未解析到模型目录（设置 LLM_IME_MODEL_DIR，或确认 backend\\model 与后端可执行文件同包）"
                .to_string();
        return catalog;
    }
    catalog.dir = dir_str;
    if !dir.is_dir() {
        catalog.error = format!("模型目录不存在：{}", catalog.dir);
        return catalog;
    }

    let mut seen_ids = HashSet::new();
    collect_gguf_entries(dir, &mut seen_ids, &mut catalog.entries);
    catalog.entries.sort_by(|a, b| a.id.cmp(&b.id));

    let mut default_name = default_file.map(read_default_name).unwrap_or_default();

    let named_exists = is_safe_leaf_name(&default_name) && dir.join(&default_name).is_file();
    if !named_exists {
        default_name = catalog
            .entries
            .first()
            .map(|e| e.id.clone())
            .unwrap_or_else(|| DEFAULT_FALLBACK_MODEL_ID.to_string());
    }

    catalog.default_id = default_name.clone();
    for entry in &mut catalog.entries {
        entry.is_default = entry.id.eq_ignore_ascii_case(&default_name);
    }

    if catalog.entries.is_empty() {
        catalog.error = format!("模型目录中未发现 .gguf 模型：{}", catalog.dir);
    }

    catalog
}

/// Scans multiple model directories in priority order (earlier directories win
/// case-insensitively on duplicate filenames). `catalog.dir` is set to
/// `primary_display_dir` for backward-compatible JSON output.
pub fn scan_model_catalog_multi(
    primary_display_dir: &Path,
    scan_dirs: &[&Path],
    default_files: &[&Path],
) -> ModelCatalog {
    let mut catalog = ModelCatalog {
        dir: primary_display_dir.to_string_lossy().to_string(),
        ..ModelCatalog::default()
    };

    let mut seen_ids = HashSet::new();
    for dir in scan_dirs {
        if dir.is_dir() {
            collect_gguf_entries(dir, &mut seen_ids, &mut catalog.entries);
        }
    }
    catalog.entries.sort_by(|a, b| a.id.cmp(&b.id));

    let mut default_name = String::new();
    for df in default_files {
        let candidate = read_default_name(df);
        if !is_safe_leaf_name(&candidate) {
            continue;
        }
        if let Some(entry) = catalog.entries.iter().find(|e| {
            e.id.eq_ignore_ascii_case(&candidate)
                && e.resolved_path.as_deref().is_some_and(|p| p.is_file())
        }) {
            default_name = entry.id.clone();
            break;
        }
    }

    if default_name.is_empty() {
        default_name = catalog
            .entries
            .first()
            .map(|e| e.id.clone())
            .unwrap_or_else(|| DEFAULT_FALLBACK_MODEL_ID.to_string());
    }

    catalog.default_id = default_name.clone();
    for entry in &mut catalog.entries {
        entry.is_default = entry.id.eq_ignore_ascii_case(&default_name);
    }

    if catalog.entries.is_empty() {
        catalog.error = format!("模型目录中未发现 .gguf 模型：{}", catalog.dir);
    }

    catalog
}

fn read_env_model(path: Option<&Path>) -> String {
    let Some(p) = path else {
        return String::new();
    };
    let Ok(content) = fs::read_to_string(p) else {
        return String::new();
    };
    read_env_file_value(&content, "LLM_IME_MODEL")
}

pub fn resolve_next_model(
    catalog: &ModelCatalog,
    package_env: Option<&Path>,
    session_env: Option<&Path>,
) -> NextModelResolution {
    let session_value = read_env_model(session_env);
    if !session_value.is_empty() {
        return NextModelResolution {
            path: session_value,
            source: NextModelSource::SessionEnv,
        };
    }
    let package_value = read_env_model(package_env);
    if !package_value.is_empty() {
        return NextModelResolution {
            path: package_value,
            source: NextModelSource::PackageEnv,
        };
    }
    if let Some(resolved) = catalog.resolved_path_for_id(&catalog.default_id) {
        return NextModelResolution {
            path: resolved.to_string_lossy().to_string(),
            source: NextModelSource::ModelDefault,
        };
    }
    if catalog.dir.is_empty() {
        return NextModelResolution {
            path: String::new(),
            source: NextModelSource::None,
        };
    }
    NextModelResolution {
        path: Path::new(&catalog.dir)
            .join(&catalog.default_id)
            .to_string_lossy()
            .to_string(),
        source: NextModelSource::ModelDefault,
    }
}
