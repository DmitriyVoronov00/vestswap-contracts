#[cfg(not(feature = "library"))]
use cosmwasm_std::entry_point;
use cosmwasm_schema::cw_serde;
use cosmwasm_std::{
    from_json, instantiate2_address, to_json_binary, Addr, BankMsg, Binary, Coin, CosmosMsg, Deps,
    DepsMut, Env, MessageInfo, Order, Reply, Response, StdError, StdResult, SubMsg, Uint128,
    Uint256, WasmMsg,
};
use cw_storage_plus::Bound;
use gnk_slot_vault::{ExecuteMsg as VaultExecute, InstantiateMsg as VaultInit, Payout};

use crate::error::ContractError;
use crate::gonka;
use crate::msg::{
    ExecuteMsg, InstantiateMsg, InterfaceFee, PositionResponse, QueryMsg, QuoteResponse, SlotResponse,
};
use crate::pricing::{self, TOTAL_SHARES};
use crate::state::{
    Config, Position, Slot, CONFIG, HOLDER_SLOTS, MINER_SLOTS, NEXT_ID, POSITIONS, SLOTS,
};

/// Hard cap on the market fee rate: 3%.
pub const MAX_FEE_BPS: u16 = 300;
pub const PROTOCOL_FEE_BPS: u16 = 10;
pub const PROTOCOL_FEE_MIN: Uint128 = Uint128::new(100_000_000);
pub const MAX_INTERFACE_FEE_BPS: u16 = MAX_FEE_BPS - PROTOCOL_FEE_BPS;
/// Distribution never pays a reward to the caller.
pub const MAX_KEEPER_BPS: u16 = 0;
/// The network lets a recipient be assigned at most 40 epochs ahead.
pub const MAX_EPOCHS_PER_CALL: usize = 40;
/// Smallest purchase: 0.1% of the slot (less only when it is the whole unsold remainder).
/// A slot can therefore never hold more than ~1000 buyers, so distribution cannot be
/// flooded with thousands of dust positions.
pub const MIN_BUY_SHARES: u32 = 1_000;
/// Reply to a failed delivery to a single recipient in Distribute.
const DELIVERY_REPLY: u64 = 1;
const SCALE: u128 = 1_000_000_000_000_000_000;
const DEFAULT_LIMIT: u32 = 30;
const MAX_LIMIT: u32 = 100;

