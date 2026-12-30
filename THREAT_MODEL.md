# Threat model and attack tests

What an attacker could want from the market, how each route was tried, and where the test
that plays it lives. Run everything with `cargo test`; the scenarios are in
`market/tests/attacks.rs`, the randomized runs in `market/tests/fuzz.rs`, the shared
simulated chain in `market/tests/common/mod.rs`.

Who can act: a **miner** (owns a slot), a **buyer**, a **stranger** (any wallet: can send
coins anywhere, call `Distribute`, create slots, and — as any network participant — route a
reward's vesting to any address), an **interface** (builds the `Buy` message and names its
own fee) and the **network** (epoch changes, penalties).

## Directions

| # | The attacker wants | Routes tried | Result |
|---|---|---|---|
| 1 | A purchase that settles on worse terms than the buyer saw | All 128 combinations of: rate to zero, coins into the vault, `WithdrawUnsold`, an epoch change, a network penalty, a higher rate, another purchase in between — with and without the buyer limits | With the limits no combination settles below the quote; a rejected purchase costs nothing. Without them dozens do, which is why interfaces must send them. `no_combination_of_moves_settles_a_guarded_purchase_on_worse_terms` |
| 2 | A slot that looks shorter than it is | Plain coins of any size; a token reward from a stranger; random top-ups; a second real reward in an unsold open slot; a reward landing between the quote and the purchase; one to three rewards before a late opening followed by random rewards, coins, withdrawals, rate changes and purchases | The end of the term is fixed when the slot is opened and nothing extends it; later vesting can only shorten the wait. After every step the coins on sale unlock on the network within `remaining_epochs`. A reward that arrives later is the miner's and is never sold. `two_rewards_in_one_unsold_vault_cannot_understate_the_term`, `a_buyer_of_a_slot_with_a_late_reward_is_paid_within_the_term`, `the_term_on_sale_is_never_shorter_than_the_real_wait`, `nothing_moves_the_term_of_an_open_slot`, `a_reward_landing_between_the_quote_and_the_purchase_never_settles_above_the_quote`, `plain_coins_of_any_size_never_lengthen_the_term_or_overprice_a_coin`, `a_stranger_cannot_stretch_the_term_with_a_token_reward` |
| 3 | Coins that belong to buyers | The miner, every epoch for the whole term: coins to the vault, late rewards, withdrawals, rate and sale changes, purchases by a second wallet; a network penalty; strangers calling miner and buyer messages; direct calls to the vault | The buyer is never behind a buyer nobody interfered with and ends with what was bought. A penalty is taken from the miner's later vesting first. `nothing_the_miner_does_after_the_sale_takes_or_delays_a_buyer_coin`, `a_network_penalty_is_taken_from_the_miner_part_first`, `strangers_cannot_run_a_slot_or_collect_from_it` |
| 4 | Stuck, skipped or doubled deliveries | 250 buyers over three pages; a zero limit, an oversized limit, a cursor of a non-holder, a broken cursor; a recipient that cannot be paid; delivery redirected into another slot's vault | Every buyer is reached exactly once; odd cursors change nothing; an unpayable recipient keeps the coins claimable and stops only its own delivery; a redirect is a gift to that slot. `pages_of_distribute_reach_every_buyer_exactly_once`, `odd_cursors_and_limits_do_no_harm`, `a_recipient_that_cannot_be_paid_keeps_every_coin_claimable`, `delivery_into_another_slot_vault_is_only_a_gift_to_that_slot` |
| 5 | A purchase without the fee, or the fee in other hands | Splitting into minimum pieces; an interface fee above the cap, to the market or to the vault; naming yourself as the interface; no coins, too few coins, too many | The minimum applies to every piece; the protocol part always reaches `fee_address`; change is returned; the market never keeps a coin. `the_protocol_fee_cannot_be_dodged_split_or_redirected`, `payment_must_be_one_coin_of_the_market_denom_and_change_comes_back`, `rounding_never_works_for_the_buyer` |
| 6 | Someone else's slot, or a market nobody can read | Coins and vesting parked on a vault address before the slot exists; opening before the epoch ends; 480 spam slots; one epoch connected twice | Parked coins are the miner's; a slot opens only by its miner after its epoch; spam is paged and can never be sold. `coins_and_vesting_parked_on_a_future_vault_address_change_nothing`, `slot_spam_is_paged_and_real_slots_stay_reachable`, `one_epoch_is_one_slot_per_miner_whatever_the_call_shape` |
| 7 | A number that breaks | 10^30 ngonka in a slot; a slot of 181 ngonka; the highest rate at the longest term; a slot long past its term | No overflow, no zero or negative price, the books add up to the ngonka. `amounts_far_above_the_supply_do_not_overflow`, `a_slot_of_a_few_ngonka_still_adds_up`, `the_highest_rate_at_the_longest_term_still_has_a_price` |
| 8 | Slips and corners an outside review found (v4.1) | Misspelled limits; coins attached to other messages; a second purchase to another address; an empty claim in a batch; a late reward of one to nine times the slot, checked every epoch against the exact schedule; partial payouts; a frozen account on a vault, with the miner trying to withdraw first | Each is rejected, harmless or priced correctly. The price never exceeds the exact value of the schedule. `attacks.rs`, section 8 |
| 9 | Anything the scenarios above did not think of | Random runs: two miners, four buyers, a stranger and an interface act in a seeded random order (purchases with correct, sloppy and hostile limits; coins; rewards; penalties) | After every transaction: the vault holds what the books promise, the books cover what everyone can collect, locked books equal the network's locked amount, the market holds nothing and (without penalties) the coins on sale unlock within the stated term. At the end every buyer holds what was bought and the vaults are empty but for rounding dust. `fuzz.rs` |

