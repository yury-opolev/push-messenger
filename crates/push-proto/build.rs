//! Generates the protobuf types and the gRPC code with the protoc that
//! `protoc-bin-vendored` ships, so building needs no system protoc.

use std::io;

fn main() -> io::Result<()> {
    let protoc = protoc_bin_vendored::protoc_bin_path().map_err(io::Error::other)?;
    let mut config = tonic_prost_build::Config::new();
    config.protoc_executable(protoc);
    // Download chunks are slices of the loaded attachment, not copies.
    config.bytes([".push.internal.v1.DownloadPart.chunk"]);
    // They hold secrets; `src/secret_debug.rs` writes their `Debug`.
    config.skip_debug([
        ".push.internal.v1.PutPushSubscriptionRequest",
        ".push.internal.v1.PutPushSubscriptionReply",
    ]);
    tonic_prost_build::configure().compile_with_config(
        config,
        &[
            "proto/push/v1/frame.proto",
            "proto/push/internal/v1/messaging.proto",
        ],
        &["proto"],
    )
}
