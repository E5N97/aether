//! Builds the direct-NVENC shim (nvenc/nvenc.c) against NVIDIA's MIT nvEncodeAPI.h. Nothing is
//! linked from NVIDIA: the shim loads the driver's nvEncodeAPI64.dll at run time.

fn main() {
    println!("cargo:rerun-if-changed=nvenc/nvenc.c");
    println!("cargo:rerun-if-changed=nvenc/nvEncodeAPI.h");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    cc::Build::new().file("nvenc/nvenc.c").include("nvenc").warnings(false).compile("aether_nvenc");
}
