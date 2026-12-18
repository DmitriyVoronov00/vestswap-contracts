#!/usr/bin/env bash
# Builds the contracts with the official CosmWasm optimizer.
# Output: contracts/artifacts/gnk_slot_vault.wasm, gnk_slot_market.wasm and checksums.txt.
# The build is reproducible: the same source gives the same checksums, so anyone
# can compare the code on chain with this repository.
set -euo pipefail
cd "$(dirname "$0")/.."

OPTIMIZER="${OPTIMIZER:-cosmwasm/optimizer:0.16.1}"

cargo test

docker run --rm \
  -v "$(pwd)":/code \
  --mount type=volume,source="vestswap_cache",target=/target \
  --mount type=volume,source=registry_cache,target=/usr/local/cargo/registry \
  "$OPTIMIZER"

echo
echo "Done:"
ls -l artifacts/*.wasm
cat artifacts/checksums.txt
