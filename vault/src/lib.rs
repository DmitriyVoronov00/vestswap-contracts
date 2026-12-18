//! Vault of a single slot (one epoch of one miner).
//!
//! The miner assigns this contract's address as the recipient of the epoch's
//! rewards (MsgSetClaimRecipients). The epoch's vesting unlocks straight onto the
//! vault's balance. The vault decides nothing itself: its only command, `Pay`, is
//! available solely to the market that created it. The vault has no admin and
//! its code cannot be replaced.

use cosmwasm_schema::cw_serde;
#[cfg(not(feature = "library"))]
use cosmwasm_std::entry_point;
use cosmwasm_std::{
    to_json_binary, Addr, BankMsg, Binary, Coin, CosmosMsg, Deps, DepsMut, Env, MessageInfo,
    Response, StdError, StdResult, Uint128,
};
use cw_storage_plus::Item;

#[cw_serde]
pub struct InstantiateMsg {}

#[cw_serde]
pub struct Payout {
    pub to: String,
    pub amount: Uint128,
}

#[cw_serde]
pub enum ExecuteMsg {
    /// Pay coins out of the vault's balance. Only for the owning market.
    Pay { denom: String, payouts: Vec<Payout> },
}

#[cw_serde]
pub enum QueryMsg {
    Owner {},
}

const OWNER: Item<Addr> = Item::new("owner");

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn instantiate(
    deps: DepsMut,
    _env: Env,
    info: MessageInfo,
    _msg: InstantiateMsg,
) -> StdResult<Response> {
    OWNER.save(deps.storage, &info.sender)?;
    Ok(Response::new().add_attribute("action", "vault_init"))
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn execute(deps: DepsMut, _env: Env, info: MessageInfo, msg: ExecuteMsg) -> StdResult<Response> {
    if info.sender != OWNER.load(deps.storage)? {
        return Err(StdError::generic_err("only the market can move funds"));
    }
    match msg {
        ExecuteMsg::Pay { denom, payouts } => {
            let msgs: Vec<CosmosMsg> = payouts
                .into_iter()
                .filter(|p| !p.amount.is_zero())
                .map(|p| {
                    BankMsg::Send {
                        to_address: p.to,
                        amount: vec![Coin { denom: denom.clone(), amount: p.amount }],
                    }
                    .into()
                })
                .collect();
            Ok(Response::new().add_messages(msgs).add_attribute("action", "vault_pay"))
        }
    }
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn query(deps: Deps, _env: Env, msg: QueryMsg) -> StdResult<Binary> {
    match msg {
        QueryMsg::Owner {} => to_json_binary(&OWNER.load(deps.storage)?),
    }
}
