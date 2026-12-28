#[cfg(windows)]
use std::{env, fs, path::PathBuf};

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let icon = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/icon.ico");
    let version = env!("CARGO_PKG_VERSION");
    let parts = [
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
    ]
    .join(",");
    let revision = env!("CARGO_PKG_VERSION_PRE")
        .rsplit('.')
        .next()
        .and_then(|n| n.parse::<u16>().ok())
        .unwrap_or(0);
    let rc =
        PathBuf::from(env::var_os("OUT_DIR").expect("cargo build output")).join("search-agent.rc");
    fs::write(
        &rc,
        format!(
            r#"
#pragma code_page(65001)
1 ICON "{}"
1 VERSIONINFO
 FILEVERSION {parts},{revision}
 PRODUCTVERSION {parts},{revision}
 FILEOS 0x40004L
 FILETYPE 1L
 BEGIN
   BLOCK "StringFileInfo"
   BEGIN
     BLOCK "080404B0"
     BEGIN
       VALUE "CompanyName", "Search Agent\0"
       VALUE "FileDescription", "Search Agent\0"
       VALUE "FileVersion", "{version}\0"
       VALUE "ProductName", "Search Agent\0"
       VALUE "ProductVersion", "{version}\0"
     END
   END
   BLOCK "VarFileInfo"
   BEGIN
     VALUE "Translation", 0x0804, 1200
   END
 END
"#,
            icon.to_string_lossy().replace('\\', "/")
        ),
    )
    .expect("write resources");
    embed_resource::compile(&rc, embed_resource::NONE)
        .manifest_required()
        .expect("Windows SDK rc.exe");
}
