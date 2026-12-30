use cosmwasm_std::{StdError, Uint128};
use thiserror::Error;

#[derive(Error, Debug, PartialEq)]
pub enum ContractError {
    #[error("{0}")]
    Std(#[from] StdError),
    #[error("invalid config: {0}")]
    InvalidConfig(String),
    #[error("only the miner of this slot can do this")]
    NotMiner,
    #[error("no epochs given or too many (max 40 per call)")]
    BadEpochList,
    #[error("epoch {epoch} has already started; only future epochs can be connected")]
    EpochNotFuture { epoch: u64 },
    #[error("epoch {epoch} is too far ahead; reward recipients can be assigned up to epoch {last}")]
    EpochTooFar { epoch: u64, last: u64 },
    #[error("slot for epoch {epoch} already exists")]
    SlotExists { epoch: u64 },
    #[error("rate {rate_ppm} ppm per epoch is above the maximum {max_ppm}")]
    RateTooHigh { rate_ppm: u32, max_ppm: u32 },
    #[error("the reward has not arrived in the vault yet")]
    NothingLocked,
    #[error("epoch {epoch} has not ended yet; its reward cannot be in the vault")]
    EpochNotEnded { epoch: u64 },
    #[error("purchase is below the minimum of {min_shares} shares (0.1% of the slot) and is not the whole remainder")]
    PurchaseTooSmall { min_shares: u32 },
    #[error("delivery address cannot be the market or the slot vault")]
    BadRecipient,
    #[error("this share is already delivered to {saved}; change the address with SetDelivery")]
    RecipientDiffers { saved: String },
    #[error("only Buy accepts coins")]
    FundsNotAccepted,
    #[error("the miner cannot buy shares of their own slot; unsold unlocks are withdrawn with WithdrawUnsold")]
    OwnSlot,
    #[error("slot is already open")]
    AlreadyActive,
    #[error("slot is not open for sale")]
    NotForSale,
    #[error("not enough unsold shares")]
    NotEnoughShares,
    #[error("price {total} is above max_price {max_price}")]
    PriceAboveMax { total: Uint128, max_price: Uint128 },
    #[error("rate {rate_ppm} ppm is below min_rate_ppm {min_rate_ppm}")]
    RateBelowMin { rate_ppm: u32, min_rate_ppm: u32 },
    #[error("nominal {nominal} is below min_nominal {min_nominal}")]
    NominalBelowMin { nominal: Uint128, min_nominal: Uint128 },
    #[error("send exactly one coin of the market denom, at least {need}")]
    InsufficientFunds { need: Uint128 },
    #[error("no position in this slot")]
    NoPosition,
    #[error("nothing to pay out")]
    NothingToPay,
}
