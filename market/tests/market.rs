//! End-to-end market tests on cw-multi-test. The simulated chain lives in `common`.

mod common;

use anyhow::Result as AnyResult;
use common::*;
use cosmwasm_std::{coins, Uint128};
use cw_multi_test::Executor;
use gnk_slot_market::contract::MIN_BUY_SHARES;
use gnk_slot_market::error::ContractError;
use gnk_slot_market::msg::{ExecuteMsg, InterfaceFee, PositionResponse, QueryMsg, QuoteResponse};

// ───────────────────────── miner and opening a slot ─────────────────────────

#[test]
fn only_future_epochs_and_one_slot_per_epoch() {
    let mut w = World::new();
    let miner = w.miner.clone();
    let err = w.fail(&miner, ExecuteMsg::CreateSlots { epochs: vec![START_EPOCH], rate_ppm: 1000 }, 0);
    assert_eq!(err, ContractError::EpochNotFuture { epoch: START_EPOCH });
    w.connect(START_EPOCH + 1, 1000);
    let err = w.fail(&miner, ExecuteMsg::CreateSlots { epochs: vec![START_EPOCH + 1], rate_ppm: 1000 }, 0);
    assert_eq!(err, ContractError::SlotExists { epoch: START_EPOCH + 1 });
    let err = w.fail(&miner, ExecuteMsg::CreateSlots { epochs: vec![START_EPOCH + 2], rate_ppm: 5556 }, 0);
    assert_eq!(err, ContractError::RateTooHigh { rate_ppm: 5556, max_ppm: 5555 });
    let epochs: Vec<u64> = (0..41).map(|i| START_EPOCH + 10 + i).collect();
    assert_eq!(w.fail(&miner, ExecuteMsg::CreateSlots { epochs, rate_ppm: 1000 }, 0), ContractError::BadEpochList);
}

#[test]
fn slots_are_created_only_as_far_ahead_as_the_network_assigns_recipients() {
    let mut w = World::new();
    let miner = w.miner.clone();
    let err = w.fail(&miner, ExecuteMsg::CreateSlots { epochs: vec![START_EPOCH + 41], rate_ppm: 1000 }, 0);
    assert_eq!(err, ContractError::EpochTooFar { epoch: START_EPOCH + 41, last: START_EPOCH + 40 });
    w.exec(&miner, ExecuteMsg::CreateSlots { epochs: vec![START_EPOCH + 40], rate_ppm: 1000 }, 0).unwrap();
}

#[test]
fn quote_is_refused_for_a_slot_that_is_not_on_sale() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1000);
    let quote = |w: &World, shares: u32| -> Result<QuoteResponse, String> {
        w.app
            .wrap()
            .query_wasm_smart(&w.market, &QueryMsg::Quote { slot_id: id, shares, interface_fee: None })
            .map_err(|e| e.to_string())
    };
    // Not opened yet: no price, not a price of zero.
    assert!(quote(&w, 250_000).unwrap_err().contains("slot is not open for sale"));
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    assert_eq!(quote(&w, 250_000).unwrap().price.u128(), 227_375_000_000);
    assert!(quote(&w, 0).unwrap_err().contains("not enough unsold shares"));
    w.buy(&buyer, id, 900_000, 1000 * GNK).unwrap();
    assert!(quote(&w, 100_001).unwrap_err().contains("not enough unsold shares"));
    // Taken off sale by the miner.
    w.exec(&miner, ExecuteMsg::SetForSale { slot_id: id, for_sale: false }, 0).unwrap();
    assert!(quote(&w, 100_000).unwrap_err().contains("slot is not open for sale"));
}

#[test]
fn quote_refuses_what_buy_would_refuse_as_too_small() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1000);
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    let quote = |w: &World, shares: u32| -> Result<QuoteResponse, String> {
        w.app
            .wrap()
            .query_wasm_smart(&w.market, &QueryMsg::Quote { slot_id: id, shares, interface_fee: None })
            .map_err(|e| e.to_string())
    };
    // Below 0.1% of the slot and not the whole remainder: no price, exactly as in Buy.
    assert!(quote(&w, 500).unwrap_err().contains("purchase is below the minimum of 1000 shares"));
    assert!(quote(&w, 999).unwrap_err().contains("purchase is below the minimum of 1000 shares"));
    assert!(quote(&w, 1_000).is_ok());
    assert_eq!(w.buy(&buyer, id, 500, 1000 * GNK).unwrap_err().downcast::<ContractError>().unwrap(),
        ContractError::PurchaseTooSmall { min_shares: 1_000 });
    // A remainder smaller than the minimum can be quoted and bought, but only whole.
    w.buy(&buyer, id, 999_600, 1000 * GNK).unwrap();
    assert!(quote(&w, 399).unwrap_err().contains("purchase is below the minimum of 1000 shares"));
    let last = quote(&w, 400).unwrap();
    let before = w.balance(&buyer);
    w.buy(&buyer, id, 400, last.total.u128()).unwrap();
    assert_eq!(before - w.balance(&buyer), last.total.u128());
    assert_eq!(w.slot(id).slot.sold_shares, 1_000_000);
}

#[test]
fn vault_address_is_known_in_advance_and_routing_is_checked() {
    let mut w = World::new();
    let predicted: String = w
        .app
        .wrap()
        .query_wasm_smart(&w.market, &QueryMsg::VaultAddress { miner: w.miner.to_string(), epoch: START_EPOCH + 1 })
        .unwrap();
    let id = w.connect(START_EPOCH + 1, 1000);
    assert_eq!(w.slot(id).slot.vault.to_string(), predicted);
    let routed = |w: &World| -> bool { w.app.wrap().query_wasm_smart(&w.market, &QueryMsg::Routed { slot_id: id }).unwrap() };
    assert!(routed(&w));
    // The network accepts an all-uppercase bech32 address and pays it just the same.
    let key = (w.miner.to_string(), START_EPOCH + 1);
    w.chain.borrow_mut().recipients.insert(key.clone(), predicted.to_uppercase());
    assert!(routed(&w));
    w.chain.borrow_mut().recipients.insert(key, w.buyer.to_string());
    assert!(!routed(&w));
    w.chain.borrow_mut().recipients.clear();
    assert!(!routed(&w));
}

