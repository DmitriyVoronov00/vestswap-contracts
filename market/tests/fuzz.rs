//! Randomized runs. Several miners, buyers and strangers act in a random order chosen by a
//! seed; after every transaction the books of every slot are checked (`World::check_books`),
//! and at the end every buyer must have received what was bought.
//!
//! The same generator writes replay files (`tests/traces/seed-N.json`): every step with its
//! outcome and the full visible state. The site's simulator replays them in
//! `src/test/contract-traces.test.ts`, so the demo and the interface quotes cannot drift from
//! the contract. After a change of contract logic regenerate them:
//!
//!   VESTSWAP_WRITE_TRACES=1 cargo test -p gnk-slot-market --test fuzz
//!
//! More seeds for a longer hunt: `VESTSWAP_FUZZ_SEEDS=2000 cargo test --test fuzz --release`.

mod common;

use std::collections::HashMap;

use common::*;
use cosmwasm_std::{Addr, Uint128};
use gnk_slot_market::msg::{ExecuteMsg, InterfaceFee};

const MINERS: usize = 2;
const BUYERS: usize = 4;
const MAX_SLOTS: usize = 4;
const RICH: u128 = 1_000_000_000;

struct Run {
    w: World,
    rng: Rng,
    miners: Vec<Addr>,
    buyers: Vec<Addr>,
    stranger: Addr,
    iface: Addr,
    /// slot id → index of its miner
    slots: Vec<(u64, usize)>,
    /// (buyer index, slot id) → locked coins bought, summed over purchases
    bought: HashMap<(usize, u64), u128>,
    slashing: bool,
    steps: Vec<String>,
}

