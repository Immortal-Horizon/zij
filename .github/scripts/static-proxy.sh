#!/usr/bin/env bash
set -euo pipefail
target=x86_64-unknown-linux-musl
rustup target add "$target"
cargo build --release --locked -p zij-platform-ci --example static_proxy --target "$target"
proxy=target/$target/release/examples/static_proxy
headers=$(readelf -l -d "$proxy")
if grep -Eq 'INTERP|NEEDED' <<<"$headers"; then
  echo 'Proxy must not use an image-provided loader or shared libraries' >&2
  exit 1
fi
install -Dm755 "$proxy" "$1/zij-sandbox-proxy"