#[test]
fn slot_opens_only_after_the_reward_arrives() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1000);
    let (buyer, miner) = (w.buyer.clone(), w.miner.clone());
    w.next_epoch();
    w.next_epoch();
    assert_eq!(w.fail(&miner, ExecuteMsg::Activate { slot_id: id }, 0), ContractError::NothingLocked);
    let err = w.buy(&buyer, id, 1_000_000, 1000 * GNK).unwrap_err().downcast::<ContractError>().unwrap();
    assert_eq!(err, ContractError::NotForSale);
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    assert_eq!(w.fail(&miner, ExecuteMsg::Activate { slot_id: id }, 0), ContractError::AlreadyActive);
    let slot = w.slot(id);
    assert_eq!(slot.locked.u128(), 1000 * GNK);
    assert_eq!(slot.remaining_epochs, VESTING);
    // 1000 GNK, 180 epochs, 0.1% per epoch → 909.5 GNK
    assert_eq!(slot.full_price.u128(), 909_500_000_000);
}

// ───────────────────────── buying ─────────────────────────

#[test]
fn buy_pays_the_miner_at_once_and_takes_the_market_fee_on_top() {
    let mut w = World::with_launch_fee();
    let id = w.open_slot();
    let buyer = w.buyer.clone();
    let quote: QuoteResponse = w
        .app
        .wrap()
        .query_wasm_smart(&w.market, &QueryMsg::Quote { slot_id: id, shares: 250_000, interface_fee: None })
        .unwrap();
    assert_eq!(quote.price.u128(), 227_375_000_000);
    // 0.1% of 227.375 GNK is above the 0.1 GNK minimum.
    assert_eq!(quote.fee.u128(), 227_375_000);
    assert_eq!(quote.total.u128(), 227_602_375_000);
    // The buyer sent more than needed: the excess is returned.
    w.buy(&buyer, id, 250_000, 300 * GNK).unwrap();
    assert_eq!(w.balance(&w.miner), 227_375_000_000);
    assert_eq!(w.balance(&w.fee_wallet), 227_375_000);
    assert_eq!(w.balance(&buyer), 10_000 * GNK - 227_602_375_000);
    assert_eq!(w.balance(&w.market), 0);
    let slot = w.slot(id).slot;
    assert_eq!((slot.sold_shares, slot.holders, slot.proceeds.u128()), (250_000, 1, 227_375_000_000));
    assert_eq!(w.position(&buyer, id).position.paid.u128(), 227_602_375_000);
}

#[test]
fn small_purchase_pays_the_minimum_market_fee_and_max_price_covers_it() {
    let mut w = World::with_launch_fee();
    let id = w.open_slot();
    let buyer = w.buyer.clone();
    // The protocol minimum applies to this small purchase.
    let quote: QuoteResponse =
        w.app.wrap().query_wasm_smart(&w.market, &QueryMsg::Quote { slot_id: id, shares: 10_000, interface_fee: None }).unwrap();
    assert_eq!((quote.price.u128(), quote.fee.u128(), quote.total.u128()), (9_095_000_000, GNK / 10, 9_195_000_000));
    // A buyer who agreed only to the price without the fee loses nothing: the trade is rejected.
    let err = w.buy(&buyer, id, 10_000, 9_095_000_000).unwrap_err().downcast::<ContractError>().unwrap();
    assert_eq!(
        err,
        ContractError::PriceAboveMax { total: Uint128::new(9_195_000_000), max_price: Uint128::new(9_095_000_000) }
    );
    assert_eq!(w.balance(&buyer), 10_000 * GNK);
    w.buy(&buyer, id, 10_000, 9_195_000_000).unwrap();
    assert_eq!(w.balance(&w.miner), 9_095_000_000);
    assert_eq!(w.balance(&w.fee_wallet), GNK / 10);
    assert_eq!(w.balance(&buyer), 10_000 * GNK - 9_195_000_000);
    assert_eq!(w.balance(&w.market), 0);
}

#[test]
fn protocol_fee_cannot_be_changed_at_creation() {
    assert!(World::build(0, 10, GNK / 10).is_ok());
    for (bps, minimum) in [(0, 0), (50, GNK / 10), (10, GNK)] {
        let err = World::build(0, bps, minimum).err().unwrap().downcast::<ContractError>().unwrap();
        assert_eq!(err, ContractError::InvalidConfig("protocol fee must be 10 bps with a 100000000 ngonka minimum".into()));
    }
}

#[test]
fn buy_event_carries_everything_the_trade_history_needs() {
    let mut w = World::with_launch_fee();
    let id = w.open_slot();
    let (buyer, market) = (w.buyer.clone(), w.market.clone());
    let msg = ExecuteMsg::Buy { slot_id: id, shares: 250_000, max_price: Uint128::new(300 * GNK), recipient: None, interface_fee: None, min_rate_ppm: None, min_nominal: None };
    let res = w.app.execute_contract(buyer.clone(), market, &msg, &coins(300 * GNK, DENOM)).unwrap();
    let event = res
        .events
        .iter()
        .find(|e| e.ty == "wasm" && e.attributes.iter().any(|a| a.key == "action" && a.value == "buy"))
        .unwrap();
    let get = |key: &str| event.attributes.iter().find(|a| a.key == key).map(|a| a.value.clone()).unwrap();
    assert_eq!(get("slot_id"), id.to_string());
    assert_eq!(get("shares"), "250000");
    assert_eq!(get("price"), "227375000000");
    assert_eq!(get("fee"), "227375000");
    assert_eq!(get("protocol_fee"), "227375000");
    assert_eq!(get("interface_fee"), "0");
    assert_eq!(get("buyer"), buyer.to_string());
    assert_eq!(get("miner"), w.miner.to_string());
    assert_eq!(get("epoch"), (START_EPOCH + 1).to_string());
    assert_eq!(get("nominal"), (250 * GNK).to_string());
    assert_eq!(get("remaining_epochs"), VESTING.to_string());
    assert_eq!(get("rate_ppm"), w.slot(id).slot.rate_ppm.to_string());
}

