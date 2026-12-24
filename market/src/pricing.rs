//! Pricing formula. Pure functions with no chain access.
//!
//! The slot's locked remainder `locked` unlocks in equal parts over the `n`
//! remaining epochs. The miner sets the rate `rate_ppm` — the discount per epoch
//! of waiting, in parts per million (1000 ppm = 0.1% per epoch).
//! The part arriving in k epochs costs `part × (1 − rate × k)`.
//! Summed over k = 1..n:
//!
//!   price of the whole slot = locked × (1 − rate × (n + 1) / 2)
//!
//! A share of a slot is measured in millionths (`TOTAL_SHARES` = the whole slot).

use cosmwasm_std::{Uint128, Uint256};

pub const TOTAL_SHARES: u32 = 1_000_000;
pub const PPM: u128 = 1_000_000;

/// Maximum rate: the furthest part cannot cost less than zero.
pub fn max_rate_ppm(vesting_epochs: u64) -> u32 {
    (PPM / vesting_epochs.max(1) as u128) as u32
}

/// Price of `shares` of a slot, rounded up (in the seller's favour, by at most 1 ngonka).
pub fn price(locked: Uint128, n: u64, rate_ppm: u32, shares: u32) -> Uint128 {
    let discount2 = rate_ppm as u128 * (n as u128 + 1); // twice the average discount, ppm
    let factor2 = (2 * PPM).saturating_sub(discount2);
    let num = Uint256::from(locked) * Uint256::from(shares) * Uint256::from(factor2);
    let den = Uint256::from(TOTAL_SHARES) * Uint256::from(2 * PPM);
    let q = num / den;
    let ceil = if num > q * den { q + Uint256::one() } else { q };
    Uint128::try_from(ceil).unwrap_or(Uint128::MAX)
}

/// Market fee on top of the price: a share of the price (rounded down), but at least `min`.
pub fn fee(price: Uint128, bps: u16, min: Uint128) -> Uint128 {
    price.multiply_ratio(bps as u128, 10_000u128).max(min)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GNK: u128 = 1_000_000_000;

    #[test]
    fn full_slot_price() {
        // 1000 GNK, 180 epochs, 0.1% per epoch: average discount 0.1% × 181 / 2 = 9.05%
        let p = price(Uint128::new(1000 * GNK), 180, 1000, TOTAL_SHARES);
        assert_eq!(p, Uint128::new(909_500_000_000));
    }

    #[test]
    fn share_is_proportional_and_rounds_up() {
        let p = price(Uint128::new(1000 * GNK), 180, 1000, 250_000);
        assert_eq!(p, Uint128::new(227_375_000_000));
        assert_eq!(price(Uint128::new(1), 10, 0, 1), Uint128::new(1));
    }

    #[test]
    fn zero_rate_is_par_and_max_rate_never_negative() {
        assert_eq!(price(Uint128::new(5 * GNK), 90, 0, TOTAL_SHARES), Uint128::new(5 * GNK));
        let max = max_rate_ppm(180);
        assert_eq!(max, 5555);
        assert!(price(Uint128::new(5 * GNK), 180, max, TOTAL_SHARES) > Uint128::zero());
    }

    #[test]
    fn protocol_minimum_and_independent_interface_rounding() {
        assert_eq!(fee(Uint128::new(10 * GNK), 10, Uint128::new(GNK / 10)) + fee(Uint128::new(10 * GNK), 40, Uint128::zero()), Uint128::new(140_000_000));
        assert_eq!(fee(Uint128::new(1000 * GNK), 10, Uint128::new(GNK / 10)) + fee(Uint128::new(1000 * GNK), 40, Uint128::zero()), Uint128::new(5 * GNK));
        // Separate rounding differs from flooring a combined rate.
        assert_eq!(fee(Uint128::new(999), 10, Uint128::zero()) + fee(Uint128::new(999), 40, Uint128::zero()), Uint128::new(3));
    }

    #[test]
    fn market_fee() {
        assert_eq!(fee(Uint128::new(909_500_000_000), 100, Uint128::zero()), Uint128::new(9_095_000_000));
        // 0.5%, but at least 1 GNK: 5 GNK on 1000 GNK, the 1 GNK minimum on 100 GNK.
        assert_eq!(fee(Uint128::new(1000 * GNK), 50, Uint128::new(GNK)), Uint128::new(5 * GNK));
        assert_eq!(fee(Uint128::new(200 * GNK), 50, Uint128::new(GNK)), Uint128::new(GNK));
        assert_eq!(fee(Uint128::new(100 * GNK), 50, Uint128::new(GNK)), Uint128::new(GNK));
        assert_eq!(fee(Uint128::new(100 * GNK), 0, Uint128::zero()), Uint128::zero());
    }
}
