//! End-to-end market tests on cw-multi-test: real contract messages, real vaults
//! (Instantiate2) and a simulated Gonka chain — epochs, vesting and reward
//! recipients answer the same gRPC queries as on the network.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use anyhow::{bail, Result as AnyResult};
use cosmwasm_std::testing::{MockApi, MockStorage};
use cosmwasm_std::{
    coins, Addr, Api, BankMsg, BankQuery, Binary, BlockInfo, CustomMsg, CustomQuery, Empty,
    GrpcQuery, Querier, Storage, Uint128,
};
use cw_multi_test::{
    App, AppBuilder, AppResponse, Bank, BankKeeper, BankSudo, ContractWrapper, CosmosRouter,
    DistributionKeeper, Executor, FailingModule, GovFailingModule, IbcFailingModule, Module,
    StakeKeeper, Stargate, SudoMsg, WasmKeeper,
};
use gnk_slot_market::contract::{execute, instantiate, query, reply, MIN_BUY_SHARES};
use cosmwasm_schema::serde::de::DeserializeOwned;
use gnk_slot_market::error::ContractError;
use gnk_slot_market::msg::{
    ExecuteMsg, InstantiateMsg, InterfaceFee, PositionResponse, QueryMsg, QuoteResponse, SlotResponse,
};
use prost::Message;

const DENOM: &str = "ngonka";
const GNK: u128 = 1_000_000_000;
const VESTING: u64 = 180;
const START_EPOCH: u64 = 100;

// ───────────────────────── simulated Gonka chain ─────────────────────────

#[derive(Default)]
struct Chain {
    epoch: u64,
    /// address → still locked amounts by epoch: entry 0 unlocks at the next epoch change.
    /// Same as x/streamvesting: a new reward is added on top of the existing schedule
    /// and never restarts it.
    vesting: HashMap<String, Vec<u128>>,
    /// (miner, epoch) → reward recipient
    recipients: HashMap<(String, u64), String>,
}

#[derive(Clone, PartialEq, Message)]
struct EpochResponse {
    #[prost(uint64, tag = "1")]
    epoch: u64,
}
#[derive(Clone, PartialEq, Message)]
struct AddressRequest {
    #[prost(string, tag = "1")]
    address: String,
}
#[derive(Clone, PartialEq, Message)]
struct Entry {
    #[prost(uint64, tag = "1")]
    epoch: u64,
    #[prost(string, tag = "2")]
    recipient: String,
}
#[derive(Clone, PartialEq, Message)]
struct EntriesResponse {
    #[prost(message, repeated, tag = "1")]
    entries: Vec<Entry>,
}
#[derive(Clone, PartialEq, Message)]
struct ProtoCoin {
    #[prost(string, tag = "1")]
    denom: String,
    #[prost(string, tag = "2")]
    amount: String,
}
#[derive(Clone, PartialEq, Message)]
struct VestingResponse {
    #[prost(message, repeated, tag = "1")]
    total_amount: Vec<ProtoCoin>,
}

struct Gonka(Rc<RefCell<Chain>>);

impl Chain {
    /// AddVestedRewards: the amount is spread evenly over the next `VESTING` epochs,
    /// the remainder goes to the first one.
    fn add_vesting(&mut self, to: &str, amount: u128) {
        let schedule = self.vesting.entry(to.to_string()).or_default();
        if schedule.len() < VESTING as usize {
            schedule.resize(VESTING as usize, 0);
        }
        let part = amount / VESTING as u128;
        for entry in schedule.iter_mut() {
            *entry += part;
        }
        schedule[0] += amount - part * VESTING as u128;
    }
}

