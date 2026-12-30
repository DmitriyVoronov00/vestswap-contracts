use cosmwasm_schema::{cw_serde, QueryResponses};
use cosmwasm_std::Uint128;

#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
use crate::state::{Config, Position, Slot};

#[cw_serde]
#[serde(deny_unknown_fields)]
pub struct InstantiateMsg {
    pub denom: String,
    pub vault_code_id: u64,
    pub vesting_epochs: u64,
    /// Must be zero: automatic distribution has no reward.
    pub keeper_bps: u16,
    /// Must be zero; retained for message compatibility.
    pub keeper_cap: Uint128,
    pub min_payout: Uint128,
    /// Immutable protocol fee recipient. The rate must be 10 bps (0.1%) and
    /// the minimum must be 100,000,000 ngonka (0.1 GNK). No admin can change them.
    pub fee_address: String,
    pub fee_bps: u16,
    pub fee_min: Uint128,
}

/// A field the market does not know is an error in every message: a typo in the name of a
/// buyer limit must not silently remove the limit. Only `Buy` accepts coins.
#[cw_serde]
#[serde(deny_unknown_fields)]
pub enum ExecuteMsg {
    /// The miner creates slots (and their vaults) for future epochs, then assigns the
    /// vaults as reward recipients with MsgSetClaimRecipients.
    CreateSlots { epochs: Vec<u64>, rate_ppm: u32 },
    /// Open a slot: its epoch has ended and the reward has arrived in the vault.
    /// Only the slot's miner can sign this, so an outsider cannot open it on "dust".
    /// Opening fixes what is on sale and for how long: the vesting in the vault at this
    /// moment, unlocking within `vesting_epochs`. A reward that arrives later stays the
    /// miner's and is not sold through this slot, so open it after the reward has arrived.
    Activate { slot_id: u64 },
    /// The miner changes the rate. Applies only to the unsold remainder.
    SetRate { slot_id: u64, rate_ppm: u32 },
    /// The miner removes the remainder from sale or puts it back.
    SetForSale { slot_id: u64, for_sale: bool },
    /// Buy `shares` of a slot (1,000,000 = the whole slot). Payment goes to the miner at once.
    /// At least 1000 shares (0.1%), unless it is the whole unsold remainder.
    /// The fixed protocol fee and optional interface fee are charged on top.
    /// The interface chooses its recipient and up to 290 bps (2.9%); total rate <= 3%.
    /// `max_price` is the most the buyer agrees to pay, fee included.
    /// `min_rate_ppm` is the lowest per-epoch discount rate the buyer accepts and
    /// `min_nominal` the fewest locked coins the purchased share must stand for. Together the
    /// three limits pin the trade to what the buyer saw: the miner can change the rate and
    /// anyone can send coins to the vault (which shrinks the sellable base) right before the
    /// purchase executes, and then the purchase is rejected instead of settling on worse terms.
    /// Both are optional; take them from `Quote`.
    /// `recipient` sets the delivery address of a first purchase. The address belongs to the
    /// buyer's whole share in the slot, so a further purchase must omit it or repeat the saved
    /// one; change it with `SetDelivery`.
    /// The slot's miner cannot buy from themselves: the unsold part is already theirs (WithdrawUnsold).
    Buy {
        slot_id: u64,
        shares: u32,
        max_price: Uint128,
        recipient: Option<String>,
        interface_fee: Option<InterfaceFee>,
        min_rate_ppm: Option<u32>,
        min_nominal: Option<Uint128>,
    },
    /// The buyer changes the delivery address and/or switches off delivery through Distribute.
    SetDelivery { slot_id: u64, recipient: Option<String>, auto: Option<bool> },
    /// The buyer collects everything accrued, or at most `amount` of it. No reward to third
    /// parties. With nothing accrued it succeeds and pays nothing, so it never cancels the
    /// other messages of the transaction. `amount` helps when the vault can send only part of
    /// its balance (see "A frozen account" in the README).
    Claim { slot_id: u64, amount: Option<Uint128> },
    /// The miner withdraws unlocks of the unsold remainder to their wallet. Also works for a
    /// slot they never opened or removed from sale. No fees and no discount.
    /// `amount` limits the payout. What is owed to the slot's buyers must stay payable, or the
    /// withdrawal is rejected.
    WithdrawUnsold { slot_id: u64, amount: Option<Uint128> },
    /// Send accrued unlocks in full to the slot's buyers. Anyone can call it;
    /// the caller pays network gas and receives no reward.
    /// If a transfer to a recipient fails, their automatic delivery is off until SetDelivery.
    Distribute { slot_id: u64, start_after: Option<String>, limit: Option<u32> },
}

#[cw_serde]
#[derive(QueryResponses)]
#[serde(deny_unknown_fields)]
pub enum QueryMsg {
    #[returns(Config)]
    Config {},
    #[returns(SlotResponse)]
    Slot { slot_id: u64 },
    #[returns(Vec<SlotResponse>)]
    Slots { start_after: Option<u64>, limit: Option<u32> },
    #[returns(Vec<PositionResponse>)]
    Positions { holder: String, start_after: Option<u64>, limit: Option<u32> },
    #[returns(QuoteResponse)]
    Quote { slot_id: u64, shares: u32, interface_fee: Option<InterfaceFee> },
    /// The vault address the slot (miner, epoch) will get — known in advance.
    #[returns(String)]
    VaultAddress { miner: String, epoch: u64 },
    /// Whether the epoch's reward is routed to the slot vault (ListClaimRecipients).
    #[returns(bool)]
    Routed { slot_id: u64 },
}

#[cw_serde]
pub struct SlotResponse {
    pub slot: Slot,
    pub current_epoch: u64,
    /// Locked vesting that is sold in shares (see `Slot::tracked`).
    pub locked: Uint128,
    /// Epochs within which `locked` unlocks (upper estimate). Shorter than `slot.end_epoch`
    /// suggests when the miner's later vesting (`slot.extra`) speeds the unlocks up.
    pub remaining_epochs: u64,
    /// Unlocked and waiting to be distributed to buyers / the miner.
    pub undistributed: Uint128,
    /// How much the miner can withdraw now (unsold remainder).
    pub miner_claimable: Uint128,
    /// Price of the whole slot at the current rate.
    pub full_price: Uint128,
}

#[cw_serde]
pub struct PositionResponse {
    pub slot_id: u64,
    pub position: Position,
    pub claimable: Uint128,
}

#[cw_serde]
#[serde(deny_unknown_fields)]
pub struct InterfaceFee {
    pub recipient: String,
    pub bps: u16,
}

#[cw_serde]
pub struct QuoteResponse {
    pub price: Uint128,
    /// Sum of both fees, retained for trade history compatibility.
    pub fee: Uint128,
    pub protocol_fee: Uint128,
    pub interface_fee: Uint128,
    pub total: Uint128,
    pub locked: Uint128,
    pub remaining_epochs: u64,
    /// Locked coins the quoted share stands for now: pass it as `Buy.min_nominal`.
    pub nominal: Uint128,
    /// The slot's current rate: pass it as `Buy.min_rate_ppm`.
    pub rate_ppm: u32,
}