impl Run {
    fn new(seed: u64, slashing: bool) -> Self {
        let mut w = World::new();
        let miners = (0..MINERS).map(|i| w.actor(&format!("miner{i}"), 0)).collect();
        let buyers = (0..BUYERS).map(|i| w.actor(&format!("buyer{i}"), RICH)).collect();
        let stranger = w.actor("stranger", RICH);
        let iface = w.actor("iface", 0);
        Run {
            w, rng: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1), miners, buyers, stranger, iface,
            slots: vec![], bought: HashMap::new(), slashing, steps: vec![],
        }
    }

    fn any_slot(&mut self) -> Option<(u64, usize)> {
        if self.slots.is_empty() {
            return None;
        }
        let i = self.rng.range(0, self.slots.len() as u64 - 1) as usize;
        Some(self.slots[i])
    }

    /// Everything accrued, or a random part of it.
    fn part(&mut self) -> (Option<Uint128>, String) {
        if !self.rng.chance(30) {
            return (None, "null".into());
        }
        let amount = self.rng.range(0, 20_000) as u128 * GNK / 1000;
        (Some(Uint128::new(amount)), format!("\"{amount}\""))
    }

    /// One random action. Returns its replay record: `"op",[args],ok`.
    fn act(&mut self) -> Option<(String, bool)> {
        let roll = self.rng.range(1, 100);
        let epoch = self.w.chain.borrow().epoch;
        if roll <= 14 {
            let n = if self.rng.chance(25) { self.rng.range(2, 40) } else { 1 };
            for _ in 0..n {
                self.w.next_epoch();
            }
            return Some((format!(r#""epoch",[{n}]"#), true));
        }
        if roll <= 22 {
            if self.slots.len() >= MAX_SLOTS {
                return None;
            }
            let m = self.rng.range(0, MINERS as u64 - 1) as usize;
            let at = epoch + self.rng.range(1, 3);
            let rate = self.rng.range(0, 5600) as u32;
            let miner = self.miners[m].clone();
            let before = self.w.all_slots().len();
            let ok = self.w.exec(&miner, ExecuteMsg::CreateSlots { epochs: vec![at], rate_ppm: rate }, 0).is_ok();
            if ok {
                self.slots.push((before as u64 + 1, m));
            }
            return Some((format!(r#""create",["miner{m}",{at},{rate}]"#), ok));
        }
        let (id, m) = self.any_slot()?;
        let miner = self.miners[m].clone();
        let vault = self.w.vault(id);
        if roll <= 34 {
            let amount = self.rng.range(1, 5_000_000) as u128 * GNK / 1000 + self.rng.range(0, 999) as u128;
            self.w.add_vesting(&vault, amount);
            return Some((format!(r#""vest",[{id},"{amount}"]"#), true));
        }
        if roll <= 42 {
            let amount = if self.rng.chance(30) { self.rng.range(1, 1000) as u128 } else { self.rng.range(1, 300_000) as u128 * GNK / 1000 };
            let stranger = self.stranger.clone();
            self.w.send(&stranger, &vault, amount);
            return Some((format!(r#""send",["stranger",{id},"{amount}"]"#), true));
        }
        if roll <= 52 {
            let ok = self.w.exec(&miner, ExecuteMsg::Activate { slot_id: id }, 0).is_ok();
            return Some((format!(r#""activate",["miner{m}",{id}]"#), ok));
        }
        if roll <= 57 {
            let rate = self.rng.range(0, 5600) as u32;
            let ok = self.w.exec(&miner, ExecuteMsg::SetRate { slot_id: id, rate_ppm: rate }, 0).is_ok();
            return Some((format!(r#""rate",["miner{m}",{id},{rate}]"#), ok));
        }
        if roll <= 60 {
            let on = self.rng.chance(70);
            let ok = self.w.exec(&miner, ExecuteMsg::SetForSale { slot_id: id, for_sale: on }, 0).is_ok();
            return Some((format!(r#""sale",["miner{m}",{id},{on}]"#), ok));
        }
        if roll <= 66 {
            let (amount, text) = self.part();
            let ok = self.w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount }, 0).is_ok();
            return Some((format!(r#""withdraw",["miner{m}",{id},{text}]"#), ok));
        }
        if roll <= 72 {
            let keeper = self.w.keeper.clone();
            let ok = self.w.exec(&keeper, ExecuteMsg::Distribute { slot_id: id, start_after: None, limit: None }, 0).is_ok();
            return Some((format!(r#""distribute",[{id}]"#), ok));
        }
        if roll <= 74 && self.slashing {
            let percent = self.rng.range(1, 60) as u128;
            self.w.slash(&vault, percent);
            return Some((format!(r#""slash",[{id},{percent}]"#), true));
        }
        let b = self.rng.range(0, BUYERS as u64 - 1) as usize;
        let buyer = self.buyers[b].clone();
        if roll <= 82 {
            let (amount, text) = self.part();
            let ok = self.w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount }, 0).is_ok();
            return Some((format!(r#""claim",["buyer{b}",{id},{text}]"#), ok));
        }
        if roll <= 84 {
            let auto = self.rng.chance(50);
            let ok = self.w.exec(&buyer, ExecuteMsg::SetDelivery { slot_id: id, recipient: None, auto: Some(auto) }, 0).is_ok();
            return Some((format!(r#""delivery",["buyer{b}",{id},{auto}]"#), ok));
        }
        // Purchase: mostly the way an interface sends it, sometimes sloppy or hostile.
        let free = TOTAL - self.w.slot(id).slot.sold_shares;
        let shares = match self.rng.range(0, 9) {
            0 => free,
            1 => self.rng.range(1, 999) as u32,
            2 => free.saturating_add(1),
            _ => (self.rng.range(1, 400) as u32 * 1000).min(free.max(1)),
        };
        let fee_bps = match self.rng.range(0, 5) {
            0 => None,
            1 => Some(self.rng.range(291, 400) as u16),
            _ => Some(self.rng.range(0, 290) as u16),
        };
        let interface_fee = fee_bps.map(|bps| InterfaceFee { recipient: self.iface.to_string(), bps });
        let quote: Option<gnk_slot_market::msg::QuoteResponse> = self
            .w
            .app
            .wrap()
            .query_wasm_smart(&self.w.market, &gnk_slot_market::msg::QueryMsg::Quote { slot_id: id, shares, interface_fee: interface_fee.clone() })
            .ok();
        let (max_price, min_rate, min_nominal) = match (&quote, self.rng.range(0, 9)) {
            (Some(q), 0) => (q.total.u128() - 1, None, None),
            (Some(q), 1) => (q.total.u128(), Some(q.rate_ppm + 1), None),
            (Some(q), 2) => (q.total.u128(), None, Some(q.nominal.u128() + 1)),
            (Some(q), 3) => (q.total.u128() * 2, None, None),
            (Some(q), _) => (q.total.u128(), Some(q.rate_ppm), Some(q.nominal.u128())),
            (None, _) => (1_000_000 * GNK, None, None),
        };
        // Sometimes delivered to another buyer, which a further purchase must not change.
        let to = if self.rng.chance(20) { Some(self.rng.range(0, BUYERS as u64 - 1) as usize) } else { None };
        let saved = self.w.positions(&buyer).into_iter().find(|p| p.slot_id == id).map(|p| p.position.recipient);
        let msg = ExecuteMsg::Buy {
            slot_id: id, shares, max_price: Uint128::new(max_price), recipient: to.map(|i| self.buyers[i].to_string()), interface_fee,
            min_rate_ppm: min_rate, min_nominal: min_nominal.map(Uint128::new),
        };
        let before = self.w.balance(&buyer);
        let ok = self.w.exec(&buyer, msg, max_price).is_ok();
        if ok {
            let q = quote.expect("a purchase settled that Quote refused");
            assert!(before - self.w.balance(&buyer) <= max_price);
            assert_eq!(before - self.w.balance(&buyer), q.total.u128(), "Buy and Quote disagree");
            let now = self.w.position(&buyer, id).position.recipient;
            assert!(saved.map_or(true, |s| s == now), "a further purchase changed the delivery address");
            *self.bought.entry((b, id)).or_default() += q.nominal.u128();
        } else {
            assert_eq!(self.w.balance(&buyer), before, "a rejected purchase moved coins");
        }
        let opt = |v: Option<String>| v.unwrap_or("null".into());
        Some((
            format!(
                r#""buy",["buyer{b}",{id},{shares},"{max_price}",{},{},{},{}]"#,
                opt(min_rate.map(|r| r.to_string())),
                opt(min_nominal.map(|n| format!("\"{n}\""))),
                opt(fee_bps.map(|f| f.to_string())),
                opt(to.map(|i| format!("\"buyer{i}\""))),
            ),
            ok,
        ))
    }

    /// Everything a replay compares: every slot and every named wallet.
    fn state(&self) -> String {
        let slots: Vec<String> = self
            .w
            .all_slots()
            .iter()
            .map(|s| {
                format!(
                    r#"[{},"{}","{}",{},"{}","{}",{},{},{},{},"{}"]"#,
                    s.slot.id, s.locked, s.slot.extra, s.remaining_epochs, s.undistributed, s.miner_claimable,
                    s.slot.sold_shares, s.slot.rate_ppm, s.slot.for_sale, s.slot.activated_epoch.is_some(),
                    self.w.balance(&s.slot.vault),
                )
            })
            .collect();
        let mut wallets: Vec<String> = vec![];
        for (i, a) in self.miners.iter().enumerate() {
            wallets.push(format!(r#""miner{i}":"{}""#, self.w.balance(a)));
        }
        for (i, a) in self.buyers.iter().enumerate() {
            wallets.push(format!(r#""buyer{i}":"{}""#, self.w.balance(a)));
        }
        wallets.push(format!(r#""iface":"{}""#, self.w.balance(&self.iface)));
        wallets.push(format!(r#""fee":"{}""#, self.w.balance(&self.w.fee_wallet)));
        format!(r#""s":[{}],"b":{{{}}}"#, slots.join(","), wallets.join(","))
    }

    fn check(&self) {
        for (id, _) in &self.slots {
            self.w.check_books(*id, &self.buyers);
            // A penalty is absorbed by the miner's later vesting first, which keeps buyers
            // whole but can make them wait longer; without one the term is never understated.
            if !self.slashing {
                self.w.check_term(*id);
            }
        }
        // The market itself never holds coins between transactions.
        assert_eq!(self.w.balance(&self.w.market), 0);
    }

    fn play(&mut self, steps: usize, record: bool) {
        for _ in 0..steps {
            let Some((op, ok)) = self.act() else { continue };
            self.check();
            if record {
                self.steps.push(format!(r#"{{"op":[{op}],"ok":{ok},{}}}"#, self.state()));
            }
        }
    }

    /// Lets every schedule run out, then everyone collects. Without network penalties each
    /// buyer must hold what was bought and the vaults must be empty but for rounding dust.
    fn settle(&mut self) {
        for _ in 0..VESTING + 45 {
            self.w.next_epoch();
        }
        for (id, m) in self.slots.clone() {
            for buyer in self.buyers.clone() {
                let _ = self.w.exec(&buyer, ExecuteMsg::Claim { slot_id: id, amount: None }, 0);
            }
            let miner = self.miners[m].clone();
            let _ = self.w.exec(&miner, ExecuteMsg::WithdrawUnsold { slot_id: id, amount: None }, 0);
        }
        self.check();
        if self.slashing {
            return;
        }
        for ((b, id), nominal) in &self.bought {
            let pos = self.w.position(&self.buyers[*b], *id);
            let got = pos.position.received.u128();
            assert!(got + 2000 >= *nominal, "buyer{b} got {got} of {nominal} from slot {id}");
            assert_eq!(pos.claimable.u128(), 0);
        }
        for (id, _) in &self.slots {
            let view = self.w.slot(*id);
            assert_eq!(view.locked.u128() + view.slot.extra.u128(), 0, "slot {id} still has locked coins on the books");
            let dust = self.w.balance(&view.slot.vault);
            assert!(dust < 100_000, "slot {id}: {dust} ngonka stuck in the vault");
        }
    }

    fn trace(&self, seed: u64) -> String {
        format!(
            "{{\"seed\":{seed},\"startEpoch\":{START_EPOCH},\"vestingEpochs\":{VESTING},\"rich\":\"{}\",\"steps\":[\n{}\n]}}\n",
            RICH * GNK,
            self.steps.join(",\n")
        )
    }
}

#[test]
fn random_runs_keep_the_books_and_pay_every_buyer_in_full() {
    let seeds: u64 = std::env::var("VESTSWAP_FUZZ_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(40);
    let mut purchases = 0;
    for seed in 1..=seeds {
        let mut run = Run::new(seed, false);
        run.play(400, false);
        run.settle();
        purchases += run.bought.len();
    }
    // The runs must actually trade, or the checks above prove nothing.
    assert!(purchases as u64 >= seeds, "only {purchases} bought positions in {seeds} runs");
}

#[test]
fn random_runs_with_network_penalties_keep_the_books() {
    let seeds: u64 = std::env::var("VESTSWAP_FUZZ_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(40);
    for seed in 1..=seeds {
        let mut run = Run::new(seed + 10_000, true);
        run.play(400, false);
        run.settle();
    }
}

#[test]
fn replay_files_match_the_contract() {
    let write = std::env::var("VESTSWAP_WRITE_TRACES").is_ok();
    for (seed, slashing) in [(1, false), (2, false), (3, true)] {
        let mut run = Run::new(seed + 900, slashing);
        run.play(320, true);
        let trace = run.trace(seed);
        let path = format!("{}/tests/traces/seed-{seed}.json", env!("CARGO_MANIFEST_DIR"));
        if write {
            std::fs::create_dir_all(format!("{}/tests/traces", env!("CARGO_MANIFEST_DIR"))).unwrap();
            std::fs::write(&path, &trace).unwrap();
            continue;
        }
        let saved = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            saved == trace,
            "{path} is out of date: the contract no longer behaves as recorded. Regenerate with \
             VESTSWAP_WRITE_TRACES=1 cargo test -p gnk-slot-market --test fuzz, then run the site tests."
        );
    }
}