impl Stargate for Gonka {
    fn query_grpc(
        &self,
        _api: &dyn Api,
        _storage: &dyn Storage,
        _querier: &dyn Querier,
        _block: &BlockInfo,
        request: GrpcQuery,
    ) -> AnyResult<Binary> {
        let chain = self.0.borrow();
        let out = match request.path.as_str() {
            "/inference.inference.Query/GetCurrentEpoch" => {
                EpochResponse { epoch: chain.epoch }.encode_to_vec()
            }
            "/inference.inference.Query/ListClaimRecipients" => {
                let who = AddressRequest::decode(request.data.as_slice()).map_err(|e| anyhow::anyhow!("{e}"))?.address;
                let entries = chain
                    .recipients
                    .iter()
                    .filter(|((miner, _), _)| *miner == who)
                    .map(|((_, epoch), recipient)| Entry { epoch: *epoch, recipient: recipient.clone() })
                    .collect();
                EntriesResponse { entries }.encode_to_vec()
            }
            "/inference.streamvesting.Query/TotalVestingAmount" => {
                let who = AddressRequest::decode(request.data.as_slice()).map_err(|e| anyhow::anyhow!("{e}"))?.address;
                let left: u128 = chain.vesting.get(&who).map(|v| v.iter().sum()).unwrap_or(0);
                let total_amount = if left > 0 {
                    vec![ProtoCoin { denom: DENOM.into(), amount: left.to_string() }]
                } else {
                    vec![]
                };
                VestingResponse { total_amount }.encode_to_vec()
            }
            // Contracts on the network are allowed only these three queries.
            other => bail!("query not allowed for contracts: {other}"),
        };
        Ok(Binary::from(out))
    }
}

/// The chain's bank: as on the real network, some addresses (module accounts)
/// cannot receive coins — such a transfer fails.
struct PickyBank {
    inner: BankKeeper,
    blocked: String,
}

impl Bank for PickyBank {}

impl Module for PickyBank {
    type ExecT = BankMsg;
    type QueryT = BankQuery;
    type SudoT = BankSudo;

    fn execute<ExecC, QueryC>(
        &self,
        api: &dyn Api,
        storage: &mut dyn Storage,
        router: &dyn CosmosRouter<ExecC = ExecC, QueryC = QueryC>,
        block: &BlockInfo,
        sender: Addr,
        msg: BankMsg,
    ) -> AnyResult<AppResponse>
    where
        ExecC: CustomMsg + DeserializeOwned + 'static,
        QueryC: CustomQuery + DeserializeOwned + 'static,
    {
        if let BankMsg::Send { to_address, .. } = &msg {
            if *to_address == self.blocked {
                bail!("{to_address} is not allowed to receive funds");
            }
        }
        self.inner.execute(api, storage, router, block, sender, msg)
    }

    fn query(
        &self,
        api: &dyn Api,
        storage: &dyn Storage,
        querier: &dyn Querier,
        block: &BlockInfo,
        request: BankQuery,
    ) -> AnyResult<Binary> {
        self.inner.query(api, storage, querier, block, request)
    }

    fn sudo<ExecC, QueryC>(
        &self,
        api: &dyn Api,
        storage: &mut dyn Storage,
        router: &dyn CosmosRouter<ExecC = ExecC, QueryC = QueryC>,
        block: &BlockInfo,
        msg: BankSudo,
    ) -> AnyResult<AppResponse>
    where
        ExecC: CustomMsg + DeserializeOwned + 'static,
        QueryC: CustomQuery + DeserializeOwned + 'static,
    {
        self.inner.sudo(api, storage, router, block, msg)
    }
}

type TestApp = App<
    PickyBank,
    MockApi,
    MockStorage,
    FailingModule<Empty, Empty, Empty>,
    WasmKeeper<Empty, Empty>,
    StakeKeeper,
    DistributionKeeper,
    IbcFailingModule,
    GovFailingModule,
    Gonka,
>;

struct World {
    app: TestApp,
    chain: Rc<RefCell<Chain>>,
    market: Addr,
    miner: Addr,
    buyer: Addr,
    other: Addr,
    keeper: Addr,
    fee_wallet: Addr,
    /// An address the network does not allow transfers to.
    blocked: Addr,
}

impl World {
    /// Market with no delivery reward and a 1 GNK threshold.
    /// All markets use the mandatory protocol fee.
    fn new() -> Self {
        Self::with_keeper(0)
    }

    fn with_keeper(keeper_bps: u16) -> Self {
        Self::build(keeper_bps, 10, GNK / 10).unwrap()
    }

    /// Market with the mandatory protocol fee: 0.1%, minimum 0.1 GNK.
    fn with_launch_fee() -> Self {
        Self::build(0, 10, GNK / 10).unwrap()
    }

