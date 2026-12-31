use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct RcInvocation {
    program: PathBuf,
    is_msvc_rc: bool,
    include_dirs: Vec<PathBuf>,
}

fn main() {
    println!("cargo:rerun-if-changed=LlmIme.def");
    println!("cargo:rerun-if-changed=res/version.rc");
    println!("cargo:rerun-if-changed=../ime/assets/llm_ime.ico");

    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let def_path = manifest_dir.join("LlmIme.def");
    println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def_path.display());

    let rc_dir = manifest_dir.join("res");
    let rc_path = rc_dir.join("version.rc");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    let res_path = out_dir.join("version.res");

    match find_rc_tool() {
        Some(tool) => {
            let mut cmd = Command::new(&tool.program);
            cmd.current_dir(&rc_dir);
            for inc in &tool.include_dirs {
                if tool.is_msvc_rc {
                    cmd.arg("/i").arg(inc);
                } else {
                    cmd.arg("/I").arg(inc);
                }
            }
            if tool.is_msvc_rc {
                cmd.arg("/nologo")
                    .arg(format!("/fo{}", res_path.display()))
                    .arg(&rc_path);
            } else {
                cmd.arg("/FO").arg(&res_path).arg(&rc_path);
            }
            let status = cmd
                .status()
                .unwrap_or_else(|e| panic!("failed to run {}: {e}", tool.program.display()));
            assert!(
                status.success(),
                "{} failed compiling {} with status {status}",
                tool.program.display(),
                rc_path.display()
            );
            println!("cargo:rustc-cdylib-link-arg={}", res_path.display());
        }
        None => {
            if env::consts::OS == "windows" {
                panic!(
                    "Windows resource compiler (rc.exe or llvm-rc) not found; \
                     compiling res/version.rc is mandatory for LlmIme.dll PE VersionInfo and TSF profile resources"
                );
            }
        }
    }
}

fn parse_sdk_version_key(name: &str) -> Option<Vec<u32>> {
    if !name.starts_with("10.") {
        return None;
    }
    name.split('.').map(|p| p.parse::<u32>().ok()).collect()
}

fn discover_windows_kits() -> (Option<PathBuf>, Vec<PathBuf>) {
    let mut sdk_roots: Vec<PathBuf> = Vec::new();
    if let Some(dir) = env::var_os("WindowsSdkDir") {
        sdk_roots.push(PathBuf::from(dir));
    }
    if let Some(pf86) = env::var_os("ProgramFiles(x86)") {
        sdk_roots.push(PathBuf::from(pf86).join("Windows Kits").join("10"));
    }
    sdk_roots.push(PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10"));

    let host_arches: &[&str] = match env::consts::ARCH {
        "aarch64" => &["arm64", "x64", "x86"],
        "x86" => &["x86", "x64"],
        _ => &["x64", "x86", "arm64"],
    };

    // Direct override from vcvars if present.
    let mut direct_rc: Option<PathBuf> = None;
    if let Some(ver_bin) = env::var_os("WindowsSdkVerBinPath") {
        let base = PathBuf::from(ver_bin);
        for arch in host_arches {
            let candidate = base.join(arch).join("rc.exe");
            if candidate.is_file() {
                direct_rc = Some(candidate);
                break;
            }
        }
    }

    for root in sdk_roots {
        let bin_root = root.join("bin");
        let inc_root = root.join("Include");
        let mut versions: Vec<(Vec<u32>, String)> = Vec::new();

        for scan_dir in [&bin_root, &inc_root] {
            if let Ok(entries) = fs::read_dir(scan_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if let Some(key) = parse_sdk_version_key(&name)
                        && !versions.iter().any(|(_, n)| n == &name)
                    {
                        versions.push((key, name));
                    }
                }
            }
        }
        versions.sort_by(|a, b| b.0.cmp(&a.0));

        for (_, ver) in &versions {
            let um = inc_root.join(ver).join("um");
            let shared = inc_root.join(ver).join("shared");
            let has_winver = um.join("winver.h").is_file();
            let mut inc_dirs = Vec::new();
            if has_winver {
                inc_dirs.push(um);
                if shared.is_dir() {
                    inc_dirs.push(shared);
                }
            }

            if let Some(ref rc) = direct_rc
                && !inc_dirs.is_empty()
            {
                return (Some(rc.clone()), inc_dirs);
            }

            for arch in host_arches {
                let candidate = bin_root.join(ver).join(arch).join("rc.exe");
                if candidate.is_file() && (!inc_dirs.is_empty() || env_include_has_winver()) {
                    return (Some(candidate), inc_dirs);
                }
            }
        }
    }

    (direct_rc, Vec::new())
}

fn env_include_has_winver() -> bool {
    let Some(inc) = env::var_os("INCLUDE") else {
        return false;
    };
    env::split_paths(&inc).any(|p: PathBuf| p.join("winver.h").is_file())
}

fn can_spawn_help(program: &Path) -> bool {
    Command::new(program).arg("/?").output().is_ok()
}

fn find_rc_tool() -> Option<RcInvocation> {
    if env::consts::OS == "windows" {
        let (sdk_rc, sdk_includes) = discover_windows_kits();
        let path_rc = PathBuf::from("rc.exe");
        if can_spawn_help(&path_rc) {
            let include_dirs = if env_include_has_winver() {
                Vec::new()
            } else {
                sdk_includes
            };
            return Some(RcInvocation {
                program: path_rc,
                is_msvc_rc: true,
                include_dirs,
            });
        }
        if let Some(rc) = sdk_rc {
            return Some(RcInvocation {
                program: rc,
                is_msvc_rc: true,
                include_dirs: sdk_includes,
            });
        }
        for llvm in ["llvm-rc.exe", "llvm-rc"] {
            let p = PathBuf::from(llvm);
            if can_spawn_help(&p) {
                return Some(RcInvocation {
                    program: p,
                    is_msvc_rc: false,
                    include_dirs: sdk_includes,
                });
            }
        }
        return None;
    }

    // Non-Windows host (e.g. Linux cross-clippy): only invoke llvm-rc when winver.h is present.
    let llvm = PathBuf::from("llvm-rc");
    if env_include_has_winver() && can_spawn_help(&llvm) {
        return Some(RcInvocation {
            program: llvm,
            is_msvc_rc: false,
            include_dirs: Vec::new(),
        });
    }
    None
}
