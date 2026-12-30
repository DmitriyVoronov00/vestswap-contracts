#!/usr/bin/env bash
# Uploads the code and creates the market on the Gonka network.
#
#   KEY=deployer FEE_ADDRESS=gonka1... ./scripts/deploy.sh
#
# Optional: VAULT_CODE_ID=<id> reuses an already stored vault code instead of uploading it
# again (the vault contract does not change between market versions); LABEL=<text> sets the
# on-chain label of the new market.
#
# Requires: built artifacts/ (./scripts/build.sh), the inferenced CLI, jq and a key
# with GNK for network fees. The market has no admin (--no-admin): once created, its
# parameters and code cannot be changed, so check the values below before running.
set -euo pipefail
cd "$(dirname "$0")/.."

: "${KEY:?Set the key name: KEY=<name> ./scripts/deploy.sh}"
BIN="${BIN:-inferenced}"
CHAIN_ID="${CHAIN_ID:-gonka-mainnet}"
NODE="${NODE:-https://rpc.gonka.gg/chain-rpc}"
GAS_PRICES="${GAS_PRICES:-1000ngonka}"
KEYRING="${KEYRING:-file}"

# Market parameters. They cannot be changed after creation.
DENOM="${DENOM:-ngonka}"
VESTING_EPOCHS="${VESTING_EPOCHS:-180}"     # the network's RewardVestingPeriod
KEEPER_BPS=0                              # distribution has no reward
KEEPER_CAP=0                              # no deductions from buyer payouts
MIN_PAYOUT="${MIN_PAYOUT:-1000000000}"      # delivery threshold: 1 GNK
# Fixed protocol fee. An optional interface fee is selected in Buy, not at deployment.
: "${FEE_ADDRESS:?Set the wallet that receives the market fee: FEE_ADDRESS=gonka1...}"
FEE_BPS=10                                # fixed protocol fee: 0.1%
FEE_MIN=100000000                         # fixed protocol minimum: 0.1 GNK

for f in artifacts/gnk_slot_vault.wasm artifacts/gnk_slot_market.wasm; do
  [ -f "$f" ] || { echo "Missing $f — run ./scripts/build.sh first" >&2; exit 1; }
done
command -v jq >/dev/null || { echo "jq is required" >&2; exit 1; }

TX_FLAGS=(--from "$KEY" --keyring-backend "$KEYRING" --chain-id "$CHAIN_ID" --node "$NODE"
  --gas auto --gas-adjustment 1.4 --gas-prices "$GAS_PRICES" --output json -y)

# Waits for the transaction to be included in a block and prints its result.
wait_tx() {
  local hash="$1" out
  for _ in $(seq 1 30); do
    if out=$("$BIN" query tx "$hash" --node "$NODE" --output json 2>/dev/null); then
      if [ "$(echo "$out" | jq -r .code)" != "0" ]; then
        echo "Transaction $hash was rejected: $(echo "$out" | jq -r .raw_log)" >&2
        exit 1
      fi
      echo "$out"
      return
    fi
    sleep 3
  done
  echo "Transaction $hash did not appear on chain within 90 seconds" >&2
  exit 1
}

attr() { jq -r --arg t "$1" --arg k "$2" '[.events[] | select(.type == $t) | .attributes[] | select(.key == $k) | .value] | last'; }

store() {
  local hash
  hash=$("$BIN" tx wasm store "$1" "${TX_FLAGS[@]}" | jq -r .txhash)
  wait_tx "$hash" | attr store_code code_id
}

echo "Chain $CHAIN_ID, node $NODE, key $KEY"
echo "Parameters: vesting_epochs=$VESTING_EPOCHS keeper_bps=$KEEPER_BPS keeper_cap=$KEEPER_CAP min_payout=$MIN_PAYOUT"
echo "Market fee: fee_bps=$FEE_BPS fee_min=$FEE_MIN fee_address=$FEE_ADDRESS"
read -r -p "These parameters can never be changed. Continue? [y/N] " ok
[ "$ok" = "y" ] || exit 1

if [ -n "${VAULT_CODE_ID:-}" ]; then
  # The vault contract is unchanged between market versions: an already stored code can be reused.
  VAULT_CODE="$VAULT_CODE_ID"
  echo "1/3 Reusing the stored vault code_id: $VAULT_CODE"
else
  echo "1/3 Uploading the vault code…"
  VAULT_CODE=$(store artifacts/gnk_slot_vault.wasm)
  echo "    vault code_id: $VAULT_CODE"
fi

echo "2/3 Uploading the market code…"
MARKET_CODE=$(store artifacts/gnk_slot_market.wasm)
echo "    market code_id: $MARKET_CODE"

echo "3/3 Creating the market with no admin…"
INIT=$(jq -nc --arg denom "$DENOM" --argjson vault "$VAULT_CODE" --argjson epochs "$VESTING_EPOCHS" \
  --argjson bps "$KEEPER_BPS" --arg cap "$KEEPER_CAP" --arg min "$MIN_PAYOUT" \
  --arg fee_address "$FEE_ADDRESS" --argjson fee_bps "$FEE_BPS" --arg fee_min "$FEE_MIN" \
  '{denom: $denom, vault_code_id: $vault, vesting_epochs: $epochs, keeper_bps: $bps, keeper_cap: $cap, min_payout: $min,
    fee_address: $fee_address, fee_bps: $fee_bps, fee_min: $fee_min}')
HASH=$("$BIN" tx wasm instantiate "$MARKET_CODE" "$INIT" --label "${LABEL:-vestswap-market-v4.1}" --no-admin "${TX_FLAGS[@]}" | jq -r .txhash)
MARKET=$(wait_tx "$HASH" | attr instantiate _contract_address)

echo
echo "Market created: $MARKET"
echo "Check: $BIN query wasm contract-state smart $MARKET '{\"config\":{}}' --node $NODE"
echo "Enter this address in the site admin (Settings → Market contract address)."
