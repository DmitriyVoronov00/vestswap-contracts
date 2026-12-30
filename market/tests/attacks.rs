//! Adversarial scenarios, grouped by what the attacker is after. Every test plays the
//! attack with real messages on the simulated chain (`common`) and states what the
//! attacker ends up with. Tests named `known_*` pin a limit of the deployed contract:
//! they must be rewritten, not deleted, when a later version closes it (as the tests of
//! the fixed term were).

mod common;

use common::*;
use cosmwasm_std::{Addr, Uint128};
use gnk_slot_market::contract::MIN_BUY_SHARES;
use gnk_slot_market::error::ContractError;
use gnk_slot_market::msg::{ExecuteMsg, InterfaceFee, QueryMsg};

fn buy_msg(slot_id: u64, shares: u32, max_price: u128) -> ExecuteMsg {
    ExecuteMsg::Buy {
        slot_id, shares, max_price: Uint128::new(max_price), recipient: None, interface_fee: None,
        min_rate_ppm: None, min_nominal: None,
    }
}

// ───────────── 1. Changing the terms between the quote and the purchase ─────────────

/// Everything a miner (or anyone) can do to a slot after the buyer has seen a quote.
const MOVES: usize = 7;

fn play(w: &mut World, id: u64, moves: usize) {
    let (miner, other) = (w.miner.clone(), w.other.clone());
    let vault = w.vault(id);
    if moves & 1 != 0 {
        w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: 0 }, 0).unwrap();
    }
    if moves & 2 != 0 {
        w.mint(&vault, 91 * GNK);
    }
    if moves & 4 != 0 {
        let _ = w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0);
    }
    if moves & 8 != 0 {
        w.next_epoch();
    }
    if moves & 16 != 0 {
        w.slash(&vault, 30);
    }
    if moves & 32 != 0 {
        w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: 3000 }, 0).unwrap();
    }
    if moves & 64 != 0 {
        w.buy(&other, id, 500_000, 1000 * GNK).unwrap();
    }
}

#[test]
fn no_combination_of_moves_settles_a_guarded_purchase_on_worse_terms() {
    let mut settled = 0;
    let mut unguarded_worse = 0;
    for moves in 0..(1 << MOVES) {
        for guarded in [true, false] {
            let mut w = World::new();
            let id = w.open_slot();
            let (buyer, other) = (w.buyer.clone(), w.other.clone());
            w.buy(&other, id, MIN_BUY_SHARES, 10 * GNK).unwrap();
            let q = w.quote(id, 250_000).unwrap();
            play(&mut w, id, moves);
            let msg = if guarded { guarded_buy(id, 250_000, &q) } else { buy_msg(id, 250_000, q.total.u128()) };
            let before = w.balance(&buyer);
            let Ok(res) = w.run(&buyer, msg, q.total.u128()) else {
                assert_eq!(w.balance(&buyer), before, "a rejected purchase must cost nothing (moves {moves})");
                continue;
            };
            let paid = before - w.balance(&buyer);
            assert!(paid <= q.total.u128(), "moves {moves}: paid {paid} above the quoted {}", q.total);
            assert_eq!(paid, buy_attr(&res, "price") + buy_attr(&res, "fee"));
            let worse = buy_attr(&res, "nominal") < q.nominal.u128() || buy_attr(&res, "rate_ppm") < q.rate_ppm as u128;
            if guarded {
                assert!(!worse, "moves {moves}: a guarded purchase settled below the quote");
                settled += 1;
            } else if worse {
                unguarded_worse += 1;
            }
            w.check_books(id, &[buyer, other]);
        }
    }
    // The moves are real attacks: without the limits many of them go through.
    assert!(unguarded_worse >= 20, "only {unguarded_worse} unguarded purchases got worse terms");
    assert!(settled >= 2);
}

#[test]
fn dust_sent_to_the_vault_can_only_make_an_exact_purchase_fail() {
    // Griefing, not theft: one ngonka in the vault lowers the nominal below an exact
    // `min_nominal`. The buyer loses nothing and a fresh quote settles.
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, other) = (w.buyer.clone(), w.other.clone());
    w.buy(&other, id, MIN_BUY_SHARES, 10 * GNK).unwrap();
    let q = w.quote(id, TOTAL - MIN_BUY_SHARES).unwrap();
    let vault = w.vault(id);
    w.send(&other, &vault, 2);
    assert!(matches!(
        w.fail(&buyer, guarded_buy(id, TOTAL - MIN_BUY_SHARES, &q), q.total.u128()),
        ContractError::NominalBelowMin { .. }
    ));
    assert_eq!(w.balance(&buyer), 10_000 * GNK);
    w.buy_guarded(&buyer, id, TOTAL - MIN_BUY_SHARES).unwrap();
}

#[test]
fn a_reward_landing_between_the_quote_and_the_purchase_never_settles_above_the_quote() {
    // A reward routed to the vault after the quote speeds up the coins on sale, so their price
    // can only rise and their term can only shrink. A small reward changes neither; a large
    // one makes the signed purchase fail at `max_price`, and a fresh quote settles.
    for late in [GNK / 1000, 11 * GNK, 50_000 * GNK] {
        let mut w = World::new();
        let id = w.connect(START_EPOCH + 1, 5000);
        w.next_epoch();
        w.next_epoch();
        w.claim_reward(START_EPOCH + 1, 1800 * GNK);
        let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
        w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
        for _ in 0..170 {
            w.next_epoch();
        }
        let q = w.quote(id, TOTAL).unwrap();
        assert_eq!((q.remaining_epochs, q.nominal.u128()), (10, 100 * GNK));
        let vault = w.vault(id);
        w.add_vesting(&vault, late);
        let fresh = w.quote(id, TOTAL).unwrap();
        assert_eq!(fresh.nominal, q.nominal);
        assert!(fresh.remaining_epochs <= q.remaining_epochs && fresh.price >= q.price);
        assert!(fresh.price.u128() <= w.exact_value(id) + 1);
        let q = if late < 100 * GNK {
            assert_eq!(fresh, q);
            q
        } else {
            let before = w.balance(&buyer);
            assert!(matches!(w.fail(&buyer, guarded_buy(id, TOTAL, &q), q.total.u128()), ContractError::PriceAboveMax { .. }));
            assert_eq!(w.balance(&buyer), before);
            fresh
        };
        let res = w.run(&buyer, guarded_buy(id, TOTAL, &q), q.total.u128()).unwrap();
        assert_eq!(buy_attr(&res, "nominal"), q.nominal.u128());
        assert_eq!(buy_attr(&res, "remaining_epochs"), q.remaining_epochs as u128);
        assert_eq!(buy_attr(&res, "price"), q.price.u128());
        // The buyer is paid in full within the term that was on the screen.
        for _ in 0..q.remaining_epochs {
            w.next_epoch();
        }
        w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
        let got = w.position(&buyer, id).position.received.u128();
        assert!(got + 1000 >= q.nominal.u128(), "late reward {late}: buyer got {got}");
        w.check_books(id, &[buyer]);
    }
}

