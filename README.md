# VestSwap — GNK vesting slot market

An open CosmWasm contract for the Gonka network: miners sell the vesting of their mined rewards, epoch by epoch.

- `market` — the market: slots, price, purchase, distribution.
- `vault` — the vault of a single slot (one epoch of one miner).

The market has no owner and no admin: its parameters are set at creation and never change.

## Deployment compatibility

This source removes distribution rewards. Previously deployed immutable markets are
not changed by a website update: build and deploy a new market, verify its `Config` and
checksum, then connect the site to the new address. Existing slots and positions remain
on their original market and must still be claimed there. This source also adds two-tier purchase fees. The site detects the new capability
from `Config.interface_fee_max_bps`; it keeps legacy markets on their original single fee.

## Two-tier fee examples

Both parts use the miner price, not the total payment. For VestSwap (10 + 40 bps):

| Miner price | Protocol fee | Interface fee | Total buyer payment |
| --- | --- | --- | --- |
| 10 GNK | 0.1 GNK (minimum) | 0.04 GNK | 10.14 GNK |
| 100 GNK | 0.1 GNK | 0.4 GNK | 100.5 GNK |
| 1,000 GNK | 1 GNK | 4 GNK | 1,005 GNK |

Example message (replace the recipient with a valid receiving wallet):

```json
{"buy":{"slot_id":1,"shares":1000,"max_price":"10140000000","recipient":null,"interface_fee":{"recipient":"<interface-wallet>","bps":40}}}
```

The example max_price is only illustrative; quote the actual slot and share first.
Third-party interfaces can use the same deployed market without deploying their own,
while the mandatory protocol fee still goes to that market's immutable fee_address.
There is no UpdateConfig, migration entry point, owner, pause or distribution reward.

## Tests

```sh
cargo test
```

- `market/src/pricing.rs` — pricing formula and market fee.
- `market/tests/market.rs` — end-to-end scenarios on `cw-multi-test`: real market and vault
  messages, with the Gonka chain simulated (epochs, vesting and reward recipients answer the
  same gRPC queries). Covered: connecting future epochs only, opening a slot only by its miner
  and only after the reward arrives, payment to the miner and the market fee (a share of the
  price and a minimum per purchase), `max_price`, the 3% fee rate cap, the minimum purchase,
  full distribution without a caller reward, the delivery threshold, free `Claim`, switching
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
- **Mandatory protocol fee:** 0.1% (10 bps) of the miner price, minimum 0.1 GNK
  (100,000,000 ngonka), sent to immutable `fee_address`. Creation rejects other rates
  or minima. No interface can bypass or redirect it.
- **Optional interface fee:** `Buy.interface_fee = {recipient, bps}` lets any interface
  choose its own recipient and rate up to 290 bps (2.9%). Omitting it or setting it to
  null means no interface fee. VestSwap sends 40 bps (0.4%) to `fee_address`.
  Both fees are paid by the buyer on top of the miner price; `max_price` includes both.
  Each percentage rounds down independently; the minimum applies only to the protocol
  part. Small purchases can therefore exceed 3% in effective cost, not in rate.
  `Quote` accepts the same optional field and returns `protocol_fee`, `interface_fee`,
  combined `fee` and `total`. An interface recipient cannot be the market or slot vault.
  Invalid or unpayable recipients cause the entire purchase to revert.
- **No distribution reward:** buyers receive each delivered amount in full. The caller
  pays network gas; `keeper_bps` and `keeper_cap` must both be zero at creation.
- **The combined purchase fee rate is capped at 3% (10 + 290 bps).**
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
- The tests simulate vesting the way Gonka's `x/streamvesting` does it: a new arrival is
  spread over the next `vesting_epochs` on top of the existing schedule (the division
  remainder goes to the first epoch) and one entry unlocks per epoch.
- A slot's term is an estimate: the contract can see only the vesting amount, not its
  schedule. A slot opens with `opening epoch + vesting_epochs`, so open it right after the
  reward arrives. When more vesting reaches an open slot with no sales, the term becomes
  the volume-weighted average of the old and the new part; the old part still locked is
  estimated from the time since the slot was last synced, so a slot nobody touched for a
  long time is priced the same as one synced every epoch.
- `Quote` answers only for what `Buy` would accept: a slot that is not open or is off sale
  returns the `NotForSale` error instead of a zero price, and an amount below the 0.1%
  minimum that is not the whole remainder returns `PurchaseTooSmall`.
- `Routed` compares addresses ignoring case: the network accepts an all-uppercase bech32
  recipient and pays it just the same.
- Slots can be created at most 40 epochs ahead — as far as the network assigns reward
  recipients.
- `vesting_epochs` is fixed when the market is created. If network governance changes the
  reward vesting period, the estimated term and the discount drift from reality; a new
  market has to be deployed. `min_payout` has no upper bound in
  the contract: check them before deployment, they cannot be changed later.
- The vesting query was checked against the live network: for an address with no vesting it
  returns an empty list, not an error, so payouts after the full unlock are not blocked.
- The contract needs wasmd with CosmWasm 2.0 support (`payload` in submessage replies).

## Known limits

None of these lets anyone take or lock funds; they are stated so nobody has to discover them.

- **The remaining term is an estimate.** The network reports one locked total per vault, not
  a schedule, so `extend_term` derives the term from volume and elapsed time. Several
  top-ups with no sync in between make it slightly long (a slightly larger discount for the
  buyer); a late opening or a slashed schedule makes it slightly short. `Quote` and `Buy`
  always use the same term, and the error is bounded by `vesting_epochs`.
