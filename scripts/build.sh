#!/usr/bin/env bash
# Builds the contracts with the official CosmWasm optimizer.
# Output: contracts/artifacts/gnk_slot_vault.wasm, gnk_slot_market.wasm and checksums.txt.
# The build is reproducible: the same source gives the same checksums, so anyone
# can compare the code on chain with this repository.
set -euo pipefail
cd "$(dirname "$0")/.."

# Pinned by digest, not only by tag: the same image for everyone who checks the checksums.
# 0.16.1 builds with Rust 1.81 for CosmWasm 2.x (Gonka runs wasmd 0.54); optimizer 0.17+
# targets CosmWasm 3 and its output would not run on the network.
OPTIMIZER="${OPTIMIZER:-cosmwasm/optimizer:0.16.1@sha256:b9c92b2900b7ebaab3499203615c1b8589592bc557355ed3432e48851ffde69e}"

cargo test --locked

docker run --rm \
  -v "$(pwd)":/code \
  --mount type=volume,source="vestswap_cache",target=/target \
  --mount type=volume,source=registry_cache,target=/usr/local/cargo/registry \
  "$OPTIMIZER"

echo
echo "Done:"
ls -l artifacts/*.wasm
cat artifacts/checksums.txt
