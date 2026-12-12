use std::{env, fs, path::PathBuf, process::Command};
fn main() {
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "lib.rs",
        "model.rs",
        "direct.rs",
    ] {
        println!("cargo:rerun-if-changed=ai-transport/{file}");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let target = env::var("TARGET").unwrap();
    let dir = out.join("transport-build");
    let status = Command::new(env::var_os("CARGO").unwrap())
        .args([
            "build",
            "--locked",
            "--release",
            "--manifest-path",
            "ai-transport/Cargo.toml",
            "--target",
            &target,
            "--target-dir",
        ])
        .arg(&dir)
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("CLIPPY_ARGS")
        .status()
        .expect("build Lua AI transport");
    assert!(status.success(), "AI transport build failed");
    let name = match env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() {
        "windows" => "qiwo_ai_transport.dll",
        "macos" => "libqiwo_ai_transport.dylib",
        _ => "libqiwo_ai_transport.so",
    };
    fs::copy(
        dir.join(target).join("release").join(name),
        out.join("qiwo_ai_transport"),
    )
    .unwrap();
    tauri_build::build()
}