#[test]
fn buy_is_rejected_above_max_price_or_free_shares() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, miner) = (w.buyer.clone(), w.miner.clone());
    let err = |r: AnyResult<()>| r.unwrap_err().downcast::<ContractError>().unwrap();
    // The miner raised the price (lowered the rate) while the buyer was placing the trade.
    w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: 500 }, 0).unwrap();
    assert!(matches!(err(w.buy(&buyer, id, 250_000, 227_375_000_000)), ContractError::PriceAboveMax { .. }));
    assert_eq!(err(w.buy(&buyer, id, 0, 300 * GNK)), ContractError::NotEnoughShares);
    w.buy(&buyer, id, 600_000, 1000 * GNK).unwrap();
    assert_eq!(err(w.buy(&buyer, id, 400_001, 1000 * GNK)), ContractError::NotEnoughShares);
    w.exec(&miner, ExecuteMsg::SetForSale { slot_id: id, for_sale: false }, 0).unwrap();
    assert_eq!(err(w.buy(&buyer, id, 100_000, 1000 * GNK)), ContractError::NotForSale);
    assert_eq!(w.balance(&buyer), 10_000 * GNK - w.balance(&miner) - w.balance(&w.fee_wallet));
}

#[test]
fn only_the_miner_manages_the_slot_and_sold_shares_keep_their_price() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, miner, other) = (w.buyer.clone(), w.miner.clone(), w.other.clone());
    assert_eq!(w.fail(&other, ExecuteMsg::SetRate { slot_id: id, rate_ppm: 2000 }, 0), ContractError::NotMiner);
    assert_eq!(w.fail(&other, ExecuteMsg::SetForSale { slot_id: id, for_sale: false }, 0), ContractError::NotMiner);
    assert_eq!(w.fail(&other, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0), ContractError::NotMiner);
    w.buy(&buyer, id, 250_000, 300 * GNK).unwrap();
    w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: 2000 }, 0).unwrap();
    // The share already bought was paid for at the old rate; the new price applies to the remainder only.
    assert_eq!(w.position(&buyer, id).position.paid.u128(), 227_602_375_000);
    // 250 GNK × (1 − 0,2 % × 181 / 2) = 204,75 GNK
    w.buy(&other, id, 250_000, 300 * GNK).unwrap();
    assert_eq!(w.position(&other, id).position.paid.u128(), 204_954_750_000);
}

// ───────────────────────── unlocks and distribution ─────────────────────────

#[test]
fn distribute_delivers_in_full_and_miner_keeps_the_unsold_part() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, miner, keeper) = (w.buyer.clone(), w.miner.clone(), w.keeper.clone());
    w.buy(&buyer, id, 250_000, 300 * GNK).unwrap();
    let (buyer_before, miner_before) = (w.balance(&buyer), w.balance(&miner));
    w.next_epoch();
    // The epoch unlocked 1000 / 180 = 5.555555555 GNK plus the division remainder of 100 ngonka; a quarter goes to the buyer.
    assert_eq!(w.position(&buyer, id).claimable.u128(), 1_388_888_913);
    w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None }, 0).unwrap();
    // The caller receives no reward.
    assert_eq!(w.balance(&keeper), 0);
    assert_eq!(w.balance(&buyer) - buyer_before, 1_388_888_913);
    assert_eq!(w.position(&buyer, id).claimable.u128(), 0);
    // A second call in the same epoch earns nothing.
    w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None }, 0).unwrap();
    assert_eq!(w.balance(&keeper), 0);
    // The miner collects the unsold three quarters of the unlock.
    assert_eq!(w.slot(id).miner_claimable.u128(), 4_166_666_741);
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&miner) - miner_before, 4_166_666_741);
    assert_eq!(w.fail(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0), ContractError::NothingToPay);
}

#[test]
fn small_amounts_wait_for_the_threshold_and_claim_is_free() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, keeper) = (w.buyer.clone(), w.keeper.clone());
    w.buy(&buyer, id, 100_000, 300 * GNK).unwrap();
    let before = w.balance(&buyer);
    w.next_epoch();
    // 0.555 GNK is below the 1 GNK threshold: distribution skips it, coins keep accruing for the buyer.
    w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None }, 0).unwrap();
    assert_eq!((w.balance(&keeper), w.balance(&buyer)), (0, before));
    assert_eq!(w.position(&buyer, id).claimable.u128(), 555_555_565);
    // The buyer collects it themselves — nothing withheld.
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&buyer) - before, 555_555_565);
    // Nothing left to collect: accepted, pays nothing.
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&buyer) - before, 555_555_565);
    assert_eq!(w.fail(&keeper, ExecuteMsg::Claim { slot_id: id, amount: None }, 0), ContractError::NoPosition);
}

#[test]
fn delivery_can_be_turned_off_and_redirected() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, other, keeper) = (w.buyer.clone(), w.other.clone(), w.keeper.clone());
    w.buy(&buyer, id, 500_000, 500 * GNK).unwrap();
    let msg = ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(other.to_string()), auto: Some(false) };
    w.exec(&buyer, msg, 0).unwrap();
    let before = w.balance(&other);
    w.next_epoch();
    w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None }, 0).unwrap();
    assert_eq!((w.balance(&keeper), w.balance(&other)), (0, before));
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&other) - before, 2_777_777_827);
}

#[test]
fn distribution_never_rewards_the_caller_even_for_large_payouts() {
    // A large payout still goes entirely to its owner.
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1000);
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, 108_000 * GNK);
    let (buyer, keeper, miner) = (w.buyer.clone(), w.keeper.clone(), w.miner.clone());
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    w.buy(&buyer, id, 10_000, 2000 * GNK).unwrap();
    // Over 100 epochs the buyer accrued 1% × 108,000 × 100 / 180 = 600 GNK.
    for _ in 0..100 {
        w.next_epoch();
    }
    assert_eq!(w.position(&buyer, id).claimable.u128(), 600 * GNK);
    let before = w.balance(&buyer);
    w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None }, 0).unwrap();
    assert_eq!(w.balance(&keeper), 0);
    assert_eq!(w.balance(&buyer) - before, 600 * GNK);

    // Reward 0: the caller gets nothing, the buyer gets everything.
    let mut w = World::with_keeper(0);
    let id = w.open_slot();
    let (buyer, keeper) = (w.buyer.clone(), w.keeper.clone());
    w.buy(&buyer, id, 250_000, 300 * GNK).unwrap();
    let before = w.balance(&buyer);
    w.next_epoch();
    w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None }, 0).unwrap();
    assert_eq!((w.balance(&keeper), w.balance(&buyer) - before), (0, 1_388_888_913));
}

