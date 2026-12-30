fn main() {
    #[cfg(target_os = "windows")]
    embed_windows_resources();
}

#[cfg(target_os = "windows")]
fn embed_windows_resources() {
    use std::{env, path::PathBuf, process::Command};

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let rc_path = repo_root.join("packaging").join("windows").join("lecam.rc");
    let ico_path = repo_root.join("assets").join("lecam.ico");
    let app_manifest = repo_root
        .join("packaging")
        .join("windows")
        .join("lecam.manifest");

    println!("cargo:rerun-if-changed={}", rc_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());
    println!("cargo:rerun-if-changed={}", app_manifest.display());

    if !rc_path.is_file() || !ico_path.is_file() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_path = out_dir.join("lecam.res");

    // Compile the Win32 resource script when `rc.exe` (Windows SDK) is available on PATH.
    match Command::new("rc.exe")
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
    {
        Ok(status) if status.success() && res_path.is_file() => {
            println!("cargo:rustc-link-arg-bin=lecam={}", res_path.display());
        }
        Ok(status) => {
            println!(
                "cargo:warning=rc.exe exited with {:?}; continuing without embedded EXE icon",
                status.code()
            );
        }
        Err(_) => {
            // `rc.exe` is only on PATH inside a Visual Studio Developer Prompt / CI MSVC env.
        }
    }
}
