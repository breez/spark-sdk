#![allow(
    clippy::expect_used,
    clippy::get_unwrap,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::string_slice,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::unwrap_used,
    reason = "a panic in a build script fails the build with its message"
)]

fn main() {
    tonic_build::configure()
        .emit_rerun_if_changed(true)
        .build_client(true)
        .build_server(false)
        .type_attribute(".", "#[derive(serde::Serialize, serde::Deserialize)]")
        .compile_protos(
            &["../sspd/proto/ssp_internal/ssp_internal.proto"],
            &["../sspd/proto/ssp_internal"],
        )
        .unwrap();
}