#[test]
fn whole_vesting_reaches_its_owners_and_the_vault_ends_empty() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, miner, keeper) = (w.buyer.clone(), w.miner.clone(), w.keeper.clone());
    w.buy(&buyer, id, 400_000, 500 * GNK).unwrap();
    let (buyer_before, miner_before) = (w.balance(&buyer), w.balance(&miner));
    for _ in 0..VESTING {
        w.next_epoch();
        w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None }, 0).unwrap();
    }
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).ok();
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    let slot = w.slot(id);
    assert_eq!(slot.locked.u128(), 0);
    let paid_out = (w.balance(&buyer) - buyer_before) + (w.balance(&miner) - miner_before) + w.balance(&keeper);
    let dust = w.balance(&slot.slot.vault);
    assert_eq!(paid_out + dust, 1000 * GNK);
    // Only rounding dust is left in the vault.
    assert!(dust < 1000, "dust {dust}");
    // The buyer received their full 40%, apart from rounding dust.
    let got = w.balance(&buyer) - buyer_before;
    assert!(got <= 400 * GNK && got >= 400 * GNK - 1000, "buyer got {got}");
}

#[test]
fn vault_obeys_only_the_market() {
    let mut w = World::new();
    let id = w.open_slot();
    w.next_epoch();
    let vault = w.slot(id).slot.vault;
    let steal = gnk_slot_vault::ExecuteMsg::Pay {
        denom: DENOM.into(),
        payouts: vec![gnk_slot_vault::Payout { to: w.other.to_string(), amount: Uint128::new(GNK) }],
    };
    assert!(w.app.execute_contract(w.other.clone(), vault.clone(), &steal, &[]).is_err());
    assert_eq!(w.balance(&vault), 5_555_555_655);
}

// ───────────────────────── security ─────────────────────────

#[test]
fn slot_cannot_be_opened_before_its_epoch_ends() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 5, 1000);
    let (vault, miner) = (w.slot(id).slot.vault, w.miner.clone());
    // Someone routed foreign vesting into the vault in advance.
    w.add_vesting(&vault, 1000);
    assert_eq!(
        w.fail(&miner, ExecuteMsg::Activate { slot_id: id }, 0),
        ContractError::EpochNotEnded { epoch: START_EPOCH + 5 }
    );
}

#[test]
fn outsider_cannot_open_a_slot_on_dust_and_spoil_the_real_reward_sale() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1000);
    let (vault, attacker, miner, buyer) =
        (w.slot(id).slot.vault, w.other.clone(), w.miner.clone(), w.buyer.clone());
    w.next_epoch();
    w.next_epoch();
    const DUST: u128 = 18_000;
    w.add_vesting(&vault, DUST);
    assert_eq!(w.fail(&attacker, ExecuteMsg::Activate { slot_id: id }, 0), ContractError::NotMiner);
    assert_eq!(w.slot(id).slot.activated_epoch, None);
    let err = w.buy(&attacker, id, 1_000_000, GNK).unwrap_err().downcast::<ContractError>().unwrap();
    assert_eq!(err, ContractError::NotForSale);
    // After the attacker is rejected, the real reward is still sold through this slot.
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    assert_eq!(w.slot(id).locked.u128(), DUST + 1000 * GNK);
    w.buy(&buyer, id, 1_000_000, 1000 * GNK).unwrap();
    assert_eq!(w.slot(id).slot.sold_shares, 1_000_000);
}

#[test]
fn slot_opened_by_miner_on_dust_does_not_give_away_the_real_reward() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1000);
    let (vault, attacker, miner) = (w.slot(id).slot.vault, w.other.clone(), w.miner.clone());
    w.next_epoch();
    w.next_epoch();
    // The epoch ended and the miner has not received the reward yet. Foreign dust landed in
    // the vault, the miner opened the slot by mistake, and a buyer bought it out for next to nothing.
    const DUST: u128 = 18_000;
    w.add_vesting(&vault, DUST);
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    w.buy(&attacker, id, 1_000_000, GNK).unwrap();
    assert!(w.balance(&miner) <= DUST);
    // The miner's real reward arrives.
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    let slot = w.slot(id);
    assert_eq!((slot.locked.u128(), slot.slot.extra.u128()), (DUST, 1000 * GNK));
    let (attacker_before, miner_before) = (w.balance(&attacker), w.balance(&miner));
    for _ in 0..VESTING {
        w.next_epoch();
    }
    w.exec(&attacker, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    // The attacker got only the dust they bought; the whole reward is the miner's.
    assert!(w.balance(&attacker) - attacker_before <= DUST);
    assert_eq!(w.balance(&miner) - miner_before, 1000 * GNK);
    assert!(w.balance(&vault) <= DUST);
}

#[test]
fn reward_arriving_after_the_slot_was_opened_stays_with_the_miner() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1000);
    let (vault, miner, buyer) = (w.slot(id).slot.vault, w.miner.clone(), w.buyer.clone());
    w.next_epoch();
    w.next_epoch();
    w.add_vesting(&vault, 18_000);
    w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
    for _ in 0..3 {
        w.next_epoch();
    }
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    // Only what was in the vault when the slot was opened is on sale. The late reward pays
    // it out within the next epoch, and the term says so.
    let slot = w.slot(id);
    assert_eq!(slot.locked.u128(), 18_000 - 300);
    assert_eq!(slot.slot.extra.u128(), 1000 * GNK);
    assert_eq!(slot.remaining_epochs, 1);
    w.check_term(id);
    w.buy(&buyer, id, 1_000_000, 1000 * GNK).unwrap();
    let before = w.balance(&miner);
    for _ in 0..VESTING + 1 {
        w.next_epoch();
    }
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    // The whole late reward comes back to the miner; the buyer holds only the dust bought.
    let got = w.balance(&miner) - before;
    assert!(got >= 1000 * GNK && got <= 1000 * GNK + 18_000, "miner got {got}");
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    assert!(w.position(&buyer, id).position.received.u128() <= 18_000);
}

