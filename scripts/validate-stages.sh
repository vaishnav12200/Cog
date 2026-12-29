#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
test -x /usr/bin/bwrap
/usr/bin/bwrap --version
uname -srmo
rustc --version
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --offline -- -D warnings
cargo test --workspace --offline
cargo run -p cog-service --offline -- --config config/mock-service.json
if command -v cargo-deny >/dev/null 2>&1; then
    cargo deny --offline check
elif test -x target/cargo-deny-root/bin/cargo-deny; then
    CARGO_HOME="$PWD/target/cargo-deny-home" target/cargo-deny-root/bin/cargo-deny --offline check
else
    echo 'Install cargo-deny to complete dependency-policy validation.' >&2
    exit 1
fi