## Findings

1. **Closed in v4: two rewards in one unsold vault understated the term (medium).** Up to
   v3, a second reward reaching an open slot with no sales joined the volume on sale and
   the term became the volume-weighted average of both parts. The older part then unlocked
   faster than the average assumed; once the averaged term had run out, the slot still
   held part of the second reward, locked for months, and priced it for one epoch. In the
   v3 test a buyer paid 99.5% for coins quoted to unlock next epoch that really unlocked
   over 90 epochs. Nobody lost coins, but they arrived later than stated and the buyer
   limits did not catch it.
   v4 fixes the volume on sale and its term in `Activate` and books every later arrival to
   the miner (`extra`), as already happened after the first sale. `Config.fixed_term`
   marks such markets. Slots of v2 and v3 markets keep the old behavior for good: an
   interface must read the vault's real schedule from the network (`vesting_schedule`) and
   not offer a slot whose volume on sale unlocks later than `remaining_epochs`. The site
   does this in `src/lib/market/schedule.ts`, with tests in `src/test/schedule.test.ts`.
2. **Closed in v4: the term was not one of the buyer limits (low).** Before the first sale
   a reward landing between the quote and the purchase stretched the term. After the slot is
   opened the wait can only get shorter; the price then rises and `max_price` rejects the
   purchase.
   `a_reward_landing_between_the_quote_and_the_purchase_never_settles_above_the_quote`.
3. **A purchase with an exact `min_nominal` can be made to fail with dust (low).** One ngonka
   sent to the vault of an open slot lowers the nominal by a fraction; the purchase is rejected, the
   buyer loses nothing and a fresh quote settles. Each failure costs the sender a transaction.
   An interface may pass a slightly lower `min_nominal`: with `min_rate_ppm` set, fewer coins
   also cost proportionally less. `dust_sent_to_the_vault_can_only_make_an_exact_purchase_fail`.
4. **Rounding dust (informational).** Every settlement rounds down by under one ngonka; the
   remainder stays in the vault for good. Over a full term with interference every epoch a
   buyer of 400 GNK was 46 ngonka short.
5. **Second-wallet trades (informational).** `OwnSlot` stops only the miner's own address.
   A second wallet trades freely, pays the protocol fee each time and shows up in the trade
   history like any purchase.
6. **Slot spam (low).** Creating slots costs only gas, and every reader pages through all of
   them. Spam slots can never be sold, but a reader that loads the whole list gets slower
   with every one. A later version can keep an index of open slots.
7. **New in v4: opening before the real reward keeps it off sale (low).** Anyone can route
   a token reward to a vault before the miner's reward arrives. If the miner opens the slot
   on that dust, the real reward is the miner's but cannot be sold through the slot. Only
   the miner can open a slot, the `activate` event states the amount that went on sale, and
   an interface should show it before the miner signs.
   `known_limit_opening_before_the_reward_keeps_it_off_sale`.