    fn build(keeper_bps: u16, fee_bps: u16, fee_min: u128) -> AnyResult<Self> {
        let chain = Rc::new(RefCell::new(Chain { epoch: START_EPOCH, ..Default::default() }));
        let api = MockApi::default().with_prefix("gonka");
        let [miner, buyer, other, keeper, fee_wallet, deployer, blocked] =
            ["miner", "buyer", "other", "keeper", "fee", "deployer", "blocked"].map(|n| api.addr_make(n));
        let mut app: TestApp = AppBuilder::new()
            .with_api(api)
            .with_bank(PickyBank { inner: BankKeeper::new(), blocked: blocked.to_string() })
            .with_stargate(Gonka(chain.clone()))
            .build(|router, _, storage| {
                for who in [&buyer, &other] {
                    router.bank.inner.init_balance(storage, who, coins(10_000 * GNK, DENOM)).unwrap();
                }
            });
        let vault_code = app.store_code(Box::new(ContractWrapper::new(
            gnk_slot_vault::execute,
            gnk_slot_vault::instantiate,
            gnk_slot_vault::query,
        )));
        let market_code = app.store_code(Box::new(ContractWrapper::new(execute, instantiate, query).with_reply(reply)));
        let market = app
            .instantiate_contract(
                market_code,
                deployer,
                &InstantiateMsg {
                    denom: DENOM.into(),
                    vault_code_id: vault_code,
                    vesting_epochs: VESTING,
                    keeper_bps,
                    keeper_cap: Uint128::zero(),
                    min_payout: Uint128::new(GNK),
                    fee_address: fee_wallet.to_string(),
                    fee_bps,
                    fee_min: Uint128::new(fee_min),
                },
                &[],
                "market",
                None,
            )?;
        Ok(World { app, chain, market, miner, buyer, other, keeper, fee_wallet, blocked })
    }

    fn exec(&mut self, sender: &Addr, msg: ExecuteMsg, funds: u128) -> AnyResult<()> {
        let coins = if funds > 0 { coins(funds, DENOM) } else { vec![] };
        self.app.execute_contract(sender.clone(), self.market.clone(), &msg, &coins).map(|_| ())
    }

    fn fail(&mut self, sender: &Addr, msg: ExecuteMsg, funds: u128) -> ContractError {
        self.exec(sender, msg, funds).unwrap_err().downcast().unwrap()
    }

    fn slot(&self, slot_id: u64) -> SlotResponse {
        self.app.wrap().query_wasm_smart(&self.market, &QueryMsg::Slot { slot_id }).unwrap()
    }

    fn position(&self, holder: &Addr, slot_id: u64) -> PositionResponse {
        let all: Vec<PositionResponse> = self
            .app
            .wrap()
            .query_wasm_smart(
                &self.market,
                &QueryMsg::Positions { holder: holder.to_string(), start_after: None, limit: None },
            )
            .unwrap();
        all.into_iter().find(|p| p.slot_id == slot_id).unwrap()
    }

    fn balance(&self, who: &Addr) -> u128 {
        self.app.wrap().query_balance(who, DENOM).unwrap().amount.u128()
    }

    /// The miner creates a slot for an epoch and assigns its vault as the reward recipient.
    fn connect(&mut self, epoch: u64, rate_ppm: u32) -> u64 {
        let miner = self.miner.clone();
        self.exec(&miner, ExecuteMsg::CreateSlots { epochs: vec![epoch], rate_ppm }, 0).unwrap();
        let slots: Vec<SlotResponse> = self
            .app
            .wrap()
            .query_wasm_smart(&self.market, &QueryMsg::Slots { start_after: None, limit: None })
            .unwrap();
        let slot = slots.into_iter().find(|s| s.slot.epoch == epoch).unwrap().slot;
        self.chain.borrow_mut().recipients.insert((miner.to_string(), epoch), slot.vault.to_string());
        slot.id
    }

    /// MsgClaimRewards: the epoch's reward goes into the assigned recipient's vesting.
    fn claim_reward(&mut self, epoch: u64, amount: u128) {
        let mut chain = self.chain.borrow_mut();
        let to = chain
            .recipients
            .get(&(self.miner.to_string(), epoch))
            .cloned()
            .unwrap_or(self.miner.to_string());
        chain.add_vesting(&to, amount);
    }