#[test]
fn coins_sent_to_an_unsold_open_slot_leave_the_sooner_coins_on_sale() {
    let mut w = World::new();
    let id = w.open_slot();
    for _ in 0..100 {
        w.next_epoch();
    }
    let before = w.slot(id);
    assert_eq!(before.remaining_epochs, 80);
    // Free coins cannot be told from an unlock, so they are booked as one: 100 GNK less is
    // on sale, the same amount of real vesting becomes the miner's, and the miner can
    // withdraw the coins. What is left on sale unlocks first, hence the shorter term.
    let vault = before.slot.vault.clone();
    w.mint(&vault, 100 * GNK);
    let after = w.slot(id);
    assert_eq!(after.remaining_epochs, 71);
    assert_eq!(after.slot.end_epoch, before.slot.end_epoch);
    w.check_term(id);
    assert_eq!(after.locked.u128(), before.locked.u128() - 100 * GNK);
    assert_eq!(after.slot.extra.u128(), 100 * GNK);
    assert_eq!(after.miner_claimable.u128(), before.miner_claimable.u128() + 100 * GNK);
    // Dust in vesting does not move the term or the volume on sale either.
    w.add_vesting(&vault, 1000);
    let dusted = w.slot(id);
    assert_eq!((dusted.remaining_epochs, dusted.locked), (71, after.locked));
}

#[test]
fn reward_arriving_into_an_open_slot_does_not_change_what_is_on_sale() {
    let mut w = World::new();
    let id = w.open_slot();
    // Nobody touches the slot for 100 epochs, then another 1000 GNK lands in its vault.
    for _ in 0..100 {
        w.next_epoch();
    }
    let vault = w.slot(id).slot.vault.clone();
    w.add_vesting(&vault, 1000 * GNK);
    let slot = w.slot(id);
    assert_eq!(slot.locked.u128(), 444_444_444_400);
    assert_eq!(slot.slot.extra.u128(), 1000 * GNK);
    // 5.56 GNK of the base and 5.56 GNK of the late reward unlock per epoch: 40 epochs, not 80.
    assert_eq!(slot.remaining_epochs, 40);
    // A transaction that stores the sync in between gives the same answer.
    let mut w = World::new();
    let id = w.open_slot();
    let miner = w.miner.clone();
    for _ in 0..100 {
        w.next_epoch();
    }
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    let vault = w.slot(id).slot.vault.clone();
    w.add_vesting(&vault, 1000 * GNK);
    assert_eq!(w.slot(id).remaining_epochs, 40);
    // Quote and Buy use that same base and term.
    let buyer = w.buyer.clone();
    let quote: QuoteResponse =
        w.app.wrap().query_wasm_smart(&w.market, &QueryMsg::Quote { slot_id: id, shares: 1_000_000, interface_fee: None }).unwrap();
    assert_eq!((quote.remaining_epochs, quote.nominal.u128()), (40, 444_444_444_400));
    let before = w.balance(&miner);
    w.buy(&buyer, id, 1_000_000, quote.total.u128()).unwrap();
    assert_eq!(w.balance(&miner) - before, quote.price.u128());
    // Unlocks pay the base first, so the buyer holds every coin well before the term ends.
    for _ in 0..41 {
        w.next_epoch();
    }
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    let got = w.position(&buyer, id).position.received.u128();
    assert!(got <= 444_444_444_400 && got >= 444_444_444_400 - 1000, "buyer got {got}");
}

#[test]
fn late_vesting_goes_to_the_miner_and_never_delays_buyers() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, miner) = (w.buyer.clone(), w.miner.clone());
    w.buy(&buyer, id, 500_000, 500 * GNK).unwrap();
    let (buyer_before, miner_before) = (w.balance(&buyer), w.balance(&miner));
    // The miner (or anyone) routed another 9000 GNK into the same vault.
    let vault = w.slot(id).slot.vault;
    w.add_vesting(&vault, 9000 * GNK);
    let slot = w.slot(id);
    assert_eq!((slot.locked.u128(), slot.slot.extra.u128()), (1000 * GNK, 9000 * GNK));
    w.next_epoch();
    // The buyer gets no less than they would have without the top-up (2.77 GNK).
    assert!(w.position(&buyer, id).claimable.u128() >= 2_777_777_777);
    for _ in 0..VESTING {
        w.next_epoch();
    }
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    // The buyer gets exactly the 500 GNK bought; the top-up and the unsold half go to the miner.
    let got = w.balance(&buyer) - buyer_before;
    assert!(got <= 500 * GNK && got >= 500 * GNK - 1000, "buyer got {got}");
    let miner_got = w.balance(&miner) - miner_before;
    assert!(miner_got <= 9500 * GNK && miner_got >= 9500 * GNK - 1000, "miner got {miner_got}");
    assert_eq!(got + miner_got + w.balance(&vault), 10_000 * GNK);
}

