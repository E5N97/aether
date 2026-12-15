fn main() {
    println!("cargo:rerun-if-changed=proto/aether.proto");
    // protox = pure-Rust protobuf compiler: no protoc install needed on any machine.
    let fds = protox::compile(["proto/aether.proto"], ["proto"]).expect("compile aether.proto");
    prost_build::Config::new().compile_fds(fds).expect("generate prost code");
}