    /// New epoch (ProcessEpochUnlocks): the network moves the first entry of every
    /// schedule to the recipient's balance.
    fn next_epoch(&mut self) {
        let mut unlocked = vec![];
        {
            let mut chain = self.chain.borrow_mut();
            chain.epoch += 1;
            for (addr, schedule) in chain.vesting.iter_mut() {
                if schedule.is_empty() {
                    continue;
                }
                let part = schedule.remove(0);
                if part > 0 {
                    unlocked.push((addr.clone(), part));
                }
            }
        }
        for (to_address, part) in unlocked {
            let mint = BankSudo::Mint { to_address, amount: coins(part, DENOM) };
            self.app.sudo(SudoMsg::Bank(mint)).unwrap();
        }
    }

    /// A 1000 GNK slot at 0.1% per epoch, open for sale.
    fn open_slot(&mut self) -> u64 {
        let id = self.connect(START_EPOCH + 1, 1000);
        self.next_epoch();
        self.next_epoch();
        self.claim_reward(START_EPOCH + 1, 1000 * GNK);
        let miner = self.miner.clone();
        self.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
        id
    }

    /// Another `amount` arrives in the address's vesting (someone else's reward routed here).
    fn add_vesting(&mut self, to: &Addr, amount: u128) {
        self.chain.borrow_mut().add_vesting(to.as_str(), amount);
    }

    fn mint(&mut self, to: &Addr, amount: u128) {
        let mint = BankSudo::Mint { to_address: to.to_string(), amount: coins(amount, DENOM) };
        self.app.sudo(SudoMsg::Bank(mint)).unwrap();
    }

    fn distribute(&mut self, slot_id: u64) {
        let keeper = self.keeper.clone();
        self.exec(&keeper, ExecuteMsg::Distribute { slot_id, start_after: None, limit: None }, 0).unwrap();
    }

    fn buy(&mut self, who: &Addr, slot_id: u64, shares: u32, max_price: u128) -> AnyResult<()> {
        let msg = ExecuteMsg::Buy { slot_id, shares, max_price: Uint128::new(max_price), recipient: None, interface_fee: None, min_rate_ppm: None, min_nominal: None };
        self.exec(who, msg, max_price)
    }
}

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
    assert_eq!(w.fail(&other, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0), ContractError::NotMiner);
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
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0).unwrap();
    assert_eq!(w.balance(&miner) - miner_before, 4_166_666_741);
    assert_eq!(w.fail(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0), ContractError::NothingToPay);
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
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id }, 0).unwrap();
    assert_eq!(w.balance(&buyer) - before, 555_555_565);
    assert_eq!(w.fail(&buyer, ExecuteMsg::Claim { slot_id: id }, 0), ContractError::NothingToPay);
    assert_eq!(w.fail(&keeper, ExecuteMsg::Claim { slot_id: id }, 0), ContractError::NoPosition);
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
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id }, 0).unwrap();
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
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id }, 0).ok();
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0).unwrap();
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
    w.exec(&attacker, ExecuteMsg::Claim { slot_id: id }, 0).unwrap();
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0).unwrap();
    // The attacker got only the dust they bought; the whole reward is the miner's.
    assert!(w.balance(&attacker) - attacker_before <= DUST);
    assert_eq!(w.balance(&miner) - miner_before, 1000 * GNK);
    assert!(w.balance(&vault) <= DUST);
}

#[test]
fn reward_arriving_into_an_unsold_open_slot_is_sold_at_the_right_term() {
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
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id }, 0).ok();
    let slot = w.slot(id);
    assert_eq!(slot.slot.extra.u128(), 0);
    assert_eq!(slot.locked.u128(), 1000 * GNK + 18_000 - 300);
    // The term is set almost entirely by the real reward: 179 or 180 epochs.
    assert!(slot.remaining_epochs >= VESTING - 1, "{}", slot.remaining_epochs);
    w.buy(&buyer, id, 1_000_000, 1000 * GNK).unwrap();
    assert!(w.balance(&w.miner) > 900 * GNK);
}

