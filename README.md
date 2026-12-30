# VestSwap — GNK vesting slot market

An open CosmWasm contract for the Gonka network: miners sell the vesting of their mined rewards, epoch by epoch.

- `market` — the market: slots, price, purchase, distribution.
- `vault` — the vault of a single slot (one epoch of one miner).

The market has no owner and no admin: its parameters are set at creation and never change.

## Deployed markets

These are the only markets published by the authors. All of them have no admin and use the same
vault code. This source is `v4.1.0`, deployed as the current market below.

| Release | Market address | Market code | Market checksum (sha256) |
| --- | --- | --- | --- |
| `v4.1.0` (current) | `gonka1ur79p50u4tkx90lnrzsgx9z8c2jja3wslq2s3zxvlevvclgs4yxqnsztq4` | 132 | `1a2f43bd87880b6710df24def20e96a951bae54097079611f6a2a42f24cad4e0` |
| `v4.0.0` | `gonka1ntmyzs6ehtz0fytcx5lc2qxgkcn3yvdec5cs6maza2j2dzzsn86sw6r8zv` | 131 | `15ca23cd9f59090278d073de7f3ddc7a28c242834e730d74e18c184c50da2ada` |
| `v3.0.0` | `gonka1ny6fqcraaaxfvr9stef4z4wyl6el96dew4n6g29n3fpzzkzr0gaskm97na` | 130 | `29492f3d614011895e1fac7a4a7f8a21a0de1823156a541cf079442b87cb70fd` |
| v2 (commit `3e902a6`) | `gonka19s9v30868s5hxjcuquwzmvjaftvcl43m4fx8v3hjgm3u6v4wg8hsuhrwnj` | 129 | `af10eb72ed787cc67870728ec13b4371a97364cae4ac9ecd4c05fbe590347865` |

Vault code 128, checksum `ed2628fac9d6ba77781a2afb9b81c38111bea1dee31b02ea021240bbf092ef7c`.

To check a market, compare **all** of these, not only its answers: a market states its own
`buy_guards` and `fixed_term`, so the markers mean something only together with the checksum.

```sh
inferenced query wasm contract <market address>     # code_id, and an empty admin
inferenced query wasm code-info <code_id>           # the checksum of the market code
inferenced query wasm contract-state smart <market address> '{"config":{}}'
inferenced query wasm code-info <vault_code_id>     # the vault code named in Config
```

## Deployment compatibility

This source removes distribution rewards. Previously deployed immutable markets are
not changed by a website update: build and deploy a new market, verify its `Config` and
checksum, then connect the site to the new address. Existing slots and positions remain
on their original market and must still be claimed there. This source also adds two-tier purchase fees. The site detects the new capability
from `Config.interface_fee_max_bps`; it keeps legacy markets on their original single fee.
This source also adds the buyer limits `min_rate_ppm` and `min_nominal` to `Buy`. Markets
that accept them answer `Config.buy_guards = true`; earlier markets silently ignore the
fields, so there they give no protection and clients must not rely on them. **Markets up to
v4.0.0 do not reject a field they do not know:** a misspelled `min_rate_ppm` or
`min_nominal` passes without an error and leaves the purchase unprotected. From v4.1 any
unknown field is an error. Build messages from `market/src/msg.rs`. This source also fixes
what a slot sells and for how long when it is opened (`Config.fixed_term = true`): vesting
that reaches an open slot later is the miner's and is never sold. On earlier markets a
second reward could join an unsold open slot and leave it priced for a shorter wait than
its coins really had, so an interface must check those markets' slots against the
network's `vesting_schedule` before offering them. The vault contract is unchanged, so an
already stored vault code can be reused for the new market.

### What v4.1 changes for clients