// ───────────── 2. Lying about the term ─────────────

#[test]
fn two_rewards_in_one_unsold_vault_cannot_understate_the_term() {
    // The route that worked on earlier versions: a second reward joins an open slot nobody
    // has bought from, the term is averaged, the first part unlocks faster than the average
    // and the rest is later priced as if it unlocked next epoch. Now the second reward is
    // never on sale: once the fixed term has run out the slot has nothing left to sell.
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 5000);
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, 2000 * GNK);
    let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    w.exec(&miner, ExecuteMsg::SetForSale { slot_id: id, for_sale: false }, 0).unwrap();
    let vault = w.vault(id);
    for _ in 0..100 {
        w.next_epoch();
    }
    w.add_vesting(&vault, 100 * GNK);
    w.distribute(id);
    let slot = w.slot(id);
    // 888.9 GNK over 80 epochs plus 100 GNK over 180: the base is paid within 77 epochs.
    assert_eq!((slot.remaining_epochs, slot.slot.extra.u128()), (77, 100 * GNK));
    for _ in 0..90 {
        w.next_epoch();
        w.check_term(id);
    }
    w.exec(&miner, ExecuteMsg::SetForSale { slot_id: id, for_sale: true }, 0).unwrap();

    // The network still holds half of the second reward for 90 more epochs...
    assert_eq!(w.real_last_epoch(&vault), 90);
    let slot = w.slot(id);
    // ...and all of it is the miner's: nothing is on sale and nothing has a price.
    assert_eq!(slot.locked.u128(), 0);
    assert_eq!(slot.slot.extra.u128(), w.locked(&vault));
    assert_eq!(slot.full_price.u128(), 0);
    assert!(w.quote(id, TOTAL).is_err());
    assert_eq!(w.fail(&buyer, buy_msg(id, TOTAL, 1000 * GNK), 1000 * GNK), ContractError::NothingLocked);
    assert_eq!(w.balance(&buyer), 10_000 * GNK);
    // The miner collects both rewards in full.
    for _ in 0..90 {
        w.next_epoch();
    }
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&miner), 2100 * GNK);
}

#[test]
fn a_buyer_of_a_slot_with_a_late_reward_is_paid_within_the_term() {
    // The same slot bought right after the second reward arrived: the buyer gets the first
    // reward's remainder only, and never later than an even payout over the stated term.
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, vault) = (w.buyer.clone(), w.vault(id));
    for _ in 0..100 {
        w.next_epoch();
    }
    w.add_vesting(&vault, 3000 * GNK);
    let q = w.buy_guarded(&buyer, id, TOTAL).unwrap();
    assert_eq!((q.remaining_epochs, q.nominal.u128()), (20, 444_444_444_400));
    for epoch in 1..=q.remaining_epochs as u128 {
        w.next_epoch();
        w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).ok();
        let got = w.position(&buyer, id).position.received.u128();
        let even = q.nominal.u128() * epoch / q.remaining_epochs as u128;
        assert!(got + 1000 >= even, "epoch {epoch}: {got} received, an even payout gives {even}");
        w.check_term(id);
    }
    let got = w.position(&buyer, id).position.received.u128();
    assert!(got <= q.nominal.u128() && got + 1000 >= q.nominal.u128());
    // The late reward is untouched by the sale.
    assert_eq!(w.slot(id).slot.extra.u128(), w.locked(&vault));
}

#[test]
fn the_term_on_sale_is_never_shorter_than_the_real_wait() {
    // Random slots: one to three rewards before opening, opened early or late, then rewards,
    // coins, withdrawals, rate changes, purchases and deliveries in a random order. After
    // every step the coins on sale unlock within `remaining_epochs` on the network.
    let mut rng = Rng(0xf1ed);
    let mut sales = 0;
    for _ in 0..60 {
        let mut w = World::new();
        let id = w.connect(START_EPOCH + 1, rng.range(0, 5000) as u32);
        let (miner, buyer, other, vault) = (w.miner.clone(), w.buyer.clone(), w.other.clone(), w.vault(id));
        w.next_epoch();
        w.next_epoch();
        for _ in 0..rng.range(1, 3) {
            w.add_vesting(&vault, rng.range(1, 3000) as u128 * GNK / 7);
            for _ in 0..rng.range(0, 60) {
                w.next_epoch();
            }
        }
        w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
        let end = w.slot(id).slot.end_epoch;
        w.check_term(id);
        for _ in 0..40 {
            for _ in 0..rng.range(0, 12) {
                w.next_epoch();
            }
            match rng.range(0, 6) {
                0 => w.add_vesting(&vault, rng.range(1, 3000) as u128 * GNK / 7),
                1 => w.send(&other, &vault, rng.range(1, 40_000) as u128 * GNK / 1000),
                2 => { let _ = w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0); }
                3 => w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: rng.range(0, 5000) as u32 }, 0).unwrap(),
                4 => {
                    if w.buy_guarded(&buyer, id, rng.range(1, 300) as u32 * 1000).is_ok() {
                        sales += 1;
                    }
                }
                5 => { let _ = w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0); }
                _ => w.distribute(id),
            }
            w.check_term(id);
            // The buyer never pays more than the real schedule of the coins is worth.
            let (price, exact) = (w.slot(id).full_price.u128(), w.exact_value(id));
            assert!(price <= exact + 1, "priced at {price}, worth {exact}");
            w.check_books(id, &[buyer.clone()]);
            assert_eq!(w.slot(id).slot.end_epoch, end, "the term moved after the slot was opened");
        }
    }
    assert!(sales > 100, "only {sales} purchases: the runs must actually trade");
}

