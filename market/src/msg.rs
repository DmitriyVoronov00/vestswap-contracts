use cosmwasm_schema::{cw_serde, QueryResponses};
use cosmwasm_std::Uint128;

#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
use crate::state::{Config, Position, Slot};

#[cw_serde]
pub struct InstantiateMsg {
    pub denom: String,
    pub vault_code_id: u64,
    pub vesting_epochs: u64,
    pub keeper_bps: u16,
    pub keeper_cap: Uint128,
    pub min_payout: Uint128,
    /// Market fee on every purchase: `fee_bps` of the price, but at least `fee_min`.
    /// Charged on top of the price and sent to `fee_address`. The rate is capped in the
    /// contract at 300 bps (3%). To run the market without a fee, set `fee_bps` and `fee_min` to zero.
    pub fee_address: String,
    pub fee_bps: u16,
    pub fee_min: Uint128,
}

#[cw_serde]
pub enum ExecuteMsg {
    /// The miner creates slots (and their vaults) for future epochs, then assigns the
    /// vaults as reward recipients with MsgSetClaimRecipients.
    CreateSlots { epochs: Vec<u64>, rate_ppm: u32 },
    /// Open a slot: its epoch has ended and the reward has arrived in the vault.
    /// Only the slot's miner can sign this, so an outsider cannot open it on "dust".
    Activate { slot_id: u64 },
    /// The miner changes the rate. Applies only to the unsold remainder.
    SetRate { slot_id: u64, rate_ppm: u32 },
    /// The miner removes the remainder from sale or puts it back.
    SetForSale { slot_id: u64, for_sale: bool },
    /// Buy `shares` of a slot (1,000,000 = the whole slot). Payment goes to the miner at once.
    /// At least 1000 shares (0.1%), unless it is the whole unsold remainder.
    /// The market fee from Config is charged on top (a share of the price, with a minimum).
    /// `max_price` is the most the buyer agrees to pay, fee included.
    /// The slot's miner cannot buy from themselves: the unsold part is already theirs (WithdrawUnsold).
    Buy {
        slot_id: u64,
        shares: u32,
        max_price: Uint128,
        recipient: Option<String>,
    },
    /// The buyer changes the delivery address and/or switches off delivery through Distribute.
    SetDelivery { slot_id: u64, recipient: Option<String>, auto: Option<bool> },
    /// The buyer collects everything accrued. No reward to third parties.
    Claim { slot_id: u64 },
    /// The miner withdraws unlocks of the unsold remainder to their wallet. Also works for a
    /// slot they never opened or removed from sale. No fees and no discount.
    WithdrawUnsold { slot_id: u64 },
    /// Send accrued unlocks to the slot's buyers. Anyone can call it; the caller gets a
    /// reward out of the delivered amounts (see Config).
    /// If a transfer to a recipient fails, their automatic delivery is off until SetDelivery.
    Distribute { slot_id: u64, start_after: Option<String>, limit: Option<u32> },
}

#[cw_serde]
#[derive(QueryResponses)]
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
    Quote { slot_id: u64, shares: u32 },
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
pub struct QuoteResponse {
    pub price: Uint128,
    pub fee: Uint128,
    pub total: Uint128,
    pub locked: Uint128,
    pub remaining_epochs: u64,
}