| Change | What to do |
| --- | --- |
| Unknown message and query fields are rejected | Send only the fields of the market's own version |
| Coins attached to anything but `Buy` are rejected (`FundsNotAccepted`) | Attach none |
| A further `Buy` in a slot with another `recipient` is rejected (`RecipientDiffers`); marker `Config.fixed_recipient` | Omit it or repeat the saved one; change it with `SetDelivery` |
| `Claim` with nothing accrued succeeds and pays nothing | Read `amount` from the event |
| `Claim` and `WithdrawUnsold` take an optional `amount`, the most to pay out; marker `Config.partial_payouts` | Send it only where the marker is `true` |
| `remaining_epochs` gets shorter when later vesting speeds up the volume on sale, and the price follows | Quote before each purchase; do not compute the term from `end_epoch` |
| Events name the slot in every action; `buy` adds `recipient`, `delivery_failed` adds `amount` | Optional |

Prices without later vesting, fees, distribution and the vault code are the same as in v4.0.0.

## Two-tier fee examples

Both parts use the miner price, not the total payment. For VestSwap (10 + 40 bps):

| Miner price | Protocol fee | Interface fee | Total buyer payment |
| --- | --- | --- | --- |
| 10 GNK | 0.1 GNK (minimum) | 0.04 GNK | 10.14 GNK |
| 100 GNK | 0.1 GNK | 0.4 GNK | 100.5 GNK |
| 1,000 GNK | 1 GNK | 4 GNK | 1,005 GNK |

Example message (replace the recipient with a valid receiving wallet):

```json
{"buy":{"slot_id":1,"shares":1000,"max_price":"10140000000","recipient":null,"interface_fee":{"recipient":"<interface-wallet>","bps":40},"min_rate_ppm":1000,"min_nominal":"11000000000"}}
```

The example values are only illustrative; quote the actual slot and share first and pass
`total`, `rate_ppm` and `nominal` from the answer.
Third-party interfaces can use the same deployed market without deploying their own,
while the mandatory protocol fee still goes to that market's immutable fee_address.
There is no UpdateConfig, migration entry point, owner, pause or distribution reward.

## Tests

```sh
cargo test
```