#[test]
fn known_limit_opening_before_the_reward_keeps_it_off_sale() {
    // Anyone can route a token reward to a vault before the real one arrives, but only the
    // miner can open the slot. A miner who opens on that dust keeps the real reward — it
    // cannot be sold through this slot any more. The `activate` event states what was opened.
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1000);
    let (miner, other, vault) = (w.miner.clone(), w.other.clone(), w.vault(id));
    w.next_epoch();
    w.next_epoch();
    w.add_vesting(&vault, 1000);
    assert_eq!(w.fail(&other, ExecuteMsg::Activate { slot_id: id }, 0), ContractError::NotMiner);
    let res = w.run(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    let opened = res.events.iter().flat_map(|e| e.attributes.iter()).find(|a| a.key == "locked").unwrap().value.clone();
    assert_eq!(opened, "1000");
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    let slot = w.slot(id);
    assert_eq!((slot.locked.u128(), slot.slot.extra.u128()), (1000, 1000 * GNK));
    for _ in 0..VESTING {
        w.next_epoch();
    }
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&miner), 1000 * GNK + 1000);
}

#[test]
fn coins_sent_to_an_unsold_open_slot_cost_the_sender_what_they_take_off_sale() {
    // Free coins are booked as an unlock of the volume on sale. A sender can shrink it only
    // coin for coin, as a gift to the miner. The coins left on sale are those the network
    // unlocks first, so they wait less and cost what that shorter wait is worth. A purchase signed before it is rejected instead of settling for fewer coins.
    let mut w = World::new();
    let id = w.open_slot();
    let (miner, buyer, other, vault) = (w.miner.clone(), w.buyer.clone(), w.other.clone(), w.vault(id));
    let q = w.quote(id, TOTAL).unwrap();
    w.send(&other, &vault, 300 * GNK);
    let slot = w.slot(id);
    assert_eq!((slot.locked.u128(), slot.miner_claimable.u128()), (700 * GNK, 300 * GNK));
    assert_eq!((q.remaining_epochs, slot.remaining_epochs), (180, 126));
    w.check_term(id);
    assert!(matches!(w.fail(&buyer, guarded_buy(id, TOTAL, &q), q.total.u128()), ContractError::NominalBelowMin { .. }));
    assert_eq!(w.balance(&buyer), 10_000 * GNK);
    let fresh = w.quote(id, TOTAL).unwrap();
    assert!(fresh.price.u128() * q.nominal.u128() > q.price.u128() * fresh.nominal.u128());
    assert!(fresh.price.u128() <= w.exact_value(id) + 1);
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&miner), 300 * GNK);
}

#[test]
fn plain_coins_of_any_size_never_lengthen_the_term_or_overprice_a_coin() {
    for amount in [1, GNK, 500 * GNK, 5000 * GNK] {
        let mut w = World::new();
        let id = w.open_slot();
        for _ in 0..30 {
            w.next_epoch();
        }
        let before = w.slot(id);
        let (other, vault) = (w.other.clone(), w.vault(id));
        w.send(&other, &vault, amount);
        w.distribute(id);
        let after = w.slot(id);
        assert!(after.remaining_epochs <= before.remaining_epochs, "coins {amount}");
        assert_eq!(after.slot.end_epoch, before.slot.end_epoch);
        w.check_term(id);
        assert_eq!(after.locked.u128(), before.locked.u128().saturating_sub(amount));
        assert!(after.full_price.u128() <= w.exact_value(id) + 1, "coins {amount}");
    }
}

#[test]
fn a_stranger_cannot_stretch_the_term_with_a_token_reward() {
    // Anyone on the network can route a reward to any address. In an open slot it is booked
    // to the miner and moves neither the term nor the price.
    let mut w = World::new();
    let id = w.open_slot();
    for _ in 0..150 {
        w.next_epoch();
    }
    let before = w.slot(id);
    assert_eq!(before.remaining_epochs, 30);
    let vault = w.vault(id);
    w.add_vesting(&vault, GNK / 100);
    w.distribute(id);
    let after = w.slot(id);
    assert_eq!(after.remaining_epochs, 30);
    assert_eq!(after.full_price, before.full_price);
}

#[test]
fn nothing_moves_the_term_of_an_open_slot() {
    let mut rng = Rng(0x7e57);
    for _ in 0..30 {
        let mut w = World::new();
        let id = w.open_slot();
        let vault = w.vault(id);
        let end = w.slot(id).slot.end_epoch;
        for _ in 0..12 {
            for _ in 0..rng.range(0, 25) {
                w.next_epoch();
            }
            match rng.range(0, 2) {
                0 => w.add_vesting(&vault, rng.range(1, 3000) as u128 * GNK / 7),
                1 => w.mint(&vault, rng.range(1, 3000) as u128 * GNK / 7),
                _ => {}
            }
            if rng.chance(60) {
                w.distribute(id);
            }
            assert_eq!(w.slot(id).slot.end_epoch, end);
            w.check_books(id, &[]);
            w.check_term(id);
        }
    }
}

// ───────────── 3. Taking from buyers after the sale ─────────────