#[test]
fn one_unpayable_recipient_does_not_block_delivery_to_the_others() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, other, blocked) = (w.buyer.clone(), w.other.clone(), w.blocked.clone());
    w.buy(&buyer, id, 250_000, 300 * GNK).unwrap();
    w.buy(&other, id, 250_000, 300 * GNK).unwrap();
    // The second buyer set an address the network does not transfer coins to.
    let msg = ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(blocked.to_string()), auto: None };
    w.exec(&other, msg, 0).unwrap();
    let buyer_before = w.balance(&buyer);
    w.next_epoch();
    w.distribute(id);
    // The first one was paid in full; the caller receives no reward.
    assert_eq!(w.balance(&buyer) - buyer_before, 1_388_888_913);
    assert_eq!(w.balance(&w.keeper), 0);
    // The second buyer's coins remain theirs in full.
    let stuck = w.position(&other, id);
    assert_eq!((stuck.claimable.u128(), stuck.position.received.u128()), (1_388_888_913, 0));
    assert!(w.exec(&other, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).is_err());
    // Automatic delivery to that address is now off: the next distribution skips it
    // and the caller pays no gas for a transfer known to fail.
    assert!(!stuck.position.auto);
    w.next_epoch();
    w.distribute(id);
    assert_eq!(w.position(&other, id).claimable.u128(), 1_388_888_913 + 1_388_888_888);
    assert_eq!(w.balance(&w.keeper), 0);
    // The buyer sets a working address and switches delivery back on themselves.
    let msg = ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(other.to_string()), auto: Some(true) };
    w.exec(&other, msg, 0).unwrap();
    let before = w.balance(&other);
    w.distribute(id);
    assert_eq!(w.balance(&other) - before, 2_777_777_801);
    assert!(w.position(&other, id).position.auto);
}

#[test]
fn miner_cannot_buy_from_own_slot() {
    let mut w = World::new();
    let id = w.open_slot();
    let miner = w.miner.clone();
    w.mint(&miner, 2000 * GNK);
    let err = w.buy(&miner, id, 250_000, 300 * GNK).unwrap_err().downcast::<ContractError>().unwrap();
    assert_eq!(err, ContractError::OwnSlot);
    // No trade and no market fee.
    assert_eq!((w.slot(id).slot.sold_shares, w.balance(&w.fee_wallet), w.balance(&miner)), (0, 0, 2000 * GNK));
}

#[test]
fn miner_who_does_not_sell_gets_the_whole_reward_to_his_wallet_without_fees() {
    let mut w = World::new();
    let id = w.connect(START_EPOCH + 1, 1000);
    w.next_epoch();
    w.next_epoch();
    w.claim_reward(START_EPOCH + 1, 1000 * GNK);
    let (miner, buyer) = (w.miner.clone(), w.buyer.clone());
    // The miner changed their mind and never opened the slot: it cannot be bought.
    assert!(w.buy(&buyer, id, 250_000, 300 * GNK).is_err());
    w.next_epoch();
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    assert_eq!(w.balance(&miner), 5_555_555_655);
    // An outsider cannot withdraw for the miner, and distribution withholds nothing.
    assert_eq!(w.fail(&buyer, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0), ContractError::NotMiner);
    for _ in 0..VESTING {
        w.next_epoch();
    }
    w.distribute(id);
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    let vault = w.slot(id).slot.vault;
    assert_eq!((w.balance(&miner), w.balance(&vault), w.balance(&w.keeper)), (1000 * GNK, 0, 0));
}

#[test]
fn delivery_address_cannot_be_the_market_or_the_vault() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, market, vault) = (w.buyer.clone(), w.market.clone(), w.slot(id).slot.vault);
    for bad in [market, vault] {
        let msg = ExecuteMsg::Buy {
            slot_id: id,
            shares: 250_000,
            max_price: Uint128::new(300 * GNK),
            recipient: Some(bad.to_string()),
            interface_fee: None,
            min_rate_ppm: None,
            min_nominal: None,
        };
        assert_eq!(w.fail(&buyer, msg, 300 * GNK), ContractError::BadRecipient);
    }
    w.buy(&buyer, id, 250_000, 300 * GNK).unwrap();
    let bad = w.market.to_string();
    let msg = ExecuteMsg::SetDelivery { slot_id: id, recipient: Some(bad), auto: None };
    assert_eq!(w.fail(&buyer, msg, 0), ContractError::BadRecipient);
}

#[test]
fn dust_purchases_are_rejected_unless_they_take_the_whole_remainder() {
    let mut w = World::new();
    let id = w.open_slot();
    let buyer = w.buyer.clone();
    let err = w.buy(&buyer, id, MIN_BUY_SHARES - 1, GNK).unwrap_err().downcast::<ContractError>().unwrap();
    assert_eq!(err, ContractError::PurchaseTooSmall { min_shares: MIN_BUY_SHARES });
    w.buy(&buyer, id, MIN_BUY_SHARES, 2 * GNK).unwrap();
    w.buy(&buyer, id, 1_000_000 - MIN_BUY_SHARES - 500, 1000 * GNK).unwrap();
    // A remainder below the minimum can only be bought whole.
    let err = w.buy(&buyer, id, 499, GNK).unwrap_err().downcast::<ContractError>().unwrap();
    assert_eq!(err, ContractError::PurchaseTooSmall { min_shares: MIN_BUY_SHARES });
    w.buy(&buyer, id, 500, GNK).unwrap();
    assert_eq!(w.slot(id).slot.sold_shares, 1_000_000);
}

#[test]
fn buyer_never_pays_for_vesting_that_arrived_after_the_first_sale() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, other) = (w.buyer.clone(), w.other.clone());
    w.buy(&buyer, id, 250_000, 300 * GNK).unwrap();
    let vault = w.slot(id).slot.vault;
    w.add_vesting(&vault, 9000 * GNK);
    // The volume is the same 1000 GNK as at the first sale. With ten times as much unlocking it
    // is paid out in 18 epochs instead of 180, and the price follows that wait.
    let quote: QuoteResponse =
        w.app.wrap().query_wasm_smart(&w.market, &QueryMsg::Quote { slot_id: id, shares: 250_000, interface_fee: None }).unwrap();
    assert_eq!((quote.locked.u128(), quote.price.u128()), (1000 * GNK, 247_625_000_000));
    w.buy(&other, id, 250_000, 300 * GNK).unwrap();
    assert_eq!(w.position(&other, id).position.paid.u128(), 247_872_625_000);
}

#[test]
fn nonzero_distribution_reward_is_rejected_at_creation() {
    let err = World::build(1, 0, 0).err().unwrap().downcast::<ContractError>().unwrap();
    assert_eq!(err, ContractError::InvalidConfig("distribution rewards are disabled".into()));
}