8. **New in v4: coins sent to an unsold open slot take volume off sale (low).** Free coins
   are booked as an unlock of the volume on sale; before v4 this applied only to slots
   with buyers. The sender pays coin for coin and the miner receives the coins, so it is a
   gift that also shrinks the offer; a purchase signed before it is rejected by
   `min_nominal`. `coins_sent_to_an_unsold_open_slot_cost_the_sender_what_they_take_off_sale`.
9. **A network penalty can make buyers wait longer than stated (informational).** A
   penalty is absorbed by the miner's later vesting first, which keeps buyers whole; the
   coins that replace the lost ones may unlock after the stated term.

### From a third-party review

An AI-assisted review of v2 with notes on v3 and v4
(https://github.com/rdp4by/vest-market/blob/main/audit/AUDIT.pdf) found no way to take
someone else's coins or to be paid twice. Numbers 10–18 are its points that held in v4.

10. **Closed in v4.1: a late reward cheapened the rest of an open slot (low, VS-07).** The
    miner's own later reward speeds up the volume on sale while the price kept the full term.
    `remaining_epochs` now takes the later vesting into account.
    `a_late_reward_does_not_make_the_rest_of_the_slot_cheap`.
11. **Reduced in v4.1: a frozen account handed over to a vault delays payouts (low, VS-22).**
    `sync` counts the whole balance; only its thawed part can be sent. `Claim` now takes an
    `amount`, so the spendable coins are not locked, and a withdrawal by the miner must leave
    everything owed to the buyers payable: the vault sends itself that amount in the same
    message. `a_frozen_account_on_a_vault_no_longer_locks_the_coins_that_can_be_sent`. Automatic
    delivery still fails meanwhile, and buyers of one slot share the spendable coins in the
    order they claim.
12. **The uploader of the vault code can stop new slots (low, VS-11).** Existing slots are
    not affected. Not closable in the market.
13. **Closed in v4.1: unknown message fields were ignored (low, VS-18).** A typo in a buyer
    limit removed the limit without an error. `unknown_fields_are_an_error_in_every_message`.
14. **A slot opened in the last 120 blocks of an epoch can state one epoch too few
    (informational, VS-23).** Not covered by the simulated chain.
15. **Closed in v4.1: a purchase could redirect the share already held (low, VS-12).** One
    delivery address covers the whole share. `a_further_purchase_cannot_redirect_the_share_already_held`.
16. **Closed in v4.1: coins attached to anything but `Buy` stayed in the market (low, VS-17).**
    A plain transfer to the market still cannot be refused.
    `coins_attached_to_anything_but_a_purchase_are_returned`.
17. **Closed in v4.1: a `Claim` with nothing to pay cancelled the messages signed with it
    (low, VS-19).** `a_claim_with_nothing_to_pay_does_not_cancel_the_others`.
18. **`distribute` reports failed deliveries as delivered (informational, VS-26).** The event
    precedes the transfers. From v4.1 `delivery_failed` states the amount to subtract, and
    every event names its slot. `events_name_the_slot_and_the_failed_amount`.

Left as it is on purpose: **a late opening is priced for the full term (VS-04).** Counting
the term from the reward's epoch would be right only while the vault holds one reward; with
a second one it would bring back finding 1. Interfaces lower the rate or tell the miner to
open the slot on the day of the reward.

## Randomized runs and replay files

`fuzz.rs` takes a seed and plays a few hundred random actions. `VESTSWAP_FUZZ_SEEDS=2000
cargo test --test fuzz --release` runs a longer hunt; a failure prints the seed's panic and
is reproducible, because the generator is deterministic.

The same generator records three runs into `market/tests/traces/seed-N.json`: every step,
whether it was accepted, and the full visible state after it. `cargo test` fails when the
contract no longer behaves as recorded. Other implementations of the same logic — the site's
simulator replays them in its own test suite — must reproduce every step, so a pricing or
accounting change cannot land in one place only. Regenerate after an intended change:

```sh
VESTSWAP_WRITE_TRACES=1 cargo test -p gnk-slot-market --test fuzz
```