#[test]
fn nothing_the_miner_does_after_the_sale_takes_or_delays_a_buyer_coin() {
    // Two identical slots and buyers; in the second the miner interferes every epoch with
    // everything he has. The buyer of the second is never behind the quiet one.
    let run = |interfere: bool| -> (Vec<u128>, u128) {
        let mut w = World::new();
        let id = w.open_slot();
        let (miner, buyer, other, vault) = (w.miner.clone(), w.buyer.clone(), w.other.clone(), w.vault(id));
        let q = w.buy_guarded(&buyer, id, 400_000).unwrap();
        let mut rng = Rng(42);
        let mut received = vec![];
        for epoch in 0..VESTING + 5 {
            w.next_epoch();
            if interfere {
                match rng.range(0, 6) {
                    0 => w.send(&other, &vault, rng.range(1, 20) as u128 * GNK),
                    1 => w.add_vesting(&vault, rng.range(1, 400) as u128 * GNK),
                    2 => { let _ = w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0); }
                    3 => w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: rng.range(0, 5555) as u32 }, 0).unwrap(),
                    4 => w.exec(&miner, ExecuteMsg::SetForSale { slot_id: id, for_sale: epoch % 2 == 0 }, 0).unwrap(),
                    5 => { let _ = w.buy(&other, id, MIN_BUY_SHARES, 100 * GNK); }
                    _ => w.distribute(id),
                }
                let _ = w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0);
            }
            let _ = w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0);
            received.push(w.position(&buyer, id).position.received.u128());
            w.check_books(id, &[buyer.clone(), other.clone()]);
        }
        (received, q.nominal.u128())
    };
    let (quiet, nominal) = run(false);
    let (noisy, _) = run(true);
    for (epoch, (a, b)) in quiet.iter().zip(&noisy).enumerate() {
        assert!(b + 1000 >= *a, "epoch {epoch}: {b} with interference, {a} without");
    }
    let last = *quiet.last().unwrap();
    assert!(last <= nominal && last >= nominal - 1000, "quiet buyer got {last} of {nominal}");
    // Every settlement rounds down by under one ngonka; that dust is the only difference.
    assert!(*noisy.last().unwrap() + 1000 >= last);
}

#[test]
fn a_network_penalty_is_taken_from_the_miner_part_first() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, vault) = (w.buyer.clone(), w.vault(id));
    let q = w.buy_guarded(&buyer, id, 500_000).unwrap();
    // A later reward of the miner in the same vault is his cushion.
    w.add_vesting(&vault, 300 * GNK);
    w.distribute(id);
    w.slash(&vault, 20);
    for _ in 0..VESTING + 2 {
        w.next_epoch();
    }
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    // 20% of 1300 GNK = 260 GNK is below the miner's 300 GNK cushion: the buyer is whole.
    let got = w.position(&buyer, id).position.received.u128();
    assert!(got >= q.nominal.u128() - 1000, "buyer got {got} of {}", q.nominal);
    w.check_books(id, &[buyer]);
}

#[test]
fn strangers_cannot_run_a_slot_or_collect_from_it() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, other) = (w.buyer.clone(), w.other.clone());
    w.buy_guarded(&buyer, id, 300_000).unwrap();
    w.next_epoch();
    for msg in [
        ExecuteMsg::SetRate { slot_id: id, rate_ppm: 0 },
        ExecuteMsg::SetForSale { slot_id: id, for_sale: false },
        ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None },
        ExecuteMsg::Activate { slot_id: id },
    ] {
        assert_eq!(w.fail(&other, msg.clone(), 0), ContractError::NotMiner);
        assert_eq!(w.fail(&buyer, msg, 0), ContractError::NotMiner);
    }
    assert_eq!(w.fail(&other, ExecuteMsg::Claim { slot_id: id, amount: None }, 0), ContractError::NoPosition);
    let hijack = ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(other.to_string()), auto: None };
    assert_eq!(w.fail(&other, hijack, 0), ContractError::NoPosition);
    // The vault itself answers only to the market.
    let vault = w.vault(id);
    let pay = gnk_slot_vault::ExecuteMsg::Pay {
        denom: DENOM.into(),
        payouts: vec![gnk_slot_vault::Payout { to: other.to_string(), amount: Uint128::new(GNK) }],
    };
    assert!(cw_multi_test::Executor::execute_contract(&mut w.app, other.clone(), vault, &pay, &[]).is_err());
}

// ───────────── 4. Delivery and distribution ─────────────

#[test]
fn pages_of_distribute_reach_every_buyer_exactly_once() {
    let mut w = World::new();
    let id = w.open_slot();
    let buyers: Vec<_> = (0..250).map(|i| w.actor(&format!("crowd{i}"), 100)).collect();
    for b in &buyers {
        w.buy_guarded(b, id, 4000).unwrap();
    }
    assert_eq!(w.slot(id).slot.holders, 250);
    // 1000 GNK / 180 per epoch: each 0.4% share needs 45 epochs to reach the 1 GNK threshold.
    for _ in 0..50 {
        w.next_epoch();
    }
    let keeper = w.keeper.clone();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let msg = ExecuteMsg::Distribute { slot_id: id, start_after: cursor.clone(), limit: Some(u32::MAX) };
        let res = w.run(&keeper, msg, 0).unwrap();
        pages += 1;
        cursor = res
            .events
            .iter()
            .flat_map(|e| e.attributes.iter())
            .find(|a| a.key == "next")
            .map(|a| a.value.clone());
        if cursor.is_none() {
            break;
        }
    }
    // The page size is capped at 100 whatever the caller asks for.
    assert_eq!(pages, 3);
    let each = w.balance(&buyers[0]);
    for b in &buyers {
        assert_eq!(w.balance(b), each);
        assert_eq!(w.positions(b)[0].claimable.u128(), 0);
    }
    // A second round in the same epoch finds nothing to deliver.
    let before = w.balance(&w.vault(id));
    w.distribute(id);
    assert_eq!(w.balance(&w.vault(id)), before);
    w.check_books(id, &buyers);
}

#[test]
fn odd_cursors_and_limits_do_no_harm() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, keeper, other) = (w.buyer.clone(), w.keeper.clone(), w.other.clone());
    w.buy_guarded(&buyer, id, 500_000).unwrap();
    w.next_epoch();
    let owed = w.positions(&buyer)[0].claimable.u128();
    for (start_after, limit) in [(None, Some(0)), (Some(other.to_string()), None), (Some(buyer.to_string()), Some(5))] {
        let _ = w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after, limit }, 0);
        w.check_books(id, &[buyer.clone()]);
    }
    assert!(w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: Some("nonsense".into()), limit: None }, 0).is_err());
    assert!(w.exec(&keeper, ExecuteMsg::Distribute { slot_id: 999, start_after: None, limit: None }, 0).is_err());
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    // Whatever the cursors skipped or delivered, the buyer ends with exactly what was owed.
    assert_eq!(w.position(&buyer, id).position.received.u128(), owed);
}

