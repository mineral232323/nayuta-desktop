use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let icon_path = manifest_dir
        .join("..")
        .join("..")
        .join("apps")
        .join("nayuta-settings")
        .join("icons")
        .join("icon.ico");
    println!("cargo:rerun-if-changed={}", icon_path.display());
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Cross-checking with `cargo clippy --target x86_64-pc-windows-msvc` on Linux does not link,
    // and Windows SDK `rc.exe` is only available on a Windows build host.
    if !cfg!(target_os = "windows") {
        return;
    }
    if !icon_path.is_file() {
        panic!("missing icon resource: {}", icon_path.display());
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let staged_icon = out_dir.join("nayuta.ico");
    fs::copy(&icon_path, &staged_icon).expect("copy icon.ico into OUT_DIR");

    let rc_file = out_dir.join("nayuta.rc");
    fs::write(&rc_file, "1 ICON \"nayuta.ico\"\r\n").expect("write nayuta.rc");

    let res_file = out_dir.join("nayuta.res");
    let rc_exe = find_rc_exe().expect("could not locate Windows SDK rc.exe");
    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .unwrap_or_else(|err| panic!("failed to run {}: {err}", rc_exe.display()));
    if !status.success() {
        panic!("{} failed with status {status}", rc_exe.display());
    }

    // Only link the resource into the `nayuta_tsf` cdylib/rlib crate, not test binaries if any,
    // though `rustc-link-arg-cdylib` ensures the DLL itself carries the icon resource.
    println!("cargo:rustc-link-arg-cdylib={}", res_file.display());
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Some(path_env) = env::var_os("PATH") {
        for dir in env::split_paths(&path_env) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "x64",
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };

    if let (Ok(sdk_dir), Ok(sdk_ver)) = (env::var("WindowsSdkDir"), env::var("WindowsSdkVersion")) {
        let ver = sdk_ver.trim_end_matches(['\\', '/']);
        let candidate = Path::new(&sdk_dir).join("bin").join(ver).join(arch).join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    for env_key in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Some(base) = env::var_os(env_key) else {
            continue;
        };
        let bin_root = PathBuf::from(base).join("Windows Kits").join("10").join("bin");
        let Ok(entries) = fs::read_dir(&bin_root) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        versions.sort();
        for dir in versions.into_iter().rev() {
            let candidate = dir.join(arch).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