type Res = Result<Response, ContractError>;

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn instantiate(deps: DepsMut, env: Env, info: MessageInfo, msg: InstantiateMsg) -> Res {
    if !info.funds.is_empty() {
        return Err(ContractError::FundsNotAccepted);
    }
    if msg.denom.is_empty() {
        return Err(ContractError::InvalidConfig("denom is empty".into()));
    }
    if msg.vesting_epochs == 0 || msg.vesting_epochs > 100_000 {
        return Err(ContractError::InvalidConfig("vesting_epochs out of range".into()));
    }
    if msg.keeper_bps != 0 || !msg.keeper_cap.is_zero() {
        return Err(ContractError::InvalidConfig("distribution rewards are disabled".into()));
    }
    if msg.fee_bps != PROTOCOL_FEE_BPS || msg.fee_min != PROTOCOL_FEE_MIN {
        return Err(ContractError::InvalidConfig("protocol fee must be 10 bps with a 100000000 ngonka minimum".into()));
    }
    // A fee sent to the market itself would be stuck in it forever.
    let fee_address = deps.api.addr_validate(&msg.fee_address)?;
    if fee_address == env.contract.address {
        return Err(ContractError::InvalidConfig("fee_address is the market itself".into()));
    }
    // Make sure the vault code exists.
    deps.querier.query_wasm_code_info(msg.vault_code_id)?;
    CONFIG.save(
        deps.storage,
        &Config {
            denom: msg.denom,
            vault_code_id: msg.vault_code_id,
            vesting_epochs: msg.vesting_epochs,
            keeper_bps: msg.keeper_bps,
            keeper_cap: msg.keeper_cap,
            min_payout: msg.min_payout,
            fee_address,
            fee_bps: msg.fee_bps,
            fee_min: msg.fee_min,
            interface_fee_max_bps: MAX_INTERFACE_FEE_BPS,
            buy_guards: true,
            fixed_term: true,
            fixed_recipient: true,
            partial_payouts: true,
        },
    )?;
    NEXT_ID.save(deps.storage, &1)?;
    Ok(Response::new().add_attribute("action", "init"))
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn execute(deps: DepsMut, env: Env, info: MessageInfo, msg: ExecuteMsg) -> Res {
    // The market has no way to return coins, so anything attached to another message would be
    // stuck in it forever.
    if !info.funds.is_empty() && !matches!(msg, ExecuteMsg::Buy { .. }) {
        return Err(ContractError::FundsNotAccepted);
    }
    match msg {
        ExecuteMsg::CreateSlots { epochs, rate_ppm } => create_slots(deps, env, info, epochs, rate_ppm),
        ExecuteMsg::Activate { slot_id } => activate(deps, info, slot_id),
        ExecuteMsg::SetRate { slot_id, rate_ppm } => set_rate(deps, info, slot_id, rate_ppm),
        ExecuteMsg::SetForSale { slot_id, for_sale } => set_for_sale(deps, info, slot_id, for_sale),
        ExecuteMsg::Buy { slot_id, shares, max_price, recipient, interface_fee, min_rate_ppm, min_nominal } => {
            let limits = BuyLimits { max_price, min_rate_ppm, min_nominal };
            buy(deps, env, info, slot_id, shares, limits, recipient, interface_fee)
        }
        ExecuteMsg::SetDelivery { slot_id, recipient, auto } => {
            set_delivery(deps, env, info, slot_id, recipient, auto)
        }
        ExecuteMsg::Claim { slot_id, amount } => claim(deps, info, slot_id, amount),
        ExecuteMsg::WithdrawUnsold { slot_id, amount } => withdraw_unsold(deps, info, slot_id, amount),
        ExecuteMsg::Distribute { slot_id, start_after, limit } => {
            distribute(deps, info, slot_id, start_after, limit)
        }
    }
}

// ───────────────────────── unlock accounting ─────────────────────────

/// Reconciles the slot's books with the chain. A vault receives coins in two ways: vesting
/// (`locked`, still locked) and balance (already unlocked).
///
/// Shares give a right only to the vesting that was in the vault when the slot was opened
/// (`tracked`). Until then every arrival tops up that base. From `Activate` on the base and
/// its term are fixed: anything that arrives later is booked separately (`extra`), belongs
/// to the miner and is never sold. Otherwise a slot could be opened on "dust", bought out
/// for next to nothing and collect the real reward once it arrives — or a second reward
/// could join an open slot and leave it priced for a shorter wait than its coins really have.
///
/// Unlocks are attributed to `tracked` first, so late arrivals can never delay
/// payouts to buyers — only speed them up.
///
/// The chain reports one locked total and one balance per vault, so an unlock cannot be
/// told from plain coins sent to the vault, nor new vesting from none. Every free coin is
/// therefore treated as an unlock of `tracked`. Treating it as a gift to the miner instead
/// would let the miner route another reward into the vault to hide the buyers' unlocks and
/// collect them. The price of this choice: coins sent to an open slot pay out `tracked`
/// early and so shrink what an unsold share stands for (the same amount of real vesting
/// moves to `extra`). Existing buyers only gain from it; a new buyer is protected by
/// `min_nominal` and `min_rate_ppm` in `Buy`.
fn sync(deps: Deps, cfg: &Config, slot: &mut Slot) -> StdResult<()> {
    let balance = deps.querier.query_balance(&slot.vault, &cfg.denom)?.amount;
    let fresh = balance.saturating_sub(slot.undistributed);
    let locked = gonka::total_vesting(&deps.querier, &slot.vault, &cfg.denom)?;
    let known = slot.tracked + slot.extra;
    let now = locked + fresh;
    if now > known {
        let top_up = now - known;
        if slot.activated_epoch.is_none() {
            slot.tracked += top_up;
        } else {
            slot.extra += top_up;
        }
    } else {
        // The network reduced the vesting (for example, a penalty): the miner's part absorbs it first.
        let gap = known - now;
        let from_extra = gap.min(slot.extra);
        slot.extra -= from_extra;
        slot.tracked -= gap - from_extra;
    }
    if !fresh.is_zero() {
        let own = fresh.min(slot.tracked);
        let rest = fresh - own;
        slot.tracked -= own;
        slot.extra -= rest;
        // `own` is split evenly across all 1,000,000 shares; `rest` goes entirely to the miner.
        slot.acc += Uint256::from(own) * Uint256::from(SCALE) / Uint256::from(TOTAL_SHARES);
        slot.miner_pending += rest;
        slot.undistributed += fresh;
    }
    Ok(())
}

fn accrued(acc_now: Uint256, acc_then: Uint256, shares: u32) -> Uint128 {
    let v = (acc_now - acc_then) * Uint256::from(shares) / Uint256::from(SCALE);
    Uint128::try_from(v).unwrap_or(Uint128::MAX)
}

/// Unsold shares belong to the miner.
fn settle_miner(slot: &mut Slot) {
    slot.miner_pending += accrued(slot.acc, slot.miner_acc, TOTAL_SHARES - slot.sold_shares);
    slot.miner_acc = slot.acc;
}

fn settle_position(slot: &Slot, pos: &mut Position) {
    pos.pending += accrued(slot.acc, pos.acc, pos.shares);
    pos.acc = slot.acc;
}

/// Epochs within which the volume on sale unlocks. Call after `sync`.
///
/// On its own the base unlocks by `end_epoch`, in `term` epochs. Vesting that joined the vault
/// later (`extra`) pays the base first, so the base runs out sooner and must not be discounted
/// for the whole term. In every epoch at least `tracked / term` of the base's own schedule and
/// at least `extra / vesting_epochs` of the later one unlock: a later arrival is spread over
/// `vesting_epochs` and lasts beyond the term. The base is therefore paid within
///
///   tracked / (tracked / term + extra / vesting_epochs)
///
/// epochs. Both rates are lower bounds and the result is rounded up, so it still never
/// understates the wait.
fn remaining_epochs(cfg: &Config, slot: &Slot, current_epoch: u64) -> u64 {
    let term = slot.end_epoch.saturating_sub(current_epoch).max(1);
    if slot.extra.is_zero() || slot.tracked.is_zero() {
        return term;
    }
    let base = Uint256::from(slot.tracked) * Uint256::from(cfg.vesting_epochs);
    let pace = base + Uint256::from(slot.extra) * Uint256::from(term);
    let epochs = (base * Uint256::from(term) + pace - Uint256::one()) / pace;
    // Never above `term`, which is a u64.
    Uint128::try_from(epochs).map(|n| n.u128() as u64).unwrap_or(term).clamp(1, term)
}

/// Delivery address: not the market itself (coins would be stuck forever) and not the slot vault.
fn delivery_address(deps: Deps, env: &Env, slot: &Slot, raw: &str) -> Result<Addr, ContractError> {
    let addr = deps.api.addr_validate(raw)?;
    if addr == env.contract.address || addr == slot.vault {
        return Err(ContractError::BadRecipient);
    }
    Ok(addr)
}

fn vault_pay(slot: &Slot, denom: &str, payouts: Vec<Payout>) -> StdResult<CosmosMsg> {
    Ok(WasmMsg::Execute {
        contract_addr: slot.vault.to_string(),
        msg: to_json_binary(&VaultExecute::Pay { denom: denom.to_string(), payouts })?,
        funds: vec![],
    }
    .into())
}

fn check_rate(cfg: &Config, rate_ppm: u32) -> Result<(), ContractError> {
    let max_ppm = pricing::max_rate_ppm(cfg.vesting_epochs);
    if rate_ppm > max_ppm {
        return Err(ContractError::RateTooHigh { rate_ppm, max_ppm });
    }
    Ok(())
}

fn vault_salt(deps: Deps, miner: &Addr, epoch: u64) -> StdResult<Vec<u8>> {
    let mut salt = epoch.to_be_bytes().to_vec();
    salt.extend_from_slice(deps.api.addr_canonicalize(miner.as_str())?.as_slice());
    Ok(salt)
}

fn vault_address(deps: Deps, env: &Env, cfg: &Config, miner: &Addr, epoch: u64) -> StdResult<Addr> {
    let checksum = deps.querier.query_wasm_code_info(cfg.vault_code_id)?.checksum;
    let creator = deps.api.addr_canonicalize(env.contract.address.as_str())?;
    let canonical = instantiate2_address(checksum.as_slice(), &creator, &vault_salt(deps, miner, epoch)?)
        .map_err(|e| cosmwasm_std::StdError::generic_err(e.to_string()))?;
    deps.api.addr_humanize(&canonical)
}

// ───────────────────────── miner ─────────────────────────

fn create_slots(deps: DepsMut, env: Env, info: MessageInfo, epochs: Vec<u64>, rate_ppm: u32) -> Res {
    let cfg = CONFIG.load(deps.storage)?;
    check_rate(&cfg, rate_ppm)?;
    if epochs.is_empty() || epochs.len() > MAX_EPOCHS_PER_CALL {
        return Err(ContractError::BadEpochList);
    }
    let current = gonka::current_epoch(&deps.querier)?;
    let mut next_id = NEXT_ID.load(deps.storage)?;
    let mut msgs: Vec<CosmosMsg> = vec![];
    let mut ids: Vec<String> = vec![];
    for epoch in epochs {
        if epoch <= current {
            return Err(ContractError::EpochNotFuture { epoch });
        }
        // The network does not assign a reward recipient further ahead, so such a slot
        // could never receive its reward.
        let last = current + MAX_EPOCHS_PER_CALL as u64;
        if epoch > last {
            return Err(ContractError::EpochTooFar { epoch, last });
        }
        if MINER_SLOTS.has(deps.storage, (&info.sender, epoch)) {
            return Err(ContractError::SlotExists { epoch });
        }
        let vault = vault_address(deps.as_ref(), &env, &cfg, &info.sender, epoch)?;
        msgs.push(
            WasmMsg::Instantiate2 {
                admin: None,
                code_id: cfg.vault_code_id,
                label: format!("gnk-slot-vault-{next_id}"),
                msg: to_json_binary(&VaultInit {})?,
                funds: vec![],
                salt: Binary::from(vault_salt(deps.as_ref(), &info.sender, epoch)?),
            }
            .into(),
        );
        let slot = Slot {
            id: next_id,
            miner: info.sender.clone(),
            epoch,
            vault,
            rate_ppm,
            for_sale: true,
            activated_epoch: None,
            end_epoch: 0,
            tracked: Uint128::zero(),
            extra: Uint128::zero(),
            sold_shares: 0,
            holders: 0,
            acc: Uint256::zero(),
            undistributed: Uint128::zero(),
            miner_acc: Uint256::zero(),
            miner_pending: Uint128::zero(),
            proceeds: Uint128::zero(),
        };
        SLOTS.save(deps.storage, next_id, &slot)?;
        MINER_SLOTS.save(deps.storage, (&info.sender, epoch), &next_id)?;
        ids.push(next_id.to_string());
        next_id += 1;
    }
    NEXT_ID.save(deps.storage, &next_id)?;
    Ok(Response::new()
        .add_messages(msgs)
        .add_attribute("action", "create_slots")
        .add_attribute("slot_ids", ids.join(",")))
}

fn activate(deps: DepsMut, info: MessageInfo, slot_id: u64) -> Res {
    let cfg = CONFIG.load(deps.storage)?;
    // Otherwise an outsider could drop "dust" into the vault, open the slot before the real
    // reward arrives and deprive the miner of selling that reward through this slot.
    let mut slot = load_own_slot(deps.as_ref(), &info, slot_id)?;
    if slot.activated_epoch.is_some() {
        return Err(ContractError::AlreadyActive);
    }
    // An epoch's reward appears only after the epoch ends: before that the vault
    // can hold nothing but someone else's transfer.
    let current = gonka::current_epoch(&deps.querier)?;
    if current <= slot.epoch {
        return Err(ContractError::EpochNotEnded { epoch: slot.epoch });
    }
    // The sale opens only when the reward is actually in the vault's vesting.
    sync(deps.as_ref(), &cfg, &mut slot)?;
    if slot.tracked.is_zero() {
        return Err(ContractError::NothingLocked);
    }
    // The sellable base and the latest epoch it can last to are fixed here for good. Everything locked now unlocks
    // within `vesting_epochs`, whenever it arrived, so the term can only be overstated.
    slot.activated_epoch = Some(current);
    slot.end_epoch = current + cfg.vesting_epochs;
    SLOTS.save(deps.storage, slot_id, &slot)?;
    Ok(Response::new()
        .add_attribute("action", "activate")
        .add_attribute("slot_id", slot_id.to_string())
        .add_attribute("locked", slot.tracked))
}

fn load_own_slot(deps: Deps, info: &MessageInfo, slot_id: u64) -> Result<Slot, ContractError> {
    let slot = SLOTS.load(deps.storage, slot_id)?;
    if slot.miner != info.sender {
        return Err(ContractError::NotMiner);
    }
    Ok(slot)
}

fn set_rate(deps: DepsMut, info: MessageInfo, slot_id: u64, rate_ppm: u32) -> Res {
    let cfg = CONFIG.load(deps.storage)?;
    check_rate(&cfg, rate_ppm)?;
    let mut slot = load_own_slot(deps.as_ref(), &info, slot_id)?;
    // Sold shares are already paid for and do not depend on the rate: only the remainder is repriced.
    slot.rate_ppm = rate_ppm;
    SLOTS.save(deps.storage, slot_id, &slot)?;
    Ok(Response::new()
        .add_attribute("action", "set_rate")
        .add_attribute("slot_id", slot_id.to_string())
        .add_attribute("rate_ppm", rate_ppm.to_string()))
}

fn set_for_sale(deps: DepsMut, info: MessageInfo, slot_id: u64, for_sale: bool) -> Res {
    let mut slot = load_own_slot(deps.as_ref(), &info, slot_id)?;
    slot.for_sale = for_sale;
    SLOTS.save(deps.storage, slot_id, &slot)?;
    Ok(Response::new()
        .add_attribute("action", "set_for_sale")
        .add_attribute("slot_id", slot_id.to_string())
        .add_attribute("for_sale", for_sale.to_string()))
}

fn withdraw_unsold(deps: DepsMut, info: MessageInfo, slot_id: u64, limit: Option<Uint128>) -> Res {
    let cfg = CONFIG.load(deps.storage)?;
    let mut slot = load_own_slot(deps.as_ref(), &info, slot_id)?;
    sync(deps.as_ref(), &cfg, &mut slot)?;
    settle_miner(&mut slot);
    let amount = limit.unwrap_or(slot.miner_pending).min(slot.miner_pending);
    if amount.is_zero() {
        return Err(ContractError::NothingToPay);
    }
    slot.miner_pending -= amount;
    slot.undistributed -= amount;
    SLOTS.save(deps.storage, slot_id, &slot)?;
    let mut payouts = vec![Payout { to: slot.miner.to_string(), amount }];
    // A vault can hold coins it cannot send yet (a frozen vesting account handed over to it).
    // They are booked like any unlock, so the miner could withdraw the few spendable coins
    // before the buyers. The vault therefore also sends itself everything still owed: if that
    // much is not spendable, the whole withdrawal fails.
    if slot.sold_shares > 0 && !slot.undistributed.is_zero() {
        payouts.push(Payout { to: slot.vault.to_string(), amount: slot.undistributed });
    }
    let pay = vault_pay(&slot, &cfg.denom, payouts)?;
    Ok(Response::new()
        .add_message(pay)
        .add_attribute("action", "withdraw_unsold")
        .add_attribute("slot_id", slot_id.to_string())
        .add_attribute("amount", amount))
}

// ───────────────────────── buyer ─────────────────────────

/// The same validation is used by Quote and Buy. No caller can redirect the protocol fee.
fn purchase_interface_fee(
    deps: Deps, env: &Env, slot: &Slot, price: Uint128, fee: Option<InterfaceFee>,
) -> StdResult<(Option<Addr>, Uint128)> {
    let Some(fee) = fee else { return Ok((None, Uint128::zero())); };
    if fee.bps > MAX_INTERFACE_FEE_BPS {
        return Err(StdError::generic_err("interface fee exceeds 290 bps"));
    }
    let recipient = deps.api.addr_validate(&fee.recipient)?;
    if recipient == env.contract.address || recipient == slot.vault {
        return Err(StdError::generic_err("interface fee recipient cannot be the market or slot vault"));
    }
    Ok((Some(recipient), pricing::fee(price, fee.bps, Uint128::zero())))
}

/// The terms the buyer signed: the trade settles within all of them or not at all.
struct BuyLimits {
    max_price: Uint128,
    min_rate_ppm: Option<u32>,
    min_nominal: Option<Uint128>,
}

fn buy(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    slot_id: u64,
    shares: u32,
    limits: BuyLimits,
    recipient: Option<String>,
    interface_fee: Option<InterfaceFee>,
) -> Res {
    let cfg = CONFIG.load(deps.storage)?;
    let mut slot = SLOTS.load(deps.storage, slot_id)?;
    if slot.activated_epoch.is_none() || !slot.for_sale {
        return Err(ContractError::NotForSale);
    }
    // The unsold part already belongs to the miner, who withdraws its unlocks with
    // WithdrawUnsold at no cost. Buying from oneself gives the miner nothing, but leaves a
    // fake trade on chain and costs the market fee.
    if info.sender == slot.miner {
        return Err(ContractError::OwnSlot);
    }
    let free = TOTAL_SHARES - slot.sold_shares;
    if shares == 0 || shares > free {
        return Err(ContractError::NotEnoughShares);
    }
    if shares < MIN_BUY_SHARES && shares != free {
        return Err(ContractError::PurchaseTooSmall { min_shares: MIN_BUY_SHARES });
    }
    // Unlocks that arrived before the purchase stay with the previous share owners.
    sync(deps.as_ref(), &cfg, &mut slot)?;
    settle_miner(&mut slot);

    // Only vesting that is already in the vault and booked to the slot is sold.
    let locked = slot.tracked;
    if locked.is_zero() {
        return Err(ContractError::NothingLocked);
    }
    let n = remaining_epochs(&cfg, &slot, gonka::current_epoch(&deps.querier)?);
    let price = pricing::price(locked, n, slot.rate_ppm, shares);

    let (interface_recipient, interface_amount) = purchase_interface_fee(deps.as_ref(), &env, &slot, price, interface_fee)?;
    let protocol_amount = pricing::fee(price, cfg.fee_bps, cfg.fee_min);
    let fee_amount = protocol_amount.checked_add(interface_amount).map_err(StdError::overflow)?;
    let total = price.checked_add(fee_amount).map_err(StdError::overflow)?;
    // Nominal of the purchased share at trade time: the trade history shows volume and return from it.
    let nominal = locked.multiply_ratio(shares, TOTAL_SHARES);
    // Buyer protection. The total alone does not pin the trade: coins sent to the vault are
    // booked as unlocks of the sellable base, so the miner could shrink what a share stands
    // for and lower the rate in the same block, keeping the total under `max_price` while
    // the buyer gets fewer locked coins at a worse discount. The rate and the nominal are
    // therefore checked on their own.
    if let Some(min_rate_ppm) = limits.min_rate_ppm {
        if slot.rate_ppm < min_rate_ppm {
            return Err(ContractError::RateBelowMin { rate_ppm: slot.rate_ppm, min_rate_ppm });
        }
    }
    if let Some(min_nominal) = limits.min_nominal {
        if nominal < min_nominal {
            return Err(ContractError::NominalBelowMin { nominal, min_nominal });
        }
    }
    let max_price = limits.max_price;
    if total > max_price {
        return Err(ContractError::PriceAboveMax { total, max_price });
    }
    let sent = match info.funds.as_slice() {
        [c] if c.denom == cfg.denom => c.amount,
        _ => return Err(ContractError::InsufficientFunds { need: total }),
    };
    if sent < total {
        return Err(ContractError::InsufficientFunds { need: total });
    }

    let key = (slot_id, &info.sender);
    let delivery = recipient.map(|r| delivery_address(deps.as_ref(), &env, &slot, &r)).transpose()?;
    let mut pos = match POSITIONS.may_load(deps.storage, key)? {
        Some(mut p) => {
            // The address covers the whole share: a purchase "for a friend" would also hand
            // over everything the buyer already holds here, accrued coins included.
            if delivery.is_some_and(|d| d != p.recipient) {
                return Err(ContractError::RecipientDiffers { saved: p.recipient.to_string() });
            }
            settle_position(&slot, &mut p);
            p
        }
        None => {
            slot.holders += 1;
            HOLDER_SLOTS.save(deps.storage, (&info.sender, slot_id), &true)?;
            Position {
                shares: 0,
                acc: slot.acc,
                pending: Uint128::zero(),
                recipient: delivery.unwrap_or_else(|| info.sender.clone()),
                auto: true,
                paid: Uint128::zero(),
                received: Uint128::zero(),
            }
        }
    };
    pos.shares += shares;
    pos.paid += total;
    slot.sold_shares += shares;
    slot.proceeds += price;
    POSITIONS.save(deps.storage, key, &pos)?;
    SLOTS.save(deps.storage, slot_id, &slot)?;

    let coin = |amount: Uint128| vec![Coin { denom: cfg.denom.clone(), amount }];
    let mut msgs: Vec<CosmosMsg> =
        vec![BankMsg::Send { to_address: slot.miner.to_string(), amount: coin(price) }.into()];
    msgs.push(BankMsg::Send { to_address: cfg.fee_address.to_string(), amount: coin(protocol_amount) }.into());
    if let Some(address) = interface_recipient {
        if !interface_amount.is_zero() {
            msgs.push(BankMsg::Send { to_address: address.to_string(), amount: coin(interface_amount) }.into());
        }
    }
    if sent > total {
        msgs.push(BankMsg::Send { to_address: info.sender.to_string(), amount: coin(sent - total) }.into());
    }
    Ok(Response::new()
        .add_messages(msgs)
        .add_attribute("action", "buy")
        .add_attribute("slot_id", slot_id.to_string())
        .add_attribute("shares", shares.to_string())
        .add_attribute("price", price)
        .add_attribute("fee", fee_amount)
        .add_attribute("protocol_fee", protocol_amount)
        .add_attribute("interface_fee", interface_amount)
        // Everything the trade feed needs is in the event itself: the history can be rebuilt
        // from the chain without this service and without querying past blocks.
        .add_attribute("buyer", info.sender)
        .add_attribute("recipient", pos.recipient)
        .add_attribute("miner", slot.miner)
        .add_attribute("epoch", slot.epoch.to_string())
        .add_attribute("nominal", nominal)
        .add_attribute("remaining_epochs", n.to_string())
        .add_attribute("rate_ppm", slot.rate_ppm.to_string()))
}

fn set_delivery(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    slot_id: u64,
    recipient: Option<String>,
    auto: Option<bool>,
) -> Res {
    let key = (slot_id, &info.sender);
    let mut pos = POSITIONS.may_load(deps.storage, key)?.ok_or(ContractError::NoPosition)?;
    if let Some(r) = recipient {
        let slot = SLOTS.load(deps.storage, slot_id)?;
        pos.recipient = delivery_address(deps.as_ref(), &env, &slot, &r)?;
    }
    if let Some(a) = auto {
        pos.auto = a;
    }
    POSITIONS.save(deps.storage, key, &pos)?;
    Ok(Response::new()
        .add_attribute("action", "set_delivery")
        .add_attribute("slot_id", slot_id.to_string())
        .add_attribute("holder", info.sender)
        .add_attribute("recipient", pos.recipient)
        .add_attribute("auto", pos.auto.to_string()))
}

fn claim(deps: DepsMut, info: MessageInfo, slot_id: u64, limit: Option<Uint128>) -> Res {
    let cfg = CONFIG.load(deps.storage)?;
    let mut slot = SLOTS.load(deps.storage, slot_id)?;
    let key = (slot_id, &info.sender);
    let mut pos = POSITIONS.may_load(deps.storage, key)?.ok_or(ContractError::NoPosition)?;
    sync(deps.as_ref(), &cfg, &mut slot)?;
    settle_position(&slot, &mut pos);
    let amount = limit.unwrap_or(pos.pending).min(pos.pending);
    let res = Response::new()
        .add_attribute("action", "claim")
        .add_attribute("slot_id", slot_id.to_string())
        .add_attribute("holder", info.sender.to_string())
        .add_attribute("amount", amount);
    // Not an error: anyone can call Distribute first, and that must not cancel the buyer's
    // claims from other slots signed in the same transaction.
    if amount.is_zero() {
        return Ok(res);
    }
    pos.pending -= amount;
    pos.received += amount;
    slot.undistributed -= amount;
    POSITIONS.save(deps.storage, key, &pos)?;
    SLOTS.save(deps.storage, slot_id, &slot)?;
    let pay = vault_pay(&slot, &cfg.denom, vec![Payout { to: pos.recipient.to_string(), amount }])?;
    Ok(res.add_message(pay))
}

// ───────────────────────── distribution ─────────────────────────

/// Open to anyone. Delivers accrued amounts in full to buyers who have not switched off
/// automatic delivery. The caller pays network gas and receives no reward.
/// Amounts below `min_payout` are skipped and keep accruing.
///
/// Each delivery is a separate submessage. If a transfer to a recipient is impossible
/// (for example, the address is blocked for transfers on chain), only that delivery is
/// rolled back: the coins stay with the buyer and everyone else is paid.
fn distribute(
    deps: DepsMut,
    _info: MessageInfo,
    slot_id: u64,
    start_after: Option<String>,
    limit: Option<u32>,
) -> Res {
    let cfg = CONFIG.load(deps.storage)?;
    let mut slot = SLOTS.load(deps.storage, slot_id)?;
    sync(deps.as_ref(), &cfg, &mut slot)?;

    let limit = limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT) as usize;
    let start = start_after.map(|a| deps.api.addr_validate(&a)).transpose()?;
    let page: Vec<(Addr, Position)> = POSITIONS
        .prefix(slot_id)
        .range(deps.storage, start.as_ref().map(Bound::exclusive), None, Order::Ascending)
        .take(limit)
        .collect::<StdResult<_>>()?;

    let mut deliveries: Vec<SubMsg> = vec![];
    let mut delivered = Uint128::zero();
    let last = page.last().map(|(a, _)| a.to_string());
    let full_page = page.len() == limit;
    for (holder, mut pos) in page {
        if !pos.auto {
            continue;
        }
        settle_position(&slot, &mut pos);
        let amount = pos.pending;
        if amount.is_zero() || amount < cfg.min_payout {
            POSITIONS.save(deps.storage, (slot_id, &holder), &pos)?;
            continue;
        }
        pos.pending = Uint128::zero();
        pos.received += amount;
        slot.undistributed -= amount;
        delivered += amount;
        let net = amount;
        let payouts = vec![Payout { to: pos.recipient.to_string(), amount }];
        let failed = Delivery { slot_id, holder: holder.clone(), amount, net };
        deliveries.push(
            SubMsg::reply_on_error(vault_pay(&slot, &cfg.denom, payouts)?, DELIVERY_REPLY)
                .with_payload(to_json_binary(&failed)?),
        );
        POSITIONS.save(deps.storage, (slot_id, &holder), &pos)?;
    }
    SLOTS.save(deps.storage, slot_id, &slot)?;

    let mut res = Response::new()
        .add_attribute("action", "distribute")
        .add_attribute("slot_id", slot_id.to_string())
        .add_attribute("delivered", delivered)
        .add_attribute("keeper_reward", "0");
    if full_page {
        if let Some(l) = last {
            res = res.add_attribute("next", l);
        }
    }
    Ok(res.add_submessages(deliveries))
}