#[test]
fn a_recipient_that_cannot_be_paid_keeps_every_coin_claimable() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, other, blocked) = (w.buyer.clone(), w.other.clone(), w.blocked.clone());
    w.buy_guarded(&buyer, id, 300_000).unwrap();
    w.buy_guarded(&other, id, 300_000).unwrap();
    let broken = ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(blocked.to_string()), auto: None };
    w.exec(&buyer, broken, 0).unwrap();
    for _ in 0..3 {
        w.next_epoch();
        w.distribute(id);
        w.check_books(id, &[buyer.clone(), other.clone()]);
    }
    let pos = w.position(&buyer, id);
    assert!(!pos.position.auto);
    assert_eq!(pos.position.received.u128(), 0);
    // The same share accrued the same amount (each settlement rounds down by under one ngonka).
    let paid_to_other = w.position(&other, id).position.received.u128();
    assert!(pos.claimable.u128() >= paid_to_other && pos.claimable.u128() <= paid_to_other + 3);
    // A direct claim to the same address fails as a whole; a working address gets it all.
    assert!(w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).is_err());
    let fixed = ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(buyer.to_string()), auto: Some(true) };
    w.exec(&buyer, fixed, 0).unwrap();
    let before = w.balance(&buyer);
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&buyer) - before, pos.claimable.u128());
}

#[test]
fn delivery_into_another_slot_vault_is_only_a_gift_to_that_slot() {
    let mut w = World::new();
    let first = w.open_slot();
    let second_miner = w.actor("second-miner", 0);
    let second = w.connect_as(&second_miner, START_EPOCH + 5, 1000);
    for _ in 0..4 {
        w.next_epoch();
    }
    w.reward_as(&second_miner, START_EPOCH + 5, 500 * GNK);
    w.exec(&second_miner, ExecuteMsg::Activate { slot_id: second }, 0).unwrap();
    let (buyer, other) = (w.buyer.clone(), w.other.clone());
    let q = w.buy_guarded(&other, second, 500_000).unwrap();
    w.buy_guarded(&buyer, first, 500_000).unwrap();
    let redirect = ExecuteMsg::SetDelivery { slot_id: first, recipient: Some(w.vault(second).to_string()), auto: None };
    w.exec(&buyer, redirect, 0).unwrap();
    for _ in 0..VESTING + 2 {
        w.next_epoch();
        w.distribute(first);
        w.check_books(second, &[other.clone()]);
    }
    w.exec(&other, ExecuteMsg::Claim { slot_id: second, amount: None }, 0).unwrap();
    assert!(w.position(&other, second).position.received.u128() >= q.nominal.u128() - 1000);
    // The market and the slot's own vault are refused: coins would be stuck there.
    for bad in [w.market.to_string(), w.vault(first).to_string()] {
        let msg = ExecuteMsg::SetDelivery { slot_id: first, recipient: Some(bad), auto: None };
        assert_eq!(w.fail(&buyer, msg, 0), ContractError::BadRecipient);
    }
}

// ───────────── 5. Fees and payment ─────────────

#[test]
fn the_protocol_fee_cannot_be_dodged_split_or_redirected() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, other, fee_wallet) = (w.buyer.clone(), w.other.clone(), w.fee_wallet.clone());
    let whole = w.quote(id, 100_000).unwrap();
    // Splitting a purchase never lowers the fee: the minimum applies to every piece.
    let mut fees = 0;
    for _ in 0..100 {
        fees += w.buy_guarded(&buyer, id, 1000).unwrap().protocol_fee.u128();
    }
    assert!(fees >= whole.protocol_fee.u128());
    assert_eq!(w.balance(&fee_wallet), fees);

    // The interface part is capped and can never name the market or the vault.
    let with_fee = |recipient: String, bps: u16| ExecuteMsg::Buy {
        slot_id: id, shares: 1000, max_price: Uint128::new(10 * GNK), recipient: None,
        interface_fee: Some(InterfaceFee { recipient, bps }), min_rate_ppm: None, min_nominal: None,
    };
    assert!(w.exec(&other, with_fee(other.to_string(), 291), 10 * GNK).is_err());
    assert!(w.exec(&other, with_fee(w.market.to_string(), 10), 10 * GNK).is_err());
    assert!(w.exec(&other, with_fee(w.vault(id).to_string(), 10), 10 * GNK).is_err());
    // Naming yourself as the interface is allowed and changes nothing for the protocol.
    let before = w.balance(&fee_wallet);
    w.exec(&other, with_fee(other.to_string(), 290), 10 * GNK).unwrap();
    assert_eq!(w.balance(&fee_wallet) - before, GNK / 10);
}

#[test]
fn payment_must_be_one_coin_of_the_market_denom_and_change_comes_back() {
    let mut w = World::new();
    let id = w.open_slot();
    let buyer = w.buyer.clone();
    let q = w.quote(id, 100_000).unwrap();
    // Nothing attached, too little attached.
    assert!(matches!(w.fail(&buyer, guarded_buy(id, 100_000, &q), 0), ContractError::InsufficientFunds { .. }));
    assert!(matches!(
        w.fail(&buyer, guarded_buy(id, 100_000, &q), q.total.u128() - 1),
        ContractError::InsufficientFunds { .. }
    ));
    // Overpaying returns the difference in the same transaction.
    w.exec(&buyer, guarded_buy(id, 100_000, &q), q.total.u128() + 77 * GNK).unwrap();
    assert_eq!(w.balance(&buyer), 10_000 * GNK - q.total.u128());
    assert_eq!(w.balance(&w.market), 0);
}

#[test]
fn rounding_never_works_for_the_buyer() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1234);
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, 777_777_777_777);
    let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    let whole = w.quote(id, TOTAL).unwrap();
    let mut price = 0;
    let mut nominal = 0;
    for _ in 0..1000 {
        let q = w.buy_guarded(&buyer, id, 1000).unwrap();
        price += q.price.u128();
        nominal += q.nominal.u128();
    }
    assert!(price >= whole.price.u128());
    assert!(nominal <= whole.nominal.u128());
    assert_eq!(w.slot(id).slot.sold_shares, TOTAL);
}