#[test]
fn interface_fee_is_optional_and_cannot_redirect_the_protocol_part() {
    let mut w = World::new();
    let id = w.open_slot();
    let buyer = w.buyer.clone();
    let chosen = InterfaceFee { recipient: w.other.to_string(), bps: 40 };
    let quote: QuoteResponse = w.app.wrap().query_wasm_smart(&w.market,
        &QueryMsg::Quote { slot_id: id, shares: 250_000, interface_fee: Some(chosen.clone()) }).unwrap();
    assert_eq!(quote.protocol_fee.u128(), 227_375_000);
    assert_eq!(quote.interface_fee.u128(), 909_500_000);
    assert_eq!(quote.fee.u128(), 1_136_875_000);
    assert_eq!(quote.total.u128(), 228_511_875_000);
    let before = w.balance(&w.other);
    let msg = ExecuteMsg::Buy { slot_id: id, shares: 250_000, max_price: quote.total, recipient: None, interface_fee: Some(chosen), min_rate_ppm: None, min_nominal: None };
    w.exec(&buyer, msg, quote.total.u128() + GNK).unwrap();
    assert_eq!(w.balance(&w.fee_wallet), 227_375_000);
    assert_eq!(w.balance(&w.other) - before, 909_500_000);
    assert_eq!(w.balance(&w.market), 0);
    assert_eq!(w.balance(&buyer), 10_000 * GNK - quote.total.u128());
}

#[test]
fn vest_swap_same_recipient_and_small_purchase_minimum_add_both_parts() {
    let mut w = World::new();
    let id = w.open_slot();
    let chosen = InterfaceFee { recipient: w.fee_wallet.to_string(), bps: 40 };
    let quote: QuoteResponse = w.app.wrap().query_wasm_smart(&w.market,
        &QueryMsg::Quote { slot_id: id, shares: 10_000, interface_fee: Some(chosen.clone()) }).unwrap();
    assert_eq!((quote.protocol_fee.u128(), quote.interface_fee.u128(), quote.total.u128()),
        (100_000_000, 36_380_000, 9_231_380_000));
    let buyer = w.buyer.clone();
    let msg = ExecuteMsg::Buy { slot_id: id, shares: 10_000, max_price: quote.total, recipient: None, interface_fee: Some(chosen), min_rate_ppm: None, min_nominal: None };
    w.exec(&buyer, msg, quote.total.u128()).unwrap();
    assert_eq!(w.balance(&w.fee_wallet), 136_380_000);
}

#[test]
fn interface_rate_cap_and_recipient_are_identical_for_quote_and_buy() {
    let mut w = World::new();
    let id = w.open_slot();
    let buyer = w.buyer.clone();
    for chosen in [
        InterfaceFee { recipient: w.other.to_string(), bps: 291 },
        InterfaceFee { recipient: w.market.to_string(), bps: 40 },
        InterfaceFee { recipient: w.slot(id).slot.vault.to_string(), bps: 40 },
        InterfaceFee { recipient: "invalid".into(), bps: 40 },
    ] {
        let q: Result<QuoteResponse, _> = w.app.wrap().query_wasm_smart(&w.market,
            &QueryMsg::Quote { slot_id: id, shares: 250_000, interface_fee: Some(chosen.clone()) });
        assert!(q.is_err());
        let msg = ExecuteMsg::Buy { slot_id: id, shares: 250_000, max_price: Uint128::new(300 * GNK), recipient: None, interface_fee: Some(chosen), min_rate_ppm: None, min_nominal: None };
        assert!(w.exec(&buyer, msg, 300 * GNK).is_err());
        assert_eq!(w.slot(id).slot.sold_shares, 0);
        assert_eq!(w.balance(&buyer), 10_000 * GNK);
    }
    let q: QuoteResponse = w.app.wrap().query_wasm_smart(&w.market,
        &QueryMsg::Quote { slot_id: id, shares: 250_000,
            interface_fee: Some(InterfaceFee { recipient: w.other.to_string(), bps: 290 }) }).unwrap();
    assert_eq!(q.fee.u128(), 6_821_250_000);
    let msg = ExecuteMsg::Buy { slot_id: id, shares: 250_000, max_price: q.total,
        recipient: None, interface_fee: Some(InterfaceFee { recipient: w.other.to_string(), bps: 290 }),
        min_rate_ppm: None, min_nominal: None };
    w.exec(&buyer, msg, q.total.u128()).unwrap();
}

#[test]
fn interface_fee_is_protected_by_max_price_and_failed_payment_rolls_back() {
    let mut w = World::new();
    let id = w.open_slot();
    let buyer = w.buyer.clone();
    let chosen = InterfaceFee { recipient: w.blocked.to_string(), bps: 40 };
    let mut msg = ExecuteMsg::Buy { slot_id: id, shares: 250_000, max_price: Uint128::new(227_602_375_000), recipient: None, interface_fee: Some(chosen), min_rate_ppm: None, min_nominal: None };
    assert!(matches!(w.fail(&buyer, msg.clone(), 300 * GNK), ContractError::PriceAboveMax { .. }));
    if let ExecuteMsg::Buy { ref mut max_price, .. } = msg { *max_price = Uint128::new(300 * GNK); }
    assert!(w.exec(&buyer, msg, 300 * GNK).is_err());
    assert_eq!(w.slot(id).slot.sold_shares, 0);
    assert_eq!(w.balance(&w.fee_wallet), 0);
    assert_eq!(w.balance(&w.miner), 0);
    assert_eq!(w.balance(&buyer), 10_000 * GNK);
}

// ───────────────────────── buyer limits: rate and nominal ─────────────────────────

fn quote(w: &World, slot_id: u64, shares: u32) -> QuoteResponse {
    w.app.wrap().query_wasm_smart(&w.market, &QueryMsg::Quote { slot_id, shares, interface_fee: None }).unwrap()
}

fn guarded(slot_id: u64, shares: u32, q: &QuoteResponse) -> ExecuteMsg {
    ExecuteMsg::Buy {
        slot_id, shares, max_price: q.total, recipient: None, interface_fee: None,
        min_rate_ppm: Some(q.rate_ppm), min_nominal: Some(q.nominal),
    }
}

