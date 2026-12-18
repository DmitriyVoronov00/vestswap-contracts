//! Reads Gonka chain state. Uses only the queries allowed to contracts
//! (AcceptedGrpcQueries). No external oracles.

use cosmwasm_std::{Addr, Binary, QuerierWrapper, StdError, StdResult, Uint128};
use prost::Message;

const CURRENT_EPOCH: &str = "/inference.inference.Query/GetCurrentEpoch";
const LIST_CLAIM_RECIPIENTS: &str = "/inference.inference.Query/ListClaimRecipients";
const TOTAL_VESTING: &str = "/inference.streamvesting.Query/TotalVestingAmount";

#[derive(Clone, PartialEq, Message)]
struct Empty {}

#[derive(Clone, PartialEq, Message)]
struct CurrentEpochResponse {
    #[prost(uint64, tag = "1")]
    epoch: u64,
}

#[derive(Clone, PartialEq, Message)]
struct ListClaimRecipientsRequest {
    #[prost(string, tag = "1")]
    participant: String,
}

#[derive(Clone, PartialEq, Message)]
struct ClaimRecipientEntry {
    #[prost(uint64, tag = "1")]
    epoch: u64,
    #[prost(string, tag = "2")]
    recipient: String,
}

#[derive(Clone, PartialEq, Message)]
struct ListClaimRecipientsResponse {
    #[prost(message, repeated, tag = "1")]
    entries: Vec<ClaimRecipientEntry>,
}

#[derive(Clone, PartialEq, Message)]
struct TotalVestingRequest {
    #[prost(string, tag = "1")]
    participant_address: String,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoCoin {
    #[prost(string, tag = "1")]
    denom: String,
    #[prost(string, tag = "2")]
    amount: String,
}

#[derive(Clone, PartialEq, Message)]
struct TotalVestingResponse {
    #[prost(message, repeated, tag = "1")]
    total_amount: Vec<ProtoCoin>,
}

fn grpc<Q: Message, R: Message + Default>(q: &QuerierWrapper, path: &str, req: &Q) -> StdResult<R> {
    let raw = q.query_grpc(path.to_string(), Binary::from(req.encode_to_vec()))?;
    R::decode(raw.as_slice()).map_err(|e| StdError::generic_err(format!("decode {path}: {e}")))
}

pub fn current_epoch(q: &QuerierWrapper) -> StdResult<u64> {
    Ok(grpc::<_, CurrentEpochResponse>(q, CURRENT_EPOCH, &Empty {})?.epoch)
}

/// How many coins are still locked in vesting on an address.
pub fn total_vesting(q: &QuerierWrapper, addr: &Addr, denom: &str) -> StdResult<Uint128> {
    let req = TotalVestingRequest { participant_address: addr.to_string() };
    let res: TotalVestingResponse = grpc(q, TOTAL_VESTING, &req)?;
    for c in res.total_amount {
        if c.denom == denom {
            return c.amount.parse::<u128>().map(Uint128::new).map_err(|_| StdError::generic_err("bad vesting amount"));
        }
    }
    Ok(Uint128::zero())
}

/// Who the miner routed the epoch's reward to (None — to themselves).
pub fn claim_recipient(q: &QuerierWrapper, miner: &Addr, epoch: u64) -> StdResult<Option<String>> {
    let req = ListClaimRecipientsRequest { participant: miner.to_string() };
    let res: ListClaimRecipientsResponse = grpc(q, LIST_CLAIM_RECIPIENTS, &req)?;
    Ok(res.entries.into_iter().find(|e| e.epoch == epoch).map(|e| e.recipient).filter(|r| !r.is_empty()))
}