#[test]
fn coins_sent_to_an_unsold_slot_do_not_raise_the_discount() {
    let mut w = World::new();
    let id = w.open_slot();
    for _ in 0..100 {
        w.next_epoch();
    }
    let before = w.slot(id);
    assert_eq!(before.remaining_epochs, 80);
    // A plain coin transfer to the vault is a gift to share owners; the term does not change.
    let vault = before.slot.vault.clone();
    w.mint(&vault, 500 * GNK);
    let after = w.slot(id);
    assert_eq!(after.remaining_epochs, 80);
    assert_eq!(after.locked, before.locked);
    assert_eq!(after.miner_claimable.u128(), before.miner_claimable.u128() + 500 * GNK);
    // Dust in vesting does not move the term either.
    w.add_vesting(&vault, 1000);
    assert_eq!(w.slot(id).remaining_epochs, 80);
}

#[test]
fn reward_arriving_into_a_long_untouched_open_slot_gets_the_right_term() {
    let mut w = World::new();
    let id = w.open_slot();
    // Nobody touches the slot for 100 epochs: its books still show the full 1000 GNK.
    for _ in 0..100 {
        w.next_epoch();
    }
    let vault = w.slot(id).slot.vault.clone();
    w.add_vesting(&vault, 1000 * GNK);
    let slot = w.slot(id);
    // 444.4 GNK with 80 epochs left and 1000 GNK with 180: (80·444.4 + 180·1000) / 1444.4 = 149.2.
    assert_eq!(slot.locked.u128(), 1_444_444_444_400);
    assert_eq!(slot.remaining_epochs, 149);
    // A transaction that stores the sync in between gives the same answer.
    let mut w = World::new();
    let id = w.open_slot();
    let miner = w.miner.clone();
    for _ in 0..100 {
        w.next_epoch();
    }
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0).unwrap();
    let vault = w.slot(id).slot.vault.clone();
    w.add_vesting(&vault, 1000 * GNK);
    assert_eq!(w.slot(id).remaining_epochs, 149);
    // Quote and Buy use that same term.
    let buyer = w.buyer.clone();
    let quote: QuoteResponse =
        w.app.wrap().query_wasm_smart(&w.market, &QueryMsg::Quote { slot_id: id, shares: 1_000_000, interface_fee: None }).unwrap();
    assert_eq!(quote.remaining_epochs, 149);
    let before = w.balance(&miner);
    w.buy(&buyer, id, 1_000_000, quote.total.u128()).unwrap();
    assert_eq!(w.balance(&miner) - before, quote.price.u128());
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
    w.exec(&buyer, ExecuteMsg::Claim { slot_id: id }, 0).unwrap();
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0).unwrap();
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
    assert!(w.exec(&other, ExecuteMsg::Claim { slot_id: id }, 0).is_err());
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
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0).unwrap();
    assert_eq!(w.balance(&miner), 5_555_555_655);
    // An outsider cannot withdraw for the miner, and distribution withholds nothing.
    assert_eq!(w.fail(&buyer, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0), ContractError::NotMiner);
    for _ in 0..VESTING {
        w.next_epoch();
    }
    w.distribute(id);
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0).unwrap();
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
    // Price and volume of the remainder are computed from the same 1000 GNK as at the first sale.
    let quote: QuoteResponse =
        w.app.wrap().query_wasm_smart(&w.market, &QueryMsg::Quote { slot_id: id, shares: 250_000, interface_fee: None }).unwrap();
    assert_eq!((quote.locked.u128(), quote.price.u128()), (1000 * GNK, 227_375_000_000));
    w.buy(&other, id, 250_000, 300 * GNK).unwrap();
    assert_eq!(w.position(&other, id).position.paid.u128(), 227_602_375_000);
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
    w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id }, 0).unwrap();
    w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: 0 }, 0).unwrap();
    (w, id, q)
}

#[test]
fn config_announces_the_buyer_limits() {
    let w = World::new();
    let cfg: gnk_slot_market::state::Config = w.app.wrap().query_wasm_smart(&w.market, &QueryMsg::Config {}).unwrap();
    assert!(cfg.buy_guards);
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
    w.exec(&other, ExecuteMsg::Claim { slot_id: id }, 0).unwrap();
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
