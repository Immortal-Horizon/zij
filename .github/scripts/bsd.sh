#!/bin/sh
set -eu
export RUSTFLAGS='-D warnings' CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
export CARGO_BUILD_JOBS=2 RUST_BACKTRACE=1
uname -a
rustc -Vv
cargo -V
sh .github/scripts/patch-neurust.sh

# Run real kernel probes before the much heavier desktop build.
cargo test --locked -p zij-client -p zij-protocol -p zij-sandbox -p zij-sandbox-bsd
# Check actual per-test reports, not just libtest's exit status (zero tests succeeds).
report=$(cargo test --color never --locked -p zij-platform-ci --test bsd_sandbox_boundary -- --format pretty) || {
    printf '%s\n' "$report"
    exit 1
}
printf '%s\n' "$report"
passed() {
    printf '%s\n' "$report" | grep -Fx "test $1 ... ok"
}
passed bsd_worker_boundary_confines_workspace_symlinks_and_host_paths
passed bsd_worker_read_write_grant_cannot_escape_workspace
passed bsd_exact_external_file_capability_allows_in_place_write
if [ "$(uname -s)" = FreeBSD ]; then
    passed capsicum_external_roots_are_transferred_as_separate_capabilities
    sh .github/scripts/ignored-test.sh zij-platform-ci --test bsd_sandbox_boundary \
        freebsd_mount_root_workspace_cannot_escape_capsicum_boundary
    pkg install -y alsa-lib fontconfig freetype2 libX11 libxcb libxkbcommon llvm
else
    passed openbsd_pledge_blocks_network_socket_creation
    passed openbsd_pledge_blocks_process_creation
    passed openbsd_external_roots_are_transferred_as_separate_capabilities
    # OpenBSD supplies FreeType and fontconfig in the base X sets.
    pkg_add libxkbcommon
fi
cargo check --workspace --all-targets --locked
cargo test --workspace --locked --no-fail-fast