- `market/src/pricing.rs` — pricing formula and market fee.
- `market/tests/common/mod.rs` — the simulated Gonka chain every test file shares, with
  helpers for adversarial tests (other miners, plain transfers, penalties, the real schedule
  of a vault, a check of the slot's books).
- `market/tests/attacks.rs` — attack scenarios grouped by what the attacker is after, and
  `market/tests/fuzz.rs` — seeded random runs that check the books after every transaction
  and record replay files for other implementations. Both are described in `THREAT_MODEL.md`.
- `market/tests/market.rs` — end-to-end scenarios on `cw-multi-test`: real market and vault
  messages, with the Gonka chain simulated (epochs, vesting and reward recipients answer the
  same gRPC queries, see `common`). Covered: connecting future epochs only, opening a slot only by its miner
  and only after the reward arrives, payment to the miner and the market fee (a share of the
  price and a minimum per purchase), `max_price`, `min_rate_ppm` and `min_nominal` (including
  coins sent to the vault followed by a lowered rate), the 3% fee rate cap, the minimum purchase,
  full distribution without a caller reward, the delivery threshold, free `Claim`, switching
  delivery off, withdrawing the unsold part, vault protection, and that over 180 epochs all
  vesting reaches the share owners.

## Protection

What the contract guarantees and how it is tested (`market/tests/market.rs`, "security" section):

- **Only its miner opens a slot.** An outsider cannot call `Activate`: otherwise they could
  drop "dust" in before the reward arrives and block the sale of the epoch. The command
  succeeds only after the slot's epoch has ended and only if the vault holds vesting.
- **A share is a share of the vesting that was in the vault when the slot was opened.**
  `Activate` fixes the volume on sale and the latest epoch it can last to
  (`opening epoch + vesting_epochs`) for good. Vesting that reaches the vault later is booked separately (`extra`), goes to the
  miner and is never sold. So a slot cannot be opened on "dust", bought out for next to
  nothing and then collect the real reward, and a later reward cannot leave the slot priced
  for a shorter wait than its coins have. Until the slot is opened every arrival tops up
  what will be on sale.
- **The stated term is never shorter than the real wait.** Everything locked when the slot
  is opened unlocks within `vesting_epochs`, and unlocks pay the volume on sale first, so
  the coins a buyer pays for unlock within `remaining_epochs` — earlier when the slot was
  opened late or holds later vesting of the miner. Two things can break this: a network
  penalty (the miner's part absorbs it first), and a slot opened in the last 120 blocks of
  an epoch (about 11 minutes) in which its reward also arrived. The network pays the
  epoch's part before the epoch number changes, so that term is one epoch short — about
  0.06% of the price at a 10% discount.
- **The price follows the real wait.** Later vesting in the vault pays the volume on sale
  first, so that volume runs out sooner and `remaining_epochs` says so:
  `tracked / (tracked / term + extra / vesting_epochs)`, rounded up. Both rates are lower
  bounds, so the wait is still never understated and a buyer never pays more than the coins'
  real schedule is worth. `a_late_reward_does_not_make_the_rest_of_the_slot_cheap`.
- **A message does what it says or fails.** A field the market does not know is an error, and
  so are coins attached to anything but `Buy`.
- **A further purchase cannot redirect what the buyer already holds.** `Buy.recipient` must be
  absent or equal to the saved address; only `SetDelivery` changes it.
- **Late arrivals do not delay buyers.** Unlocks are attributed to the sold base of the slot
  first. The one exception is a frozen account handed over to the vault, see Known limits.
- **Sending coins to a vault takes nothing from buyers.** The rate and the total owed to
  existing buyers do not change, and the term can only get shorter. In an open slot the coins are
  booked as an early unlock of the sold base: buyers are paid their part sooner, the miner
  gets the rest, and the same amount of real vesting moves to the miner's `extra`. An unsold
  share therefore stands for fewer locked coins afterwards — see the buyer limits below.
- **A purchase settles on the terms the buyer saw, or not at all.** `Buy` carries three
  limits: `max_price` (the most to pay, fees included; any excess is returned),
  `min_rate_ppm` (the lowest per-epoch rate) and `min_nominal` (the fewest locked coins the
  share must stand for). `Quote` returns `total`, `rate_ppm` and `nominal` to pass in them.
  The last two are optional in the message, and an interface that omits them leaves its
  users exposed: `max_price` alone does not pin a trade. The miner can send coins to the
  vault of an open slot, with or without buyers (shrinking what a share stands for), withdraw them back and
  lower the rate in the same block, so that the total stays under `max_price` while the
  buyer receives fewer locked coins with little or no discount. With the limits the purchase
  is rejected instead (`RateBelowMin`, `NominalBelowMin`). `Config.buy_guards = true` marks
  markets that accept them. Exact limits also reject a purchase that lands just after an
  epoch change or a network penalty; the buyer
  quotes again. The same happens when a large reward reaches the vault in between: the coins
  on sale then unlock sooner and cost more (`PriceAboveMax`).
- **One recipient cannot block distribution.** Each delivery in `Distribute` is isolated: if a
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

- The network reports one locked total and one balance per vault, so the contract cannot
  tell an unlock from plain coins sent to the vault, nor new vesting from none. Every free
  coin is treated as an unlock of the sold base. The alternative — booking unexplained coins
  to the miner — would let a miner route another epoch's reward into the vault to hide the
  buyers' unlocks and collect them, so it is deliberately not done. The cost is the shrinking
  sellable base described above, which `min_nominal` and `min_rate_ppm` make harmless.

- The contract cannot tell a network reward from someone else's vesting transfer. So the
  miner or their script must open a slot only after the real reward has arrived. If the
  miner opens a slot on foreign "dust", the late real reward stays with the miner but can no
  longer be sold through that slot, whether or not anyone has bought a share. An outsider cannot open a slot.
- Nobody, the miner included, can move locked vesting ahead of schedule: that is a network
  rule, not a contract one. A miner who decides not to sell receives the reward epoch by epoch.
- The ban on buying from oneself does not stop a miner from buying with a second wallet;
  that is their right and an ordinary trade paid to themselves.
- The tests simulate vesting the way Gonka's `x/streamvesting` does it: a new arrival is
  spread over the next `vesting_epochs` on top of the existing schedule (the division
  remainder goes to the first epoch) and one entry unlocks per epoch.
- A slot's term is an upper bound: the contract can see only the vesting amount, not its
  schedule. A slot opens with `opening epoch + vesting_epochs` and nothing extends it
  afterwards, so open it right after the reward arrives: a late opening sells at a larger
  discount than the real wait calls for.
- `Quote` answers only for what `Buy` would accept: a slot that is not open or is off sale
  returns the `NotForSale` error instead of a zero price, a slot with nothing left on sale
  returns `NothingLocked`, and an amount below the 0.1% minimum that is not the whole
  remainder returns `PurchaseTooSmall`.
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

- **A reward that arrives after the slot was opened cannot be sold through it.** It stays
  the miner's and unlocks to the miner. Anyone can route a token reward to a vault before
  the real one, but only the miner opens the slot, and the `activate` event states the
  amount that went on sale: open the slot after the real reward has arrived.
- **Coins sent to an open slot take volume off sale.** They are booked as an unlock of the
  volume on sale, coin for coin, and paid to the share owners — to the miner for the unsold
  part. The sender loses the coins; the same amount of real vesting becomes the miner's
  `extra`. The coins left on sale are those that unlock first, so each costs slightly more.
- **The share price after a late reward is an estimate in the buyer's favor.** The contract
  does not see the schedule and assumes the slowest one possible. At a 10% discount the miner
  loses under 1% of the price, at 50% under 5% (up to 5% and 33% before v4.1). Keep to one
  vault per epoch.
- **A frozen account handed over to a vault delays payouts.** The network lets the owner of
  certain vesting accounts transfer them to another address. The market reads the whole
  balance of the vault while only the thawed part can be sent, so it books every buyer's
  coins at once and a full `Claim` fails until enough has thawed. Claim what the vault can
  send: `Claim { slot_id, amount }`, with `amount` up to the spendable balance
  (`inferenced query bank spendable-balances <vault>`), again after each unlock. Buyers of one
  slot share the spendable coins in the order they claim; everyone is paid in full in the
  end. Deliveries through `Distribute` fail meanwhile and switch themselves off. The miner
  can withdraw only while everything owed to the buyers stays payable, and collects the
  handed-over coins too once they thaw. If the slot was still on sale, nothing is left to
  sell. Do not top up such a vault.
- **The term is longer than the real wait when the slot is opened late**, or when the vault
  holds later vesting of the miner. That is in the buyer's favor and the miner's choice.
- **The config is immutable and tied to the network's vesting period.** `vesting_epochs`
  must equal the network's reward vesting (180 today). If governance changes it, a new
  market has to be created; existing slots keep paying out.
- **A market is only as honest as its config.** Anyone can create another market from the
  same code with a different `fee_address`, `min_payout` or
  `vesting_epochs`. Check `Config` and the market address before trading; an interface
  should pin the official address and show the config. `fee_address` must be able to
  receive coins, otherwise every `Buy` reverts.
- **Whoever uploaded the vault code can stop new slots.** The uploader of a stored code may
  restrict who instantiates it, and `CreateSlots` would then fail. Slots that already exist
  are not affected. It matters only to a miner who has assigned the reward recipient but has
  not created the slot yet, hence the single transaction in "For miners" below.
- **Gas.** `Distribute` sends one transfer per buyer, up to 100 per call. The network allows
  10 million gas per transaction, and about 97 deliveries fit — fewer when recipients are
  new to the chain or transfers fail. Use `limit: 80` at most, 40 to keep a margin, and do
  not trust an estimate taken before the epoch's unlock: the real cost is higher.
  `CreateSlots` with 40 epochs creates 40 vaults; lower the number of epochs if it does not fit.
- **Several messages in one transaction fail together.** `Claim` no longer fails when there
  is nothing to pay, but `WithdrawUnsold` and every other message still can. Split large
  batches.
- **Coins sent to the market address with a plain transfer are stuck.** The market rejects
  coins attached to its own messages, but no contract can refuse a transfer.
- **`delivered` in the `distribute` event includes failed deliveries.** It is written before
  the transfers. Subtract the `amount` of each `delivery_failed` event.

## For miners

- **Create the slot and assign its vault as the reward recipient in one transaction.** If the
  recipient is assigned but the slot is never created, that epoch's reward is lost for good.
  Check with the `Routed` query before the epoch starts.
- **One vault, one reward.** Never route another epoch into a vault that is already used.
- **Open the slot on the day the reward arrives,** once the vault holds the whole amount. The
  term is counted from the opening: at a 10% discount, ten epochs late costs about 0.6% of
  the price, thirty about 1.8%. If you are late, lower the rate first.
- **Check the rate before opening.** It applies from the first second, and a sold share
  cannot be taken back.

## For buyers

- **There is one delivery address per slot, not per purchase.** A second purchase with
  another address is rejected; `SetDelivery` changes it for the whole share, everything
  already accrued included. Markets up to v4.0.0 accept such a purchase and redirect the
  whole share.
- **Use only a wallet you control.** The market cannot tell an address with no owner, someone
  else's vault or an exchange deposit that needs a memo. Coins sent there are not returned.
- **A share cannot be transferred.** Whoever "sells" one by changing the delivery address can
  change it back at any moment.
- **Claim the remainder yourself at the end.** `Distribute` skips amounts below `min_payout`,
  and nobody is obliged to call it.

## Incident playbook

The contracts have no owner, no pause and no upgrade path. This is deliberate: nobody,
including the authors, can move anyone's funds or freeze an existing slot (creating new slots
can be stopped, see Known limits). It also means that a problem is
handled by the users themselves, with the messages below, and none of them needs
permission from anyone.

If a bug is suspected in the contract, in the chain's vesting module or in an interface:

1. **Stop new purchases.** Interfaces hide the Buy action and say why. Each miner calls
   `SetForSale { slot_id, for_sale: false }` on their open slots; a slot that was never
   opened is simply left unopened.
2. **Miners take what is theirs.** `WithdrawUnsold { slot_id }` sends the miner's unlocked
   part of each slot to their wallet, with no fee. For epochs that have **not started** yet,
   the miner can point the reward back to their own address with the network's
   `MsgSetClaimRecipients`. Leave the current epoch out: the network rejects the whole
   message if it names an epoch that has already started. That reward still arrives in the
   vault; do not open the slot and withdraw the unlocks.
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

Before trusting any market address, compare it with the table in "Deployed markets": the
market code, the vault code and the absence of an admin. The checksums are also attached to
every GitHub release, and those of v2 are in `artifacts-v2/checksums.txt`.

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

- An independent audit of the contract. An AI-assisted third-party review of v2, with notes
  on v3 and v4, is public: https://github.com/rdp4by/vest-market/blob/main/audit/AUDIT.pdf.
  It is not a human audit.
- A trial run on a testnet, then a trial trade for a small amount on mainnet. It must
  confirm what no unit test can:
  - `MsgSetClaimRecipients` accepts a vault (a 32-byte contract address) as the recipient
    and `Routed` returns `true`;
  - the epoch reward and its vesting are credited to the vault, and `Slot` reports the
    locked amount;
  - `Activate`, `Buy` (price to the miner, protocol fee to `fee_address`, optional interface fee to its recipient, excess returned),
    `Distribute`, `Claim` and `WithdrawUnsold` each move exactly the quoted amounts;
  - `CreateSlots` with 40 epochs and `Distribute` with `limit: 80` fit in a transaction.

## Contributing

Questions, reviews and proposals are welcome: see `CONTRIBUTING.md`. Report anything
that puts funds at risk privately, as described in `SECURITY.md`.

## Licence

Apache-2.0, see `LICENSE`.
