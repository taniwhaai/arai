#!/usr/bin/env bash
# Build the lean Linux binary against glibc 2.28, so it starts on older systems.
# A binary needs at least the glibc it was linked with, and hooks fail open when
# the program cannot start, so the runner's own (newer) glibc must not leak in.
set -euo pipefail

target=$1
case "$target" in
  x86_64-unknown-linux-gnu)
    image=quay.io/pypa/manylinux_2_28_x86_64:2026.12.31-1@sha256:25f75f7332e4b98ba5076ee23a4214d7e4234a558dd926fc547dac0b6f7400be ;;
  aarch64-unknown-linux-gnu)
    image=quay.io/pypa/manylinux_2_28_aarch64:2026.12.31-1@sha256:457de0f08c04a2e0ad0949feb63463c9793f112da2c169fdb8d224c9b5ea7627 ;;
  *)
    echo "::error::No portable build image for $target." >&2
    exit 1 ;;
esac

# The runner's Rust toolchain works inside the image; only the C toolchain and
# glibc come from it. A separate target directory keeps the two apart.
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
docker run --rm --user "$(id -u):$(id -g)" \
  --volume "$PWD:$PWD" --workdir "$PWD" \
  --volume "$cargo_home:$cargo_home" --volume "$rustup_home:$rustup_home" \
  --env HOME=/tmp --env CARGO_HOME="$cargo_home" --env RUSTUP_HOME="$rustup_home" \
  --env CARGO_TERM_COLOR \
  "$image" bash -c 'PATH="$CARGO_HOME/bin:$PATH" exec cargo build --release --locked --target "$1" --target-dir target/portable' \
  build "$target"
