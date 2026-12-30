//! Shared test world: real contract messages, real vaults (Instantiate2) and a simulated
//! Gonka chain — epochs, vesting and reward recipients answer the same gRPC queries as on
//! the network. Used by every integration test file of the market.
#![allow(dead_code)]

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
use gnk_slot_market::contract::{execute, instantiate, query, reply};
use cosmwasm_schema::serde::de::DeserializeOwned;
use gnk_slot_market::error::ContractError;
use gnk_slot_market::msg::{
    ExecuteMsg, InstantiateMsg, PositionResponse, QueryMsg, QuoteResponse, SlotResponse,
};
use prost::Message;

pub const DENOM: &str = "ngonka";
pub const GNK: u128 = 1_000_000_000;
pub const VESTING: u64 = 180;
pub const START_EPOCH: u64 = 100;

// ───────────────────────── simulated Gonka chain ─────────────────────────

#[derive(Default)]
pub struct Chain {
    pub epoch: u64,
    /// address → still locked amounts by epoch: entry 0 unlocks at the next epoch change.
    /// Same as x/streamvesting: a new reward is added on top of the existing schedule
    /// and never restarts it.
    pub vesting: HashMap<String, Vec<u128>>,
    /// (miner, epoch) → reward recipient
    pub recipients: HashMap<(String, u64), String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct EpochResponse {
    #[prost(uint64, tag = "1")]
    epoch: u64,
}
#[derive(Clone, PartialEq, Message)]
pub struct AddressRequest {
    #[prost(string, tag = "1")]
    address: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Entry {
    #[prost(uint64, tag = "1")]
    epoch: u64,
    #[prost(string, tag = "2")]
    recipient: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct EntriesResponse {
    #[prost(message, repeated, tag = "1")]
    entries: Vec<Entry>,
}
#[derive(Clone, PartialEq, Message)]
pub struct ProtoCoin {
    #[prost(string, tag = "1")]
    denom: String,
    #[prost(string, tag = "2")]
    amount: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct VestingResponse {
    #[prost(message, repeated, tag = "1")]
    total_amount: Vec<ProtoCoin>,
}

pub struct Gonka(pub Rc<RefCell<Chain>>);

impl Chain {
    /// AddVestedRewards: the amount is spread evenly over the next `VESTING` epochs,
    /// the remainder goes to the first one.
    pub fn add_vesting(&mut self, to: &str, amount: u128) {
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
pub struct PickyBank {
    pub inner: BankKeeper,
    pub blocked: String,
    /// address → coins on its balance that cannot be sent yet (a vesting account handed over
    /// to it before it thawed).
    pub frozen: Rc<RefCell<HashMap<String, u128>>>,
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
        // As in x/bank: only the spendable part of a balance can be sent, to anyone, the
        // sender itself included.
        if let BankMsg::Send { amount, .. } = &msg {
            let frozen = self.frozen.borrow().get(sender.as_str()).copied().unwrap_or(0);
            if frozen > 0 {
                let raw = self.inner.query(api, storage, &cosmwasm_std::testing::MockQuerier::<Empty>::new(&[]), block, BankQuery::Balance { address: sender.to_string(), denom: DENOM.into() })?;
                let held = cosmwasm_std::from_json::<cosmwasm_std::BalanceResponse>(&raw)?.amount.amount.u128();
                if amount.iter().map(|c| c.amount.u128()).sum::<u128>() > held.saturating_sub(frozen) {
                    bail!("spendable balance is smaller than the amount");
                }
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

pub type TestApp = App<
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

pub struct World {
    pub app: TestApp,
    pub chain: Rc<RefCell<Chain>>,
    pub market: Addr,
    pub miner: Addr,
    pub buyer: Addr,
    pub other: Addr,
    pub keeper: Addr,
    pub fee_wallet: Addr,
    /// An address the network does not allow transfers to.
    pub blocked: Addr,
    pub frozen: Rc<RefCell<HashMap<String, u128>>>,
}

impl World {
    /// Market with no delivery reward and a 1 GNK threshold.
    /// All markets use the mandatory protocol fee.
    pub fn new() -> Self {
        Self::with_keeper(0)
    }

    pub fn with_keeper(keeper_bps: u16) -> Self {
        Self::build(keeper_bps, 10, GNK / 10).unwrap()
    }

    /// Market with the mandatory protocol fee: 0.1%, minimum 0.1 GNK.
    pub fn with_launch_fee() -> Self {
        Self::build(0, 10, GNK / 10).unwrap()
    }

    pub fn build(keeper_bps: u16, fee_bps: u16, fee_min: u128) -> AnyResult<Self> {
        let chain = Rc::new(RefCell::new(Chain { epoch: START_EPOCH, ..Default::default() }));
        let api = MockApi::default().with_prefix("gonka");
        let [miner, buyer, other, keeper, fee_wallet, deployer, blocked] =
            ["miner", "buyer", "other", "keeper", "fee", "deployer", "blocked"].map(|n| api.addr_make(n));
        let frozen = Rc::new(RefCell::new(HashMap::new()));
        let mut app: TestApp = AppBuilder::new()
            .with_api(api)
            .with_bank(PickyBank { inner: BankKeeper::new(), blocked: blocked.to_string(), frozen: frozen.clone() })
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
        Ok(World { app, chain, market, miner, buyer, other, keeper, fee_wallet, blocked, frozen })
    }

    pub fn exec(&mut self, sender: &Addr, msg: ExecuteMsg, funds: u128) -> AnyResult<()> {
        let coins = if funds > 0 { coins(funds, DENOM) } else { vec![] };
        self.app.execute_contract(sender.clone(), self.market.clone(), &msg, &coins).map(|_| ())
    }

    pub fn fail(&mut self, sender: &Addr, msg: ExecuteMsg, funds: u128) -> ContractError {
        self.exec(sender, msg, funds).unwrap_err().downcast().unwrap()
    }

    pub fn slot(&self, slot_id: u64) -> SlotResponse {
        self.app.wrap().query_wasm_smart(&self.market, &QueryMsg::Slot { slot_id }).unwrap()
    }

    pub fn position(&self, holder: &Addr, slot_id: u64) -> PositionResponse {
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

    pub fn balance(&self, who: &Addr) -> u128 {
        self.app.wrap().query_balance(who, DENOM).unwrap().amount.u128()
    }

    /// The miner creates a slot for an epoch and assigns its vault as the reward recipient.
    pub fn connect(&mut self, epoch: u64, rate_ppm: u32) -> u64 {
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
    pub fn claim_reward(&mut self, epoch: u64, amount: u128) {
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
    pub fn next_epoch(&mut self) {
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
    pub fn open_slot(&mut self) -> u64 {
        let id = self.connect(START_EPOCH + 1, 1000);
        self.next_epoch();
        self.next_epoch();
        self.claim_reward(START_EPOCH + 1, 1000 * GNK);
        let miner = self.miner.clone();
        self.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).unwrap();
        id
    }

    /// Another `amount` arrives in the address's vesting (someone else's reward routed here).
    pub fn add_vesting(&mut self, to: &Addr, amount: u128) {
        self.chain.borrow_mut().add_vesting(to.as_str(), amount);
    }

    pub fn mint(&mut self, to: &Addr, amount: u128) {
        let mint = BankSudo::Mint { to_address: to.to_string(), amount: coins(amount, DENOM) };
        self.app.sudo(SudoMsg::Bank(mint)).unwrap();
    }

    pub fn distribute(&mut self, slot_id: u64) {
        let keeper = self.keeper.clone();
        self.exec(&keeper, ExecuteMsg::Distribute { slot_id, start_after: None, limit: None }, 0).unwrap();
    }

    pub fn buy(&mut self, who: &Addr, slot_id: u64, shares: u32, max_price: u128) -> AnyResult<()> {
        let msg = ExecuteMsg::Buy { slot_id, shares, max_price: Uint128::new(max_price), recipient: None, interface_fee: None, min_rate_ppm: None, min_nominal: None };
        self.exec(who, msg, max_price)
    }
}

// ───────────────────────── helpers for adversarial tests ─────────────────────────

/// Shares of a whole slot.
pub const TOTAL: u32 = 1_000_000;

impl World {
    /// A funded wallet that is not one of the named actors.
    pub fn actor(&mut self, name: &str, gnk: u128) -> Addr {
        let addr = self.app.api().addr_make(name);
        if gnk > 0 {
            self.mint(&addr, gnk * GNK);
        }
        addr
    }

    /// Runs a message and returns the events of the whole transaction.
    pub fn run(&mut self, sender: &Addr, msg: ExecuteMsg, funds: u128) -> AnyResult<AppResponse> {
        let coins = if funds > 0 { coins(funds, DENOM) } else { vec![] };
        self.app.execute_contract(sender.clone(), self.market.clone(), &msg, &coins)
    }

    /// A plain bank transfer, the way any wallet can send coins to any address.
    pub fn send(&mut self, from: &Addr, to: &Addr, amount: u128) {
        self.app.send_tokens(from.clone(), to.clone(), &coins(amount, DENOM)).unwrap();
    }

    pub fn quote(&self, slot_id: u64, shares: u32) -> AnyResult<QuoteResponse> {
        let msg = QueryMsg::Quote { slot_id, shares, interface_fee: None };
        Ok(self.app.wrap().query_wasm_smart(&self.market, &msg)?)
    }

    /// The purchase an honest interface sends: every limit taken from a fresh quote.
    pub fn buy_guarded(&mut self, who: &Addr, slot_id: u64, shares: u32) -> AnyResult<QuoteResponse> {
        let q = self.quote(slot_id, shares)?;
        self.exec(who, guarded_buy(slot_id, shares, &q), q.total.u128())?;
        Ok(q)
    }

    pub fn vault(&self, slot_id: u64) -> Addr {
        self.slot(slot_id).slot.vault
    }

    /// What the network still holds locked for an address.
    pub fn locked(&self, addr: &Addr) -> u128 {
        self.chain.borrow().vesting.get(addr.as_str()).map(|v| v.iter().sum()).unwrap_or(0)
    }

    /// The real volume-weighted number of epochs until the address's vesting unlocks,
    /// times 1000: what `remaining_epochs` of a slot tries to estimate.
    pub fn real_term_milli(&self, addr: &Addr) -> u128 {
        let chain = self.chain.borrow();
        let Some(schedule) = chain.vesting.get(addr.as_str()) else { return 0 };
        let total: u128 = schedule.iter().sum();
        if total == 0 {
            return 0;
        }
        let weighted: u128 = schedule.iter().enumerate().map(|(i, part)| part * (i as u128 + 1)).sum();
        weighted * 1000 / total
    }

    /// Epochs until the last locked coin of the address unlocks.
    pub fn real_last_epoch(&self, addr: &Addr) -> u64 {
        let chain = self.chain.borrow();
        chain.vesting.get(addr.as_str()).and_then(|v| v.iter().rposition(|p| *p > 0)).map(|i| i as u64 + 1).unwrap_or(0)
    }

    /// Epochs until the network has unlocked `amount` more coins of the address: the real
    /// wait for the last of that many locked coins, since unlocks pay the slot's base first.
    pub fn real_epochs_to_unlock(&self, addr: &Addr, amount: u128) -> u64 {
        if amount == 0 {
            return 0;
        }
        let chain = self.chain.borrow();
        let mut sum = 0u128;
        for (i, part) in chain.vesting.get(addr.as_str()).into_iter().flatten().enumerate() {
            sum += part;
            if sum >= amount {
                return i as u64 + 1;
            }
        }
        u64::MAX
    }

    /// The promise an open slot makes: the coins on sale unlock within `remaining_epochs`.
    /// Holds whatever anyone does, short of a network penalty.
    pub fn check_term(&self, slot_id: u64) {
        let view = self.slot(slot_id);
        if view.slot.activated_epoch.is_none() {
            return;
        }
        let real = self.real_epochs_to_unlock(&view.slot.vault, view.locked.u128());
        assert!(
            real <= view.remaining_epochs,
            "slot {slot_id}: {} on sale for {} epochs, the network unlocks it in {real}",
            view.locked, view.remaining_epochs
        );
    }

    /// What a full purchase of the coins on sale is really worth at the slot's rate: every
    /// part priced by the epoch in which the network unlocks it, the slot's base paid first.
    pub fn exact_value(&self, slot_id: u64) -> u128 {
        let view = self.slot(slot_id);
        let chain = self.chain.borrow();
        let mut left = view.locked.u128();
        let mut ppm = 0u128;
        for (i, part) in chain.vesting.get(view.slot.vault.as_str()).into_iter().flatten().enumerate() {
            let own = left.min(*part);
            ppm += own * 1_000_000u128.saturating_sub(view.slot.rate_ppm as u128 * (i as u128 + 1));
            left -= own;
        }
        assert_eq!(left, 0);
        ppm / 1_000_000
    }

    /// A network penalty: every locked entry of the address loses `percent` of itself.
    pub fn slash(&mut self, addr: &Addr, percent: u128) {
        if let Some(schedule) = self.chain.borrow_mut().vesting.get_mut(addr.as_str()) {
            for part in schedule.iter_mut() {
                *part -= *part * percent / 100;
            }
        }
    }

    /// Another miner connects an epoch and routes its reward to the new vault.
    pub fn connect_as(&mut self, miner: &Addr, epoch: u64, rate_ppm: u32) -> u64 {
        self.exec(miner, ExecuteMsg::CreateSlots { epochs: vec![epoch], rate_ppm }, 0).unwrap();
        let slot = self.all_slots().into_iter().find(|s| s.slot.epoch == epoch && s.slot.miner == *miner).unwrap().slot;
        self.chain.borrow_mut().recipients.insert((miner.to_string(), epoch), slot.vault.to_string());
        slot.id
    }

    /// MsgClaimRewards of any miner: the reward goes into the recipient assigned for the epoch.
    pub fn reward_as(&mut self, miner: &Addr, epoch: u64, amount: u128) {
        let mut chain = self.chain.borrow_mut();
        let to = chain.recipients.get(&(miner.to_string(), epoch)).cloned().unwrap_or(miner.to_string());
        chain.add_vesting(&to, amount);
    }

    pub fn all_slots(&self) -> Vec<SlotResponse> {
        let mut out: Vec<SlotResponse> = vec![];
        loop {
            let start_after = out.last().map(|s| s.slot.id);
            let page: Vec<SlotResponse> = self
                .app
                .wrap()
                .query_wasm_smart(&self.market, &QueryMsg::Slots { start_after, limit: Some(100) })
                .unwrap();
            if page.is_empty() {
                return out;
            }
            out.extend(page);
        }
    }

    pub fn positions(&self, holder: &Addr) -> Vec<PositionResponse> {
        let msg = QueryMsg::Positions { holder: holder.to_string(), start_after: None, limit: Some(100) };
        self.app.wrap().query_wasm_smart(&self.market, &msg).unwrap()
    }

    /// Books that must hold after every transaction, whatever anyone did:
    /// 1. the vault holds every coin the books promise (`balance >= undistributed`);
    /// 2. promised coins cover what the miner and every listed buyer can collect;
    /// 3. the sellable base plus the miner's late vesting equals what is really locked.
    pub fn check_books(&self, slot_id: u64, holders: &[Addr]) {
        let view = self.slot(slot_id);
        let vault = view.slot.vault.clone();
        let balance = self.balance(&vault);
        assert!(balance >= view.undistributed.u128(), "slot {slot_id}: vault holds {balance}, books promise {}", view.undistributed);
        let mut owed = view.miner_claimable.u128();
        let mut shares = 0u32;
        for holder in holders {
            if let Some(p) = self.positions(holder).into_iter().find(|p| p.slot_id == slot_id) {
                owed += p.claimable.u128();
                shares += p.position.shares;
            }
        }
        assert!(owed <= view.undistributed.u128(), "slot {slot_id}: owed {owed} above booked {}", view.undistributed);
        assert!(shares <= view.slot.sold_shares && view.slot.sold_shares <= TOTAL, "slot {slot_id}: shares");
        assert_eq!(view.locked.u128() + view.slot.extra.u128(), self.locked(&vault), "slot {slot_id}: locked books");
    }
}

/// An attribute of the transaction's `buy` event.
pub fn buy_attr(res: &AppResponse, key: &str) -> u128 {
    res.events
        .iter()
        .filter(|e| e.ty == "wasm" && e.attributes.iter().any(|a| a.key == "action" && a.value == "buy"))
        .flat_map(|e| e.attributes.iter())
        .find(|a| a.key == key)
        .unwrap_or_else(|| panic!("no `{key}` in the buy event"))
        .value
        .parse()
        .unwrap()
}

pub fn guarded_buy(slot_id: u64, shares: u32, q: &QuoteResponse) -> ExecuteMsg {
    ExecuteMsg::Buy {
        slot_id, shares, max_price: q.total, recipient: None, interface_fee: None,
        min_rate_ppm: Some(q.rate_ppm), min_nominal: Some(q.nominal),
    }
}

/// Deterministic generator for randomized scenarios: the same seed replays the same run.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number in `lo..=hi`.
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }

    pub fn chance(&mut self, percent: u64) -> bool {
        self.range(1, 100) <= percent
    }
}
