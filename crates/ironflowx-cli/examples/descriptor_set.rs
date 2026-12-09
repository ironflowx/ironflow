//! Prints the compiled proto, an encoded `FileDescriptorSet`, as `ironflowx-proto` exports it.
//! `ci/release-archive.sh` ships it in a release archive's `proto/`, beside the `.proto` files it
//! was compiled from, and `ci/verify-release-archive.sh` checks the archive's copy against it.

use std::io::Write as _;

fn main() -> std::io::Result<()> {
    std::io::stdout().write_all(ironflowx_proto::wire::FILE_DESCRIPTOR_SET)
}