#[test]
fn a_second_wallet_trade_is_possible_and_costs_the_fee() {
    // The ban on buying your own slot is not a wash-trading barrier: a second wallet of the
    // miner trades freely. It costs the protocol fee every time and moves no one else's coins.
    let mut w = World::new();
    let id = w.open_slot();
    let (miner, fee_wallet) = (w.miner.clone(), w.fee_wallet.clone());
    w.mint(&miner, 1000 * GNK);
    assert_eq!(w.fail(&miner, buy_msg(id, 100_000, 1000 * GNK), 1000 * GNK), ContractError::OwnSlot);
    let alias = w.actor("miner-second-wallet", 1000);
    let q = w.buy_guarded(&alias, id, 100_000).unwrap();
    assert_eq!(w.balance(&miner), 1000 * GNK + q.price.u128());
    assert_eq!(w.balance(&fee_wallet), q.protocol_fee.u128());
}

// ───────────── 6. Slots, vault addresses and spam ─────────────

#[test]
fn coins_and_vesting_parked_on_a_future_vault_address_change_nothing() {
    let mut w = World::new();
    let (miner, other) = (w.miner.clone(), w.other.clone());
    let epoch = START_EPOCH + 3;
    let predicted: String = w
        .app
        .wrap()
        .query_wasm_smart(&w.market, &QueryMsg::VaultAddress { miner: miner.to_string(), epoch })
        .unwrap();
    let predicted = cosmwasm_std::Addr::unchecked(predicted);
    w.send(&other, &predicted, 5 * GNK);
    w.add_vesting(&predicted, 3 * GNK);
    let id = w.connect(epoch, 1000);
    assert_eq!(w.vault(id), predicted);
    // The slot cannot be opened on it before its own epoch ends, by anyone.
    assert_eq!(w.fail(&miner, ExecuteMsg::Activate { slot_id: id }, 0), ContractError::EpochNotEnded { epoch });
    assert_eq!(w.fail(&other, ExecuteMsg::Activate { slot_id: id }, 0), ContractError::NotMiner);
    // The parked coins are the miner's: nobody bought anything.
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&miner), 5 * GNK);
    w.check_books(id, &[]);
}

#[test]
fn slot_spam_is_paged_and_real_slots_stay_reachable() {
    let mut w = World::new();
    for i in 0..12 {
        let spammer = w.actor(&format!("spam{i}"), 0);
        let epochs: Vec<u64> = (START_EPOCH + 1..=START_EPOCH + 40).collect();
        w.exec(&spammer, ExecuteMsg::CreateSlots { epochs, rate_ppm: 0 }, 0).unwrap();
    }
    let miner = w.miner.clone();
    let id = w.connect_as(&miner, START_EPOCH + 1, 1000);
    assert_eq!(id, 481);
    // One page is at most 100 slots; a reader that follows the cursor sees all of them.
    let page: Vec<gnk_slot_market::msg::SlotResponse> = w
        .app
        .wrap()
        .query_wasm_smart(&w.market, &QueryMsg::Slots { start_after: None, limit: Some(u32::MAX) })
        .unwrap();
    assert_eq!(page.len(), 100);
    assert_eq!(w.all_slots().len(), 481);
    // Spam slots can never be sold: they hold nothing and only their creator could open them.
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    let open: Vec<u64> = w.all_slots().into_iter().filter(|s| s.slot.activated_epoch.is_some()).map(|s| s.slot.id).collect();
    assert_eq!(open, vec![id]);
}

#[test]
fn one_epoch_is_one_slot_per_miner_whatever_the_call_shape() {
    let mut w = World::new();
    let miner = w.miner.clone();
    let e = START_EPOCH + 2;
    assert!(w.exec(&miner, ExecuteMsg::CreateSlots { epochs: vec![e, e], rate_ppm: 0 }, 0).is_err());
    assert!(w.all_slots().is_empty());
    w.exec(&miner, ExecuteMsg::CreateSlots { epochs: vec![e], rate_ppm: 0 }, 0).unwrap();
    assert_eq!(w.fail(&miner, ExecuteMsg::CreateSlots { epochs: vec![e + 1, e], rate_ppm: 0 }, 0), ContractError::SlotExists { epoch: e });
    assert_eq!(w.all_slots().len(), 1);
    assert_eq!(w.fail(&miner, ExecuteMsg::CreateSlots { epochs: vec![], rate_ppm: 0 }, 0), ContractError::BadEpochList);
    assert!(matches!(
        w.fail(&miner, ExecuteMsg::CreateSlots { epochs: vec![e + 5], rate_ppm: 5556 }, 0),
        ContractError::RateTooHigh { .. }
    ));
}

// ───────────── 7. Numbers at the edges ─────────────

#[test]
fn amounts_far_above_the_supply_do_not_overflow() {
    let huge = 10u128.pow(30);
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 5555);
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, huge);
    let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    w.mint(&buyer, huge);
    let q = w.buy_guarded(&buyer, id, 999_999).unwrap();
    assert!(q.total.u128() > 0 && q.total.u128() < huge);
    for _ in 0..VESTING + 1 {
        w.next_epoch();
    }
    w.distribute(id);
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    assert!(w.position(&buyer, id).position.received.u128() >= q.nominal.u128() - 1000);
    w.check_books(id, &[buyer]);
}

#[test]
fn a_slot_of_a_few_ngonka_still_adds_up() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 5555);
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, 181);
    let (miner, buyer, other) = (w.miner.clone(), w.buyer.clone(), w.other.clone());
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    let q = w.buy_guarded(&buyer, id, 500_000).unwrap();
    // The price rounds up to at least one ngonka and the fee minimum applies.
    assert!(q.price.u128() >= 1 && q.protocol_fee.u128() == GNK / 10);
    w.buy_guarded(&other, id, 500_000).unwrap();
    for _ in 0..VESTING + 1 {
        w.next_epoch();
    }
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    w.exec(&other, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    let paid_out = w.position(&buyer, id).position.received.u128() + w.position(&other, id).position.received.u128();
    assert!(paid_out <= 181 && paid_out >= 179, "paid out {paid_out}");
    assert!(w.balance(&w.vault(id)) <= 2);
}

