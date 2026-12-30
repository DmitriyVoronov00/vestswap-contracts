use cosmwasm_schema::cw_serde;
use cosmwasm_std::{Addr, Uint128, Uint256};
use cw_storage_plus::{Item, Map};

/// Parameters are set once when the market is created and never change: the contract has no owner.
#[cw_serde]
pub struct Config {
    pub denom: String,
    pub vault_code_id: u64,
    /// How many epochs the network spreads a reward's vesting over (mainnet: 180).
    pub vesting_epochs: u64,
    /// Retained for query compatibility; always zero. Distribution pays no reward.
    pub keeper_bps: u16,
    /// Retained for query compatibility; always zero.
    pub keeper_cap: Uint128,
    /// Distribute does not deliver amounts below this (they keep accruing).
    pub min_payout: Uint128,
    /// Immutable recipient of the mandatory protocol fee.
    pub fee_address: Addr,
    /// Fixed protocol fee: 10 bps (0.1%) on top of the miner price.
    pub fee_bps: u16,
    /// Fixed protocol minimum: 100,000,000 ngonka (0.1 GNK).
    pub fee_min: Uint128,
    /// Capability marker for clients; optional purchase fee can be at most 290 bps.
    pub interface_fee_max_bps: u16,
    /// Capability marker for clients; always true. `Buy` accepts `min_rate_ppm` and
    /// `min_nominal`, and `Quote` returns the values to pass in them.
    pub buy_guards: bool,
    /// Capability marker for clients; always true. The sellable base and the term of a slot
    /// are fixed by `Activate`: vesting that arrives later is the miner's and is never sold,
    /// so `remaining_epochs` cannot be shorter than the real wait for the coins on sale.
    pub fixed_term: bool,
    /// Capability marker for clients; always true. A further purchase in the same slot cannot
    /// change the buyer's delivery address: `Buy.recipient` must be absent or equal to the
    /// saved one, and only `SetDelivery` changes it.
    pub fixed_recipient: bool,
    /// Capability marker for clients; always true. `Claim` and `WithdrawUnsold` accept an
    /// optional `amount`, the most to pay out now.
    pub partial_payouts: bool,
}

#[cw_serde]
pub struct Slot {
    pub id: u64,
    pub miner: Addr,
    pub epoch: u64,
    pub vault: Addr,
    /// Discount per epoch of waiting, ppm. Applies only to the unsold remainder.
    pub rate_ppm: u32,
    pub for_sale: bool,
    /// Epoch in which the reward was seen in the vault. None — the slot is still waiting for it.
    pub activated_epoch: Option<u64>,
    /// Epoch by which the vesting on sale will be fully unlocked (upper estimate). Set once
    /// by `Activate` and never moved.
    pub end_epoch: u64,
    /// Locked vesting that the slot's shares give a right to (the sellable base).
    pub tracked: Uint128,
    /// Vesting that arrived after the slot was opened. Belongs to the miner and is not sold.
    pub extra: Uint128,
    /// Shares sold, out of 1,000,000.
    pub sold_shares: u32,
    pub holders: u32,
    /// Accrued unlocks per share, × 1e18.
    pub acc: Uint256,
    /// Unlocked and booked, but not yet paid out of the vault.
    pub undistributed: Uint128,
    pub miner_acc: Uint256,
    pub miner_pending: Uint128,
    /// How much the miner has received from buyers.
    pub proceeds: Uint128,
}

#[cw_serde]
pub struct Position {
    pub shares: u32,
    pub acc: Uint256,
    pub pending: Uint128,
    pub recipient: Addr,
    /// Whether delivery through Distribute is allowed (no deductions).
    pub auto: bool,
    pub paid: Uint128,
    pub received: Uint128,
}

pub const CONFIG: Item<Config> = Item::new("config");
pub const NEXT_ID: Item<u64> = Item::new("next_id");
pub const SLOTS: Map<u64, Slot> = Map::new("slots");
/// (miner, epoch) → slot id
pub const MINER_SLOTS: Map<(&Addr, u64), u64> = Map::new("miner_slots");
/// (slot id, buyer) → position
pub const POSITIONS: Map<(u64, &Addr), Position> = Map::new("positions");
/// (buyer, slot id) — index for the portfolio
pub const HOLDER_SLOTS: Map<(&Addr, u64), bool> = Map::new("holder_slots");
