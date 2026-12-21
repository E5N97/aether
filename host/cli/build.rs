//! Windows resources for aether-host.exe: the Aether icon (Explorer, taskbar, Task Manager,
//! UAC prompts; also the tray icon), a "connected" variant for the tray, and version info.

fn main() {
    println!("cargo:rerun-if-changed=assets/aether.ico");
    println!("cargo:rerun-if-changed=assets/aether-live.ico");
    println!("cargo:rerun-if-changed=assets/aether-host.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // The Mac host's Swift half uses the OS copy of the Swift runtime.
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,/usr/lib/swift");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut nums: Vec<u16> = version.split(['.', '-']).filter_map(|p| p.parse().ok()).take(3).collect();
    nums.resize(4, 0);
    let commas = nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap().replace('\\', "/");
    let rc = format!(
        r#"#pragma code_page(65001)
1 ICON "{dir}/assets/aether.ico"
2 ICON "{dir}/assets/aether-live.ico"
1 24 "{dir}/assets/aether-host.manifest"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "Aether"
      VALUE "LegalCopyright", "Copyright (C) 2026 Aether"
      VALUE "FileDescription", "Aether Host"
      VALUE "Comments", "Aether remote desktop host: streams this PC to a paired iPad or iPhone."
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "aether-host"
      VALUE "OriginalFilename", "aether-host.exe"
      VALUE "ProductName", "Aether Host"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("aether-host.rc");
    std::fs::write(&out, rc).unwrap();
    embed_resource::compile(&out, embed_resource::NONE).manifest_optional().unwrap();
}