#[test]
fn the_highest_rate_at_the_longest_term_still_has_a_price() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 5555);
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    let miner = w.miner.clone();
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    let q = w.quote(id, TOTAL).unwrap();
    assert_eq!(q.remaining_epochs, VESTING);
    assert!(q.price.u128() > 490 * GNK && q.price.u128() < 500 * GNK);
    // Long after the term the slot is priced for one epoch, never for zero or a negative one.
    for _ in 0..VESTING - 1 {
        w.next_epoch();
    }
    assert_eq!(w.quote(id, TOTAL).unwrap().remaining_epochs, 1);
}

// ───────────── 8. Points of the third-party review closed in v4.1 ─────────────

#[test]
fn a_late_reward_does_not_make_the_rest_of_the_slot_cheap() {
    // Another reward in the vault of an open slot speeds up the coins on sale. Their price
    // follows: the miner no longer gives away a discount for a wait that does not happen, and
    // the buyer never pays more than the real schedule is worth.
    for (rate, late, most_lost_ppm) in [(1105, 1000, 10_000), (1105, 9000, 10_000), (5524, 1000, 50_000), (5524, 9000, 50_000)] {
        let mut w = World::new();
        let id = w.open_slot();
        let (miner, vault) = (w.miner.clone(), w.vault(id));
        w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: rate }, 0).unwrap();
        w.add_vesting(&vault, late * GNK);
        for _ in 0..VESTING {
            let view = w.slot(id);
            let (price, exact) = (view.full_price.u128(), w.exact_value(id));
            assert!(price <= exact + 1, "overpriced: {price} for {exact}");
            assert!((exact - price.min(exact)) * 1_000_000 <= exact * most_lost_ppm, "rate {rate}, late {late}: {price} for {exact}");
            w.check_term(id);
            w.next_epoch();
        }
    }
}

#[test]
fn unknown_fields_are_an_error_in_every_message() {
    let ok = r#"{"buy":{"slot_id":1,"shares":1000,"max_price":"1","min_rate_ppm":5,"min_nominal":"7"}}"#;
    assert!(cosmwasm_std::from_json::<ExecuteMsg>(ok).is_ok());
    for bad in [
        r#"{"buy":{"slot_id":1,"shares":1000,"max_price":"1","min_rate":5}}"#,
        r#"{"buy":{"slot_id":1,"shares":1000,"max_price":"1","min_nominals":"7"}}"#,
        r#"{"buy":{"slot_id":1,"shares":1000,"max_price":"1","interface_fee":{"recipient":"a","bps":1,"rate":2}}}"#,
        r#"{"claim":{"slot_id":1,"limit":"5"}}"#,
        r#"{"withdraw_unsold":{"slot_id":1,"max":"5"}}"#,
        r#"{"set_for_sale":{"slot_id":1,"for_sale":true,"rate_ppm":1}}"#,
    ] {
        assert!(cosmwasm_std::from_json::<ExecuteMsg>(bad).is_err(), "accepted {bad}");
    }
    assert!(cosmwasm_std::from_json::<QueryMsg>(r#"{"config":{}}"#).is_ok());
    assert!(cosmwasm_std::from_json::<QueryMsg>(r#"{"quote":{"slot_id":1,"shares":1000}}"#).is_ok());
    assert!(cosmwasm_std::from_json::<QueryMsg>(r#"{"quote":{"slot_id":1,"shares":1000,"fee":1}}"#).is_err());
}

#[test]
fn coins_attached_to_anything_but_a_purchase_are_returned() {
    let mut w = World::new();
    let id = w.open_slot();
    let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
    w.buy_guarded(&buyer, id, 500_000).unwrap();
    w.next_epoch();
    w.mint(&miner, GNK);
    let held = (w.balance(&miner), w.balance(&buyer));
    let own = w.chain.borrow().epoch + 1;
    for msg in [
        ExecuteMsg::CreateSlots { epochs: vec![own], rate_ppm: 0 },
        ExecuteMsg::Activate { slot_id: id },
        ExecuteMsg::SetRate { slot_id: id, rate_ppm: 1 },
        ExecuteMsg::SetForSale { slot_id: id, for_sale: false },
        ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None },
    ] {
        assert_eq!(w.fail(&miner, msg, GNK), ContractError::FundsNotAccepted);
    }
    for msg in [
        ExecuteMsg::SetDelivery { slot_id: id, recipient: None, auto: Some(false) },
        ExecuteMsg::Claim { slot_id: id, amount: None },
        ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None },
    ] {
        assert_eq!(w.fail(&buyer, msg, GNK), ContractError::FundsNotAccepted);
    }
    assert_eq!((w.balance(&miner), w.balance(&buyer)), held);
    assert_eq!(w.balance(&w.market), 0);
}

#[test]
fn a_further_purchase_cannot_redirect_the_share_already_held() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, other) = (w.buyer.clone(), w.other.clone());
    let to = |w: &World, r: Option<&Addr>| match guarded_buy(id, 100_000, &w.quote(id, 100_000).unwrap()) {
        ExecuteMsg::Buy { slot_id, shares, max_price, interface_fee, min_rate_ppm, min_nominal, .. } =>
            ExecuteMsg::Buy { slot_id, shares, max_price, recipient: r.map(|a| a.to_string()), interface_fee, min_rate_ppm, min_nominal },
        _ => unreachable!(),
    };
    // The first purchase names any address; the event states it.
    let msg = to(&w, Some(&buyer));
    let res = w.run(&buyer, msg, 200 * GNK).unwrap();
    assert!(res.events.iter().flat_map(|e| e.attributes.iter()).any(|a| a.key == "recipient" && a.value == buyer.as_str()));
    w.next_epoch();
    // "For a friend" would hand over the coins already accrued too: refused, nothing moves.
    let before = w.balance(&buyer);
    let msg = to(&w, Some(&other));
    assert_eq!(w.fail(&buyer, msg, 200 * GNK), ContractError::RecipientDiffers { saved: buyer.to_string() });
    assert_eq!(w.balance(&buyer), before);
    // The saved address, or none, is accepted; SetDelivery is the way to change it.
    for r in [Some(&buyer), None] {
        let msg = to(&w, r);
        w.exec(&buyer, msg, 200 * GNK).unwrap();
    }
    w.exec(&buyer, ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(other.to_string()), auto: None }, 0).unwrap();
    let msg = to(&w, None);
    w.exec(&buyer, msg, 200 * GNK).unwrap();
    let pos = w.position(&buyer, id).position;
    assert_eq!((pos.shares, pos.recipient), (400_000, other));
}

#[test]
fn a_claim_with_nothing_to_pay_does_not_cancel_the_others() {
    let mut w = World::new();
    let first = w.open_slot();
    let second = w.connect(START_EPOCH + 3, 1000);
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 3, 1000 * GNK);
    let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
    w.exec(&miner, ExecuteMsg::Activate { slot_id: second }, 0).unwrap();
    for id in [first, second] {
        w.buy_guarded(&buyer, id, TOTAL).unwrap();
    }
    w.next_epoch();
    // Someone distributes one of the slots right before the buyer's transaction executes.
    w.distribute(first);
    let before = w.balance(&buyer);
    let msgs = [first, second].map(|slot_id| {
        cosmwasm_std::WasmMsg::Execute {
            contract_addr: w.market.to_string(),
            msg: cosmwasm_std::to_json_binary(&ExecuteMsg::Claim { slot_id, amount: None }).unwrap(),
            funds: vec![],
        }.into()
    });
    w.app.execute_multi(buyer.clone(), msgs.to_vec()).unwrap();
    assert!(w.balance(&buyer) - before >= 5 * GNK);
    // An empty claim creates nothing: no position, no coins.
    let stranger = w.actor("nobody", 0);
    assert_eq!(w.fail(&stranger, ExecuteMsg::Claim { slot_id: first, amount: None }, 0), ContractError::NoPosition);
}

