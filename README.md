# VestSwap — GNK vesting slot market

An open CosmWasm contract for the Gonka network: miners sell the vesting of their mined rewards, epoch by epoch.

- `market` — the market: slots, price, purchase, distribution.
- `vault` — the vault of a single slot (one epoch of one miner).

The market has no owner and no admin: its parameters are set at creation and never change.

## Tests

```sh
cargo test
```

- `market/src/pricing.rs` — pricing formula, fee, distribution reward.
- `market/tests/market.rs` — end-to-end scenarios on `cw-multi-test`: real market and vault
  messages, with the Gonka chain simulated (epochs, vesting and reward recipients answer the
  same gRPC queries). Covered: connecting future epochs only, opening a slot only by its miner
  and only after the reward arrives, payment to the miner and the market fee (a share of the
  price and a minimum per purchase), `max_price`, the 3% fee rate cap, the minimum purchase,
  distribution with its reward and cap, the delivery threshold, free `Claim`, switching
  delivery off, withdrawing the unsold part, vault protection, and that over 180 epochs all
  vesting reaches the share owners.

## Protection

What the contract guarantees and how it is tested (`market/tests/market.rs`, "security" section):

- **Only its miner opens a slot.** An outsider cannot call `Activate`: otherwise they could
  drop "dust" in before the reward arrives and block the sale of the epoch. The command
  succeeds only after the slot's epoch has ended and only if the vault holds vesting.
- **A sold share is a share of the vesting that was in the vault at the sale.** Vesting that
  reaches the vault after the first sale is booked separately (`extra`) and goes to the
  miner. So a slot cannot be opened on "dust", bought out for next to nothing and then
  collect the real reward. While no shares are sold, incoming amounts top up the volume on
  sale and the term is recomputed by volume.
- **Late arrivals do not delay buyers.** Unlocks are attributed to the sold base of the slot
  first; payouts can only speed up.
- **Sending coins to a vault breaks nothing.** The term, the discount and the total owed to
  buyers do not change; the coins themselves end up with the miner.
- **The price cannot rise unnoticed.** `max_price` in the purchase; any excess is returned.
- **Distribution cannot be blocked.** Each delivery in `Distribute` is isolated: if a
  transfer to one recipient is impossible, the coins stay theirs and everyone else is paid.
  The minimum purchase is 0.1% of the slot (or the whole remainder), so a slot cannot be
  flooded with thousands of dust positions.
  After a failed delivery, automatic delivery for that position is switched off so the
  caller does not pay gas for the same failing transfer again; the buyer switches it back
  on with `SetDelivery`.
- **The delivery address** cannot be the market itself or the slot vault.
- **The unsold part always stays with the miner.** `WithdrawUnsold` sends the unlocks of the
  unsold part to the miner's wallet — including from a slot they never opened or removed
  from sale. No discount, market fee or distribution reward applies. A miner cannot buy a
  share in their own slot (`OwnSlot`): it would give them nothing but would leave a fake
  trade in the history.
- **There is one market fee, the same for every purchase:** `fee_bps` of the price, but at
  least `fee_min`, on top of the price, sent to `fee_address`. It is set when the market is
  created and never changes; an interface can neither raise nor bypass it, and the buyer's
  `max_price` includes it.
- **Caps are hard-coded:** market fee rate ≤ 3%, distribution reward ≤ 1% and at most
  `keeper_cap` per delivery.
- **A vault obeys only the market**, and neither contract has an admin or upgrades.

Known limitations:

- The contract cannot tell a network reward from someone else's vesting transfer. So the
  miner or their script must open a slot only after the real reward has arrived. If the
  miner opens a slot on foreign "dust" and someone buys a share, the late real reward stays
  with the miner, but it can no longer be sold through that slot. An outsider cannot open a slot.
- Nobody, the miner included, can move locked vesting ahead of schedule: that is a network
  rule, not a contract one. A miner who decides not to sell receives the reward epoch by epoch.
- The ban on buying from oneself does not stop a miner from buying with a second wallet;
  that is their right and an ordinary trade paid to themselves.
- The tests simulate the chain as follows: a new vesting arrival is merged with the old one
  and the term starts again. This must be checked against Gonka's real vesting module
  before launch.
- A slot's term is an upper estimate (`opening epoch + vesting_epochs`): the contract can see
  only the vesting amount, not its schedule. Open a slot right after the reward arrives.
- The vesting query was checked against the live network: for an address with no vesting it
  returns an empty list, not an error, so payouts after the full unlock are not blocked.
- The contract needs wasmd with CosmWasm 2.0 support (`payload` in submessage replies).

## Mainnet launch

### 1. Build

```sh
./scripts/build.sh
```

Runs the tests and the official `cosmwasm/optimizer` (Docker required). Output:
`artifacts/gnk_slot_vault.wasm`, `artifacts/gnk_slot_market.wasm` and `artifacts/checksums.txt`.
The build is reproducible: publish the checksums so anyone can compare the code on chain
with this repository.

### 2. Upload and create the market

```sh
KEY=<key name> FEE_ADDRESS=<fee wallet> ./scripts/deploy.sh
```

The script uploads the vault and market code, creates the market with no admin
(`--no-admin`) and prints its address. Requires `inferenced`, `jq` and a key with GNK for
network fees. Parameters are set with environment variables (defaults in brackets):

| Variable | Meaning |
| --- | --- |
| `VESTING_EPOCHS` (180) | how many epochs the network spreads a reward's vesting over |
| `KEEPER_BPS` (10) | distribution reward, in 0.01%; 0 — off; maximum 100 |
| `KEEPER_CAP` (50000000) | cap on the reward per delivery, ngonka |
| `MIN_PAYOUT` (1000000000) | distribution does not deliver amounts below this, ngonka |
| `FEE_ADDRESS` (required) | wallet that receives the market fee |
| `FEE_BPS` (50) | market fee per purchase, in 0.01%; default 0.5%; maximum 300 |
| `FEE_MIN` (1000000000) | smallest fee per purchase, ngonka; default 1 GNK |
| `CHAIN_ID`, `NODE`, `GAS_PRICES`, `KEYRING`, `BIN` | network and CLI |

Run both steps on a test network first: measure the gas for connecting 20 epochs, a
purchase and a distribution.

### 3. Connecting the site

1. Enter the market address in the site admin — the site leaves demo mode.
2. Distribution keeper: create a separate wallet, fund it with GNK for network fees and
   add its mnemonic to the `KEEPER_MNEMONIC` secret. The keeper calls `Distribute` once an
   hour. Slots are opened by the miners themselves, in the dashboard or with their own
   script using the miner's key.
3. Check the "Launch checklist" in the admin: every item must be ticked.

### 4. Before the public launch

- An independent audit of the contract.
- A trial trade for a small amount: connecting an epoch, the reward arriving, a purchase,
  a distribution, `Claim`, withdrawing the unsold part.

## Contributing

Questions, reviews and proposals are welcome: see `CONTRIBUTING.md`. Report anything
that puts funds at risk privately, as described in `SECURITY.md`.

## Licence

Apache-2.0, see `LICENSE`.
