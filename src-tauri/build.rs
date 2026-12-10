use std::{env, path::PathBuf, process::Command};
fn main() {
    println!("cargo:rerun-if-changed=ai_transport.rs");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("qiwo_ai_transport");
    let status = Command::new(env::var_os("RUSTC").unwrap())
        .args([
            "--edition=2021",
            "--crate-type=cdylib",
            "-C",
            "opt-level=s",
            "-C",
            "strip=symbols",
            "--target",
        ])
        .arg(env::var("TARGET").unwrap())
        .arg("ai_transport.rs")
        .arg("-o")
        .arg(output)
        .status()
        .expect("build Lua loopback transport");
    assert!(status.success(), "Lua loopback transport build failed");
    tauri_build::build()
}