/// The slot has a first sale, the buyer has a quote, and the miner then sends 91 GNK to the
/// vault, withdraws his part and drops the rate to zero: the total still fits `max_price`.
fn squeezed_slot() -> (World, u64, QuoteResponse) {
    let mut w = World::new();
    let id = w.open_slot();
    let (miner, other) = (w.miner.clone(), w.other.clone());
    w.buy(&other, id, MIN_BUY_SHARES, 10 * GNK).unwrap();
    let q = quote(&w, id, 250_000);
    assert_eq!((q.nominal.u128(), q.rate_ppm, q.total.u128()), (250 * GNK, 1000, 227_602_375_000));
    let vault = w.slot(id).slot.vault;
    w.mint(&vault, 91 * GNK);
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0).unwrap();
    w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: 0 }, 0).unwrap();
    (w, id, q)
}

#[test]
fn config_announces_the_buyer_limits() {
    let w = World::new();
    let cfg: gnk_slot_market::state::Config = w.app.wrap().query_wasm_smart(&w.market, &QueryMsg::Config {}).unwrap();
    assert!(cfg.buy_guards);
    assert!(cfg.fixed_term);
}

#[test]
fn purchase_with_limits_settles_exactly_as_quoted() {
    let mut w = World::new();
    let id = w.open_slot();
    let buyer = w.buyer.clone();
    let q = quote(&w, id, 250_000);
    w.exec(&buyer, guarded(id, 250_000, &q), q.total.u128()).unwrap();
    assert_eq!(w.balance(&buyer), 10_000 * GNK - q.total.u128());
    assert_eq!(w.position(&buyer, id).position.shares, 250_000);
    assert_eq!(w.slot(id).locked.u128(), 1000 * GNK);
}

#[test]
fn coins_sent_to_the_vault_and_a_lowered_rate_are_stopped_by_the_buyer_limits() {
    let (mut w, id, q) = squeezed_slot();
    let buyer = w.buyer.clone();
    // The same shares now stand for 227.25 GNK instead of 250 and carry no discount.
    assert_eq!(w.slot(id).locked.u128(), 909 * GNK);
    assert_eq!(
        w.fail(&buyer, guarded(id, 250_000, &q), q.total.u128()),
        ContractError::RateBelowMin { rate_ppm: 0, min_rate_ppm: 1000 }
    );
    // Each limit stops the trade on its own.
    let only_nominal = ExecuteMsg::Buy {
        slot_id: id, shares: 250_000, max_price: q.total, recipient: None, interface_fee: None,
        min_rate_ppm: None, min_nominal: Some(q.nominal),
    };
    assert_eq!(
        w.fail(&buyer, only_nominal, q.total.u128()),
        ContractError::NominalBelowMin { nominal: Uint128::new(227_250_000_000), min_nominal: Uint128::new(250 * GNK) }
    );
    assert_eq!(w.balance(&buyer), 10_000 * GNK);
    assert!(w.app.wrap().query_wasm_smart::<Vec<PositionResponse>>(
        &w.market, &QueryMsg::Positions { holder: buyer.to_string(), start_after: None, limit: None }).unwrap().is_empty());
}

#[test]
fn max_price_alone_does_not_pin_the_trade() {
    // Why interfaces must send the limits: without them the squeezed purchase settles.
    let (mut w, id, q) = squeezed_slot();
    let buyer = w.buyer.clone();
    w.buy(&buyer, id, 250_000, q.total.u128()).unwrap();
    let paid = 10_000 * GNK - w.balance(&buyer);
    assert_eq!(paid, 227_477_250_000);
    // 227.48 GNK paid for 227.25 GNK of vesting: the quoted 250 GNK never arrive.
    assert!(paid > 227_250_000_000 && paid <= q.total.u128());
}

#[test]
fn coins_sent_to_the_vault_never_take_anything_from_existing_buyers() {
    let (mut w, id, _) = squeezed_slot();
    let other = w.other.clone();
    let before = w.balance(&other);
    for _ in 0..=VESTING {
        w.next_epoch();
    }
    w.exec(&other, ExecuteMsg::Claim { slot_id: id, amount: None }, 0).unwrap();
    // 0.1% of the 1000 GNK that were in the vault at the purchase.
    let got = w.balance(&other) - before;
    assert!(got <= GNK && got >= GNK - 1000, "buyer got {got}");
}

#[test]
fn an_epoch_change_or_a_network_penalty_after_the_quote_is_rejected_by_min_nominal() {
    let mut w = World::new();
    let id = w.open_slot();
    let buyer = w.buyer.clone();
    let q = quote(&w, id, 250_000);
    w.next_epoch();
    assert!(matches!(
        w.fail(&buyer, guarded(id, 250_000, &q), q.total.u128()),
        ContractError::NominalBelowMin { .. }
    ));
    // A fresh quote goes through.
    let q = quote(&w, id, 250_000);
    w.exec(&buyer, guarded(id, 250_000, &q), q.total.u128()).unwrap();

    // The network cuts the vault's vesting in half between a quote and the purchase.
    let other = w.other.clone();
    let q = quote(&w, id, 250_000);
    let vault = w.slot(id).slot.vault.to_string();
    for part in w.chain.borrow_mut().vesting.get_mut(&vault).unwrap().iter_mut() {
        *part /= 2;
    }
    assert!(matches!(
        w.fail(&other, guarded(id, 250_000, &q), q.total.u128()),
        ContractError::NominalBelowMin { .. }
    ));
}

#[test]
fn a_better_rate_still_settles_and_returns_the_difference() {
    let mut w = World::new();
    let id = w.open_slot();
    let (buyer, miner) = (w.buyer.clone(), w.miner.clone());
    let q = quote(&w, id, 250_000);
    w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: 2000 }, 0).unwrap();
    w.exec(&buyer, guarded(id, 250_000, &q), q.total.u128()).unwrap();
    let better = quote(&w, id, 250_000);
    assert!(better.total < q.total);
    assert_eq!(w.balance(&buyer), 10_000 * GNK - better.total.u128());
}
