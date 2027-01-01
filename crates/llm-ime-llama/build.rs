use std::env;
use std::path::{Path, PathBuf};

const CANDIDATE_BUILD_DIRS: &[&str] = &[
    ".tools/llama-cpp-metal-build",
    ".tools/llama-cpp-vulkan-cuda-build",
    ".tools/llama-cpp-vulkan-build",
    ".tools/llama-cpp-cuda-build",
    ".tools/llama-cpp-master-build",
];

const LIB_SUBDIRS: &[&str] = &[
    "src/Release",
    "ggml/src/Release",
    "src",
    "ggml/src",
    "bin/Release",
    "Release",
    "bin",
    "lib",
    ".",
];

fn resolve_build_dir(manifest_dir: &Path) -> Option<PathBuf> {
    if let Ok(explicit) = env::var("LLM_IME_LLAMA_BUILD_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }

    let workspace_root = manifest_dir.parent()?.parent()?;
    for rel in CANDIDATE_BUILD_DIRS {
        let candidate = workspace_root.join(rel);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-env-changed=LLM_IME_LLAMA_BUILD_DIR");

    if env::var_os("CARGO_FEATURE_LINK_LLAMA").is_none() {
        return;
    }

    let manifest_dir = match env::var_os("CARGO_MANIFEST_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => return,
    };

    if let Some(build_dir) = resolve_build_dir(&manifest_dir) {
        for sub in LIB_SUBDIRS {
            let search = if *sub == "." {
                build_dir.clone()
            } else {
                build_dir.join(sub)
            };
            if search.is_dir() {
                println!("cargo:rustc-link-search=native={}", search.display());
                for lib_name in [
                    "llama.lib",
                    "ggml.lib",
                    "ggml-base.lib",
                    "libllama.a",
                    "libggml.a",
                    "libggml-base.a",
                    "libllama.dylib",
                    "libggml.dylib",
                    "libggml-base.dylib",
                ] {
                    let lib_path = search.join(lib_name);
                    if lib_path.is_file() {
                        println!("cargo:rerun-if-changed={}", lib_path.display());
                    }
                }
            }
        }
    } else {
        println!(
            "cargo:warning=llm-ime-llama: no prebuilt llama.cpp directory found; set LLM_IME_LLAMA_BUILD_DIR"
        );
    }

    println!("cargo:rustc-link-lib=llama");
    println!("cargo:rustc-link-lib=ggml");
    println!("cargo:rustc-link-lib=ggml-base");
}