#[test]
fn partial_payouts_add_up_and_never_exceed_what_is_accrued() {
    let mut w = World::new();
    let id = w.open_slot();
    let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
    w.buy_guarded(&buyer, id, 400_000).unwrap();
    for _ in 0..10 {
        w.next_epoch();
    }
    let (owed, own) = (w.position(&buyer, id).claimable.u128(), w.slot(id).miner_claimable.u128());
    let (b0, m0) = (w.balance(&buyer), w.balance(&miner));
    for amount in [0, 1, GNK, u128::MAX, u128::MAX] {
        w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: Some(Uint128::new(amount)) }, 0).unwrap();
        w.check_books(id, &[buyer.clone()]);
    }
    assert_eq!(w.balance(&buyer) - b0, owed);
    assert_eq!(w.position(&buyer, id).position.received.u128(), owed);
    for amount in [1, GNK, u128::MAX] {
        w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: Some(Uint128::new(amount)) }, 0).unwrap();
        w.check_books(id, &[buyer.clone()]);
    }
    assert_eq!(w.balance(&miner) - m0, own);
    assert_eq!(w.fail(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0), ContractError::NothingToPay);
}

#[test]
fn a_frozen_account_on_a_vault_no_longer_locks_the_coins_that_can_be_sent() {
    // The network lets some vesting accounts be handed over with their frozen coins. The
    // market sees them as unlocked while the vault cannot send them.
    let mut w = World::new();
    let id = w.open_slot();
    let (miner, buyer, vault) = (w.miner.clone(), w.buyer.clone(), w.vault(id));
    w.buy_guarded(&buyer, id, 500_000).unwrap();
    let (b0, m0) = (w.balance(&buyer), w.balance(&miner));
    let frozen = 5000 * GNK;
    w.mint(&vault, frozen);
    w.frozen.borrow_mut().insert(vault.to_string(), frozen);
    for _ in 0..18 {
        w.next_epoch();
    }
    // 100 GNK really unlocked; the books promise the buyer all 500 at once.
    let spendable = w.balance(&vault) - frozen;
    assert_eq!(w.position(&buyer, id).claimable.u128(), 500 * GNK);
    assert!(w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).is_err());
    // The miner cannot take the spendable coins ahead of the buyer, whatever the amount.
    for amount in [None, Some(Uint128::new(spendable)), Some(Uint128::one())] {
        assert!(w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount }, 0).is_err());
    }
    assert_eq!(w.balance(&miner), m0);
    // The buyer takes what the vault can send now, and the rest as it unlocks.
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: Some(Uint128::new(spendable)) }, 0).unwrap();
    assert_eq!(w.balance(&buyer) - b0, spendable);
    for _ in 0..80 {
        w.next_epoch();
        let amount = Some(Uint128::new(w.balance(&vault) - frozen));
        w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount }, 0).unwrap();
        w.check_books(id, &[buyer.clone()]);
    }
    // Paid in full well before the slot's own term ran out.
    assert_eq!(w.balance(&buyer) - b0, 500 * GNK);
    // Once everything has thawed the miner collects the rest, the foreign coins included.
    for _ in 0..VESTING {
        w.next_epoch();
    }
    w.frozen.borrow_mut().clear();
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&miner) - m0, 500 * GNK + frozen);
}

#[test]
fn events_name_the_slot_and_the_failed_amount() {
    let mut w = World::new();
    let id = w.open_slot();
    let (miner, buyer, keeper, blocked) = (w.miner.clone(), w.buyer.clone(), w.keeper.clone(), w.blocked.clone());
    w.buy_guarded(&buyer, id, 500_000).unwrap();
    w.exec(&buyer, ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(blocked.to_string()), auto: None }, 0).unwrap();
    w.next_epoch();
    let owed = w.position(&buyer, id).claimable.to_string();
    let res = w.run(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None }, 0).unwrap();
    let failed = res.events.iter().find(|e| e.attributes.iter().any(|a| a.value == "delivery_failed")).unwrap();
    assert!(failed.attributes.iter().any(|a| a.key == "amount" && a.value == owed));
    let named = |res: &cw_multi_test::AppResponse| res.events.iter().flat_map(|e| e.attributes.iter()).any(|a| a.key == "slot_id" && a.value == id.to_string());
    for (who, msg) in [
        (&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: 7 }),
        (&miner, ExecuteMsg::SetForSale { slot_id: id, for_sale: false }),
        (&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }),
        (&buyer, ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(buyer.to_string()), auto: Some(true) }),
        (&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }),
    ] {
        assert!(named(&w.run(who, msg, 0).unwrap()));
    }
}
