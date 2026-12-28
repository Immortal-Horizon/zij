#!/bin/sh
set -eu

# Keep Zij CI on the committed Neurust 2.0 SDK snapshot until the packages are
# available from the registry. Patch the split crates directly; host behavior
# belongs in Neurust extension points, not a source patch against SDK internals.
# A deliberate lockfile migration switches all CI jobs to the published SDK.
# Never silently fall back to the snapshot on a broken registry resolution.
if awk '/^name = / { sdk = ($0 == "name = \"neurust-core\"") }
        sdk && /^source = "registry\+/ { registry = 1 }
        END { exit !registry }' Cargo.lock; then
    echo 'Using the registry SDK from Cargo.lock'
    exit 0
fi

NEURUST_REVISION=e061ce7d2f346dfd7972dfb65496288c42826bbf
NEURUST_REPOSITORY=https://github.com/Immortal-Horizon/neurust.git

temp_root=${TMPDIR:-${RUNNER_TEMP:-/tmp}}
if command -v cygpath >/dev/null 2>&1; then
    temp_root=$(cygpath -u "$temp_root")
fi
neurust_checkout="$temp_root/zij-neurust-$NEURUST_REVISION"

if [ ! -d "$neurust_checkout/.git" ]; then
    git clone --no-checkout "$NEURUST_REPOSITORY" "$neurust_checkout"
fi
git -C "$neurust_checkout" checkout --detach "$NEURUST_REVISION"

actual_revision=$(git -C "$neurust_checkout" rev-parse HEAD)
if [ "$actual_revision" != "$NEURUST_REVISION" ]; then
    echo "Neurust checkout mismatch: expected $NEURUST_REVISION, got $actual_revision" >&2
    exit 1
fi

neurust_path=$neurust_checkout
if command -v cygpath >/dev/null 2>&1; then
    neurust_path=$(cygpath -m "$neurust_checkout")
fi

mkdir -p .cargo
if [ -e .cargo/config.toml ]; then
    echo "refusing to replace existing .cargo/config.toml in CI workspace" >&2
    exit 1
fi
cat > .cargo/config.toml <<EOF
[patch.crates-io]
neurust-core = { path = "$neurust_path/crates/neurust-core" }
neurust-providers = { path = "$neurust_path/crates/neurust-providers" }
neurust-store = { path = "$neurust_path/crates/neurust-store" }
neurust-worker = { path = "$neurust_path/crates/neurust-worker" }
neurust-workspace = { path = "$neurust_path/crates/neurust-workspace" }
neurust-mcp = { path = "$neurust_path/crates/neurust-mcp" }
neurust-shell = { path = "$neurust_path/crates/neurust-shell" }
EOF

printf 'Using Neurust %s from %s\n' "$NEURUST_REVISION" "$neurust_checkout"
