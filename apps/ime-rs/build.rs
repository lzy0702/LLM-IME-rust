use std::env;
use std::path::PathBuf;
use std::process::Command;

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

    let rc_path = manifest_dir.join("res").join("version.rc");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    let res_path = out_dir.join("version.res");

    if let Some(rc_tool) = find_rc_tool() {
        let mut cmd = Command::new(&rc_tool);
        if env::consts::OS == "windows" && rc_tool.ends_with("rc.exe") {
            cmd.arg("/nologo")
                .arg(format!("/fo{}", res_path.display()))
                .arg(&rc_path);
        } else {
            // llvm-rc syntax
            cmd.arg("/FO").arg(&res_path).arg(&rc_path);
        }
        let status = cmd
            .status()
            .unwrap_or_else(|e| panic!("failed to run {rc_tool}: {e}"));
        assert!(status.success(), "{rc_tool} failed with status {status}");
        println!("cargo:rustc-cdylib-link-arg={}", res_path.display());
    }
}

fn find_rc_tool() -> Option<String> {
    if env::consts::OS == "windows" && Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some("rc.exe".to_string());
    }
    if Command::new("llvm-rc").arg("/?").output().is_ok() {
        return Some("llvm-rc".to_string());
    }
    None
}