/// What to give back to the buyer if their delivery failed.
#[cw_serde]
struct Delivery {
    slot_id: u64,
    holder: Addr,
    amount: Uint128,
    net: Uint128,
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn reply(deps: DepsMut, _env: Env, msg: Reply) -> Res {
    if msg.id != DELIVERY_REPLY {
        return Err(StdError::generic_err("unknown reply").into());
    }
    // The transfer failed and was rolled back entirely (including the caller's reward):
    // the amount goes back to the buyer's accrued balance, to be collected with Claim.
    // Automatic delivery is switched off for this position: otherwise every later Distribute
    // would spend the caller's gas on a transfer known to fail. The buyer switches it back
    // on with SetDelivery after setting a working address.
    let d: Delivery = from_json(&msg.payload)?;
    let mut slot = SLOTS.load(deps.storage, d.slot_id)?;
    let key = (d.slot_id, &d.holder);
    let mut pos = POSITIONS.load(deps.storage, key)?;
    pos.pending += d.amount;
    pos.received -= d.net;
    pos.auto = false;
    slot.undistributed += d.amount;
    POSITIONS.save(deps.storage, key, &pos)?;
    SLOTS.save(deps.storage, d.slot_id, &slot)?;
    Ok(Response::new()
        .add_attribute("action", "delivery_failed")
        .add_attribute("slot_id", d.slot_id.to_string())
        .add_attribute("holder", d.holder)
        // `delivered` of the `distribute` event was counted before the transfer: subtract this.
        .add_attribute("amount", d.amount))
}

// ───────────────────────── queries ─────────────────────────

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn query(deps: Deps, env: Env, msg: QueryMsg) -> StdResult<Binary> {
    let cfg = CONFIG.load(deps.storage)?;
    match msg {
        QueryMsg::Config {} => to_json_binary(&cfg),
        QueryMsg::Slot { slot_id } => {
            let epoch = gonka::current_epoch(&deps.querier)?;
            to_json_binary(&slot_view(deps, &cfg, SLOTS.load(deps.storage, slot_id)?, epoch)?)
        }
        QueryMsg::Slots { start_after, limit } => {
            let epoch = gonka::current_epoch(&deps.querier)?;
            let out = SLOTS
                .range(deps.storage, start_after.map(Bound::exclusive), None, Order::Ascending)
                .take(limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT) as usize)
                .map(|r| slot_view(deps, &cfg, r?.1, epoch))
                .collect::<StdResult<Vec<SlotResponse>>>()?;
            to_json_binary(&out)
        }
        QueryMsg::Positions { holder, start_after, limit } => {
            let holder = deps.api.addr_validate(&holder)?;
            let ids: Vec<u64> = HOLDER_SLOTS
                .prefix(&holder)
                .keys(deps.storage, start_after.map(Bound::exclusive), None, Order::Ascending)
                .take(limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT) as usize)
                .collect::<StdResult<_>>()?;
            let mut out = vec![];
            for slot_id in ids {
                let mut slot = SLOTS.load(deps.storage, slot_id)?;
                let mut position = POSITIONS.load(deps.storage, (slot_id, &holder))?;
                sync(deps, &cfg, &mut slot)?;
                settle_position(&slot, &mut position);
                let claimable = position.pending;
                out.push(PositionResponse { slot_id, position, claimable });
            }
            to_json_binary(&out)
        }
        QueryMsg::Quote { slot_id, shares, interface_fee } => {
            let mut slot = SLOTS.load(deps.storage, slot_id)?;
            // Same checks as Buy: a slot that is not on sale has no price, and a quote of zero
            // must never be mistaken for one.
            if slot.activated_epoch.is_none() || !slot.for_sale {
                return Err(StdError::generic_err(ContractError::NotForSale.to_string()));
            }
            let free = TOTAL_SHARES - slot.sold_shares;
            if shares == 0 || shares > free {
                return Err(StdError::generic_err(ContractError::NotEnoughShares.to_string()));
            }
            if shares < MIN_BUY_SHARES && shares != free {
                let err = ContractError::PurchaseTooSmall { min_shares: MIN_BUY_SHARES };
                return Err(StdError::generic_err(err.to_string()));
            }
            sync(deps, &cfg, &mut slot)?;
            let locked = slot.tracked;
            if locked.is_zero() {
                return Err(StdError::generic_err(ContractError::NothingLocked.to_string()));
            }
            let remaining = remaining_epochs(&cfg, &slot, gonka::current_epoch(&deps.querier)?);
            let price = pricing::price(locked, remaining, slot.rate_ppm, shares);
            let (_, interface_amount) = purchase_interface_fee(deps, &env, &slot, price, interface_fee)?;
            let protocol_fee = pricing::fee(price, cfg.fee_bps, cfg.fee_min);
            let fee = protocol_fee.checked_add(interface_amount).map_err(StdError::overflow)?;
            let total = price.checked_add(fee).map_err(StdError::overflow)?;
            let nominal = locked.multiply_ratio(shares, TOTAL_SHARES);
            to_json_binary(&QuoteResponse {
                price, fee, protocol_fee, interface_fee: interface_amount, total, locked,
                remaining_epochs: remaining, nominal, rate_ppm: slot.rate_ppm,
            })
        }
        QueryMsg::VaultAddress { miner, epoch } => {
            let miner = deps.api.addr_validate(&miner)?;
            to_json_binary(&vault_address(deps, &env, &cfg, &miner, epoch)?.to_string())
        }
        QueryMsg::Routed { slot_id } => {
            let slot = SLOTS.load(deps.storage, slot_id)?;
            let to = gonka::claim_recipient(&deps.querier, &slot.miner, slot.epoch)?;
            // Bech32 is valid in all-uppercase too and the network pays that address just the
            // same, so the comparison ignores case.
            to_json_binary(&to.is_some_and(|r| r.eq_ignore_ascii_case(slot.vault.as_str())))
        }
    }
}

