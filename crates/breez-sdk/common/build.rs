use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    compile_protos("src/grpc/proto/breez.proto")?;
    compile_protos("src/sync/proto/sync.proto")?;
    Ok(())
}

fn compile_protos(proto: impl AsRef<Path>) -> Result<(), Box<dyn std::error::Error>> {
    let proto_path: &Path = proto.as_ref();
    let proto_dir = proto_path
        .parent()
        .ok_or("proto file should reside in a directory")?;
    let target_family = std::env::var("CARGO_CFG_TARGET_FAMILY")?;
    let target_os = std::env::var("CARGO_CFG_TARGET_OS")?;
    let is_wasm = target_family == "wasm" && target_os == "unknown";

    tonic_build::configure()
        .build_server(false)
        .build_client(true)
        .build_transport(!is_wasm)
        .compile_protos(&[proto_path], &[proto_dir])?;
    Ok(())
}
