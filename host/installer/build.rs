//! Windows resources for aether-setup.exe (icon, manifest, version info) and the payload: the
//! release `aether-host.exe` it installs, embedded whole.
//!
//! The payload is `$AETHER_HOST_EXE` if set, otherwise `aether-host.exe` next to where this
//! crate's own exe is built (same target dir and profile). Build the host first, or use
//! `host/installer/build.ps1`, which does both in order. Without a payload the installer still
//! builds but says so instead of installing.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=AETHER_HOST_EXE");
    println!("cargo:rerun-if-changed=assets/aether-setup.manifest");
    println!("cargo:rerun-if-changed=../cli/assets/aether.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    // OUT_DIR = <target>/<profile>/build/aether-setup-<hash>/out
    let payload = std::env::var_os("AETHER_HOST_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| out.ancestors().nth(3).unwrap().join("aether-host.exe"));
    println!("cargo:rerun-if-changed={}", payload.display());
    let embedded = out.join("payload.exe");
    if payload.is_file() {
        std::fs::copy(&payload, &embedded).unwrap();
    } else {
        println!("cargo:warning=no aether-host.exe at {} — this installer will have nothing to install (build aether-host first, or run host/installer/build.ps1)", payload.display());
        std::fs::write(&embedded, b"").unwrap();
    }

    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut nums: Vec<u16> = version.split(['.', '-']).filter_map(|p| p.parse().ok()).take(3).collect();
    nums.resize(4, 0);
    let commas = nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap().replace('\\', "/");
    let rc = format!(
        r#"#pragma code_page(65001)
1 ICON "{dir}/../cli/assets/aether.ico"
1 24 "{dir}/assets/aether-setup.manifest"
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
      VALUE "FileDescription", "Aether Setup"
      VALUE "Comments", "Installs the Aether remote desktop host service for streaming this PC to an iPad or iPhone."
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "aether-setup"
      VALUE "OriginalFilename", "aether-setup.exe"
      VALUE "ProductName", "Aether"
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
    let rc_path = out.join("aether-setup.rc");
    std::fs::write(&rc_path, rc).unwrap();
    embed_resource::compile(&rc_path, embed_resource::NONE).manifest_optional().unwrap();
}