- **The config is immutable and tied to the network's vesting period.** `vesting_epochs`
  must equal the network's reward vesting (180 today). If governance changes it, a new
  market has to be created; existing slots keep paying out.
- **A market is only as honest as its config.** Anyone can create another market from the
  same code with a different `fee_address`, `min_payout` or
  `vesting_epochs`. Check `Config` and the market address before trading; an interface
  should pin the official address and show the config. `fee_address` must be able to
  receive coins, otherwise every `Buy` reverts.
- **Gas.** `CreateSlots` with 40 epochs creates 40 vaults, and `Distribute` with
  `limit: 100` sends up to 200 transfers. Measure both against the block gas limit on a
  testnet; `limit` and the number of epochs per call can be lowered by the caller.

## Incident playbook

The contracts have no owner, no pause and no upgrade path. This is deliberate: nobody,
including the authors, can freeze or move anyone's funds. It also means that a problem is
handled by the users themselves, with the messages below, and none of them needs
permission from anyone.

If a bug is suspected in the contract, in the chain's vesting module or in an interface:

1. **Stop new purchases.** Interfaces hide the Buy action and say why. Each miner calls
   `SetForSale { slot_id, for_sale: false }` on their open slots; a slot that was never
   opened is simply left unopened.
2. **Miners take what is theirs.** `WithdrawUnsold { slot_id }` sends the miner's unlocked
   part of each slot to their wallet, with no fee. For epochs that have not ended yet, the
   miner can point the reward back to their own address with the network's
   `MsgSetClaimRecipients`.
3. **Buyers take what is theirs.** `Claim { slot_id }` sends everything accrued on a
   position to its owner. It does not depend on the keeper, on the site or on the slot
   being for sale. Vesting that is still locked stays in the slot's vault and can be
   claimed the same way as it unlocks.
4. **Report it privately**, as described in `SECURITY.md`, so that the details are public
   only after users have had time to act.
5. **If the code has to change, a new market is created.** The fixed code is uploaded, a
   new market is instantiated and interfaces switch to its address. The old market keeps
   working: existing positions and unsold parts stay claimable there for as long as the
   chain runs.

Before trusting any market address, compare the code on chain with this repository:
`inferenced query wasm code-info <code_id>` must show the checksum published in
`artifacts/checksums.txt` for the audited commit.

## Mainnet launch

### 1. Build

```sh
./scripts/build.sh
```

Runs the tests and the official `cosmwasm/optimizer` 0.16.1, pinned by digest (Docker
required). That image builds with Rust 1.81, so `Cargo.lock` holds only dependencies this
compiler can build, both crates declare `rust-version = "1.81"` and CI builds with 1.81 on
every change. After `cargo update`, resolve with
`CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback` and check that CI is green. Output:
`artifacts/gnk_slot_vault.wasm`, `artifacts/gnk_slot_market.wasm` and `artifacts/checksums.txt`.
The build is reproducible: publish the checksums so anyone can compare the code on chain
with this repository.

No Docker at hand? The `Release build` workflow runs the same script on GitHub: open
Actions → Release build → Run workflow, then download the `vestswap-wasm` artifact from the
finished run and unpack it into `artifacts/`. Pushing a tag such as `v1.0.0` also attaches
the three files to a GitHub release. The checksums are printed in the run summary; a local
`./scripts/build.sh` on the same commit must give the same ones.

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
| `KEEPER_BPS` (0) | fixed to zero; no distribution reward |
| `KEEPER_CAP` (0) | fixed to zero; nonzero values are rejected by the contract |
| `MIN_PAYOUT` (1000000000) | distribution does not deliver amounts below this, ngonka |
| `FEE_ADDRESS` (required) | wallet that receives the market fee |
| `FEE_BPS` (fixed 10) | mandatory protocol rate: 0.1%; cannot be overridden |
| `FEE_MIN` (fixed 100000000) | mandatory protocol minimum: 0.1 GNK; cannot be overridden |
| `CHAIN_ID`, `NODE`, `GAS_PRICES`, `KEYRING`, `BIN` | network and CLI |

Run both steps on a test network first: measure the gas for connecting 20 epochs, a
purchase and a distribution.

### 3. Connecting the site

1. Enter the market address in the site admin — the site leaves demo mode.
2. Distribution keeper: create a separate wallet, fund it with GNK for network fees and
   add its mnemonic to the `KEEPER_MNEMONIC` secret. The keeper calls `Distribute` once an
   hour. Slots are opened by the miners themselves, in the dashboard or with their own
   script using the miner's key. The service funds all keeper gas: no reward is deducted
   from buyer payouts. Rising gas costs can delay service-funded delivery; buyers can
   always call `Claim` themselves and pay their own network fee.
3. Check the "Launch checklist" in the admin: every item must be ticked.

### 4. Before the public launch

- An independent audit of the contract.
- A trial run on a testnet, then a trial trade for a small amount on mainnet. It must
  confirm what no unit test can:
  - `MsgSetClaimRecipients` accepts a vault (a 32-byte contract address) as the recipient
    and `Routed` returns `true`;
  - the epoch reward and its vesting are credited to the vault, and `Slot` reports the
    locked amount;
  - `Activate`, `Buy` (price to the miner, protocol fee to `fee_address`, optional interface fee to its recipient, excess returned),
    `Distribute`, `Claim` and `WithdrawUnsold` each move exactly the quoted amounts;
  - `CreateSlots` with 40 epochs and `Distribute` with `limit: 100` fit in a block.

## Contributing

Questions, reviews and proposals are welcome: see `CONTRIBUTING.md`. Report anything
that puts funds at risk privately, as described in `SECURITY.md`.

## Licence

Apache-2.0, see `LICENSE`.
