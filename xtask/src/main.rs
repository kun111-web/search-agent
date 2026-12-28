use std::{env, path::Path, process::Command};

fn run() -> Result<(), String> {
    if env::args().skip(1).collect::<Vec<_>>() != ["dist"] {
        return Err("Usage: cargo xtask dist".into());
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (platform, cpu) = (env::consts::OS, env::consts::ARCH);
    println!("Building Search Agent for {platform} on {cpu}");
    let (mut builder, hint) = match (platform, cpu) {
        ("windows", "x86_64") if cfg!(target_env = "msvc") => {
            if env::var("PROCESSOR_ARCHITECTURE").is_ok_and(|s| !s.eq_ignore_ascii_case("AMD64"))
                || env::var_os("PROCESSOR_ARCHITEW6432").is_some()
            {
                return Err("Use a native x64 shell on Windows x64.".into());
            }
            let mut cmd = Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", "installer/build.ps1"]);
            (cmd, "Install the Visual Studio C++ tools, Windows SDK, NSIS 3 and Rust x64 MSVC. Verify access to the Microsoft WebView2 download.")
        }
        ("windows", _) => return Err("Windows packaging requires x64 Windows and x86_64-pc-windows-msvc. Use rustup default stable-x86_64-pc-windows-msvc on a native x64 machine.".into()),
        ("macos", "aarch64" | "x86_64") => {
            let mut cmd = Command::new("/usr/bin/xcrun");
            cmd.args(["python3", "-B", "macos/build.py"]);
            (cmd, "Install Xcode with its macOS SDK, then install stable Rust with rustup for both Apple targets.")
        }
        _ => return Err(format!("Unsupported host {platform}/{cpu}. Run cargo xtask dist on macOS (Apple Silicon or Intel) or Windows x64.")),
    };
    let status = builder
        .current_dir(root)
        .env_remove("CARGO_BUILD_TARGET")
        .status()
        .map_err(|e| format!("Cannot start the native packager ({e}). {hint}"))?;
    if !status.success() {
        return Err(format!("The {platform} build failed ({status}). {hint}"));
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            std::process::ExitCode::FAILURE
        }
    }
}
