#!/bin/bash
# Builds both programs on Ubuntu 22.04, in Docker with the Rust of this account, and makes the package from them.
#
# installer/linux/build.sh OUT_FOLDER
set -euo pipefail
cd "$(dirname "$0")/../.."
out=$(realpath -m "$1")
mkdir -p target/deb "$out"
# Fetched here, because the bare system in Docker has no certificates for that.
cargo fetch --locked --target x86_64-unknown-linux-gnu
docker run --rm -v "$PWD:/work" -w /work -v "${CARGO_HOME:-$HOME/.cargo}:/cargo" -v "${RUSTUP_HOME:-$HOME/.rustup}:/rustup:ro" \
    -e CARGO_HOME=/cargo -e RUSTUP_HOME=/rustup -e CARGO_TARGET_DIR=/work/target/deb ubuntu:22.04 bash -euc '
        apt-get -qq update
        DEBIAN_FRONTEND=noninteractive apt-get -qq install -y --no-install-recommends gcc libc6-dev > /dev/null
        /cargo/bin/cargo build --locked --offline --release -p ggb-app -p ggb-service'
pwsh -NoProfile installer/third-party.ps1 -Out "$out/THIRD-PARTY.txt" -Target x86_64-unknown-linux-gnu
bash installer/linux/build-deb.sh target/deb/release "$out/THIRD-PARTY.txt" "$out"
rm "$out/THIRD-PARTY.txt"
