#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
scripts/inventory-gpu.sh
cargo run -p cog-nvidia --features cuda --example smoke --offline
cargo test -p cog-nvidia --features cuda --offline -- --ignored
for run in 1 2 3 4 5; do
    echo "Hardware two-client run $run"
    cargo run -p cog-service --features cuda --offline -- --config config/cuda-service.json --scenario compute
done