fn slot_view(deps: Deps, cfg: &Config, mut slot: Slot, current_epoch: u64) -> StdResult<SlotResponse> {
    sync(deps, cfg, &mut slot)?;
    settle_miner(&mut slot);
    // The sellable base of the slot; vesting that arrived after it was opened is in `slot.extra`.
    let locked = slot.tracked;
    let remaining = if slot.activated_epoch.is_some() { remaining_epochs(cfg, &slot, current_epoch) } else { cfg.vesting_epochs };
    Ok(SlotResponse {
        current_epoch,
        locked,
        remaining_epochs: remaining,
        undistributed: slot.undistributed,
        miner_claimable: slot.miner_pending,
        full_price: pricing::price(locked, remaining, slot.rate_ppm, TOTAL_SHARES),
        slot,
    })
}

#[cfg(test)]
mod distribution_config_tests {
    use super::*;
    use cosmwasm_std::testing::{mock_dependencies, mock_env, message_info};

    #[test]
    fn nonzero_reward_cap_is_rejected_before_creation() {
        let mut deps = mock_dependencies();
        let env = mock_env();
        let sender = deps.api.addr_make("deployer");
        let msg = InstantiateMsg {
            denom: "ngonka".into(), vault_code_id: 1, vesting_epochs: 180,
            keeper_bps: 0, keeper_cap: Uint128::one(), min_payout: Uint128::new(1_000_000_000),
            fee_address: sender.to_string(), fee_bps: PROTOCOL_FEE_BPS, fee_min: PROTOCOL_FEE_MIN,
        };
        assert_eq!(instantiate(deps.as_mut(), env, message_info(&sender, &[]), msg).unwrap_err(),
            ContractError::InvalidConfig("distribution rewards are disabled".into()));
    }
}
