//! Pure `u128` circular liquidity rebalancing math (`FR-16`, `AD-9`).
//!
//! Strictly free of floating-point arithmetic (`f64`/`f32`) and external I/O crates (`AD-1`).

use crate::domain::error::DomainError;
use crate::domain::models::ChannelBalance;

/// Trigger threshold below which Buyer outbound liquidity initiates automatic circular rebalancing (`< 25%`).
pub const AUTO_REBALANCE_THRESHOLD_PERCENT: u8 = 25;

/// Target Buyer outbound liquidity ratio restored by both auto-rebalance and manual reset (`60%`).
pub const REBALANCE_TARGET_PERCENT: u8 = 60;

/// Aggregated UDT channel balances for a single Fiber node in base units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NodeBalanceSummary {
    pub local_base: u128,
    pub remote_base: u128,
    pub capacity_base: u128,
    pub channel_count: usize,
}

/// Sums `local_balance_base`, `remote_balance_base`, and `capacity_base` as saturating `u128` base units.
#[must_use]
pub fn sum_node_udt_balances(channels: &[ChannelBalance]) -> NodeBalanceSummary {
    let mut summary = NodeBalanceSummary {
        local_base: 0,
        remote_base: 0,
        capacity_base: 0,
        channel_count: channels.len(),
    };
    for ch in channels {
        summary.local_base = summary
            .local_base
            .saturating_add(u128::from(ch.local_balance_base));
        summary.remote_base = summary
            .remote_base
            .saturating_add(u128::from(ch.remote_balance_base));
        summary.capacity_base = summary
            .capacity_base
            .saturating_add(u128::from(ch.capacity_base));
    }
    summary
}

/// Returns `true` iff `capacity > 0` and `buyer_outbound` is strictly `< 25%` of `capacity`.
#[must_use]
pub fn is_below_rebalance_threshold(buyer_outbound: u128, capacity: u128) -> bool {
    if capacity == 0 {
        return false;
    }
    if let (Some(lhs), Some(rhs)) = (
        buyer_outbound.checked_mul(100),
        capacity.checked_mul(u128::from(AUTO_REBALANCE_THRESHOLD_PERCENT)),
    ) {
        return lhs < rhs;
    }
    let quarter = capacity / 4;
    let rem = capacity % 4;
    buyer_outbound < quarter || (buyer_outbound == quarter && rem > 0)
}

/// Computes `60%` of `capacity` without `u128` multiplication overflow.
#[must_use]
pub fn compute_target_60_udt(capacity: u128) -> u128 {
    let target_pct = u128::from(REBALANCE_TARGET_PERCENT);
    (capacity / 100)
        .saturating_mul(target_pct)
        .saturating_add(((capacity % 100).saturating_mul(target_pct)) / 100)
}

/// Computes the UDT base-unit reverse-rebalance amount needed to bring Buyer outbound from `< 25%` to `60%`.
pub fn compute_auto_rebalance_target(
    buyer_outbound: u128,
    capacity: u128,
) -> Result<u64, DomainError> {
    if capacity == 0 || !is_below_rebalance_threshold(buyer_outbound, capacity) {
        return Ok(0);
    }
    let desired_60 = compute_target_60_udt(capacity);
    let target = desired_60.saturating_sub(buyer_outbound);
    u64::try_from(target).map_err(|_| {
        DomainError::Internal(format!(
            "auto-rebalance target {target} base units exceeds u64::MAX"
        ))
    })
}

/// Computes the UDT base-unit reverse-rebalance amount needed for Cut #2 manual reset (`< 60%` -> `60%`).
pub fn compute_manual_reset_target(
    buyer_outbound: u128,
    capacity: u128,
) -> Result<u64, DomainError> {
    if capacity == 0 {
        return Ok(0);
    }
    let desired_60 = compute_target_60_udt(capacity);
    if let (Some(lhs), Some(rhs)) = (
        buyer_outbound.checked_mul(100),
        capacity.checked_mul(u128::from(REBALANCE_TARGET_PERCENT)),
    ) {
        if lhs >= rhs {
            return Ok(0);
        }
    } else if buyer_outbound >= desired_60 {
        return Ok(0);
    }
    let target = desired_60.saturating_sub(buyer_outbound);
    u64::try_from(target).map_err(|_| {
        DomainError::Internal(format!(
            "manual rebalance target {target} base units exceeds u64::MAX"
        ))
    })
}

/// Computes integer outbound percentage (`0..=100`) using pure `u128` arithmetic for UI progress bars.
#[must_use]
pub fn compute_outbound_percent(local_base: u128, capacity_base: u128) -> u8 {
    if capacity_base == 0 {
        return 0;
    }
    let pct = if let Some(scaled) = local_base.checked_mul(100) {
        scaled / capacity_base
    } else if local_base >= capacity_base {
        100
    } else {
        let scaled_cap = (capacity_base / 100).max(1);
        (local_base / scaled_cap).min(100)
    };
    u8::try_from(pct.min(100)).unwrap_or(100)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chan(id: &str, local: u64, remote: u64, cap: u64) -> ChannelBalance {
        ChannelBalance {
            channel_id: id.to_string(),
            local_balance_base: local,
            remote_balance_base: remote,
            capacity_base: cap,
        }
    }

    #[test]
    fn sum_node_udt_balances_handles_empty_multiple_and_saturation() {
        let empty = sum_node_udt_balances(&[]);
        assert_eq!(
            empty,
            NodeBalanceSummary {
                local_base: 0,
                remote_base: 0,
                capacity_base: 0,
                channel_count: 0,
            }
        );

        let sum = sum_node_udt_balances(&[
            chan("0x1", 1_000_000_000_000, 1_000_000_000_000, 2_000_000_000_000),
            chan("0x2", u64::MAX, u64::MAX, u64::MAX),
        ]);
        assert_eq!(sum.channel_count, 2);
        assert_eq!(
            sum.local_base,
            1_000_000_000_000u128 + u128::from(u64::MAX)
        );
        assert_eq!(
            sum.remote_base,
            1_000_000_000_000u128 + u128::from(u64::MAX)
        );
        assert_eq!(
            sum.capacity_base,
            2_000_000_000_000u128 + u128::from(u64::MAX)
        );
    }

    #[test]
    fn threshold_and_auto_rebalance_enforce_strict_25_percent_boundary() {
        // capacity == 0 -> false and Ok(0)
        assert!(!is_below_rebalance_threshold(0, 0));
        assert_eq!(compute_auto_rebalance_target(0, 0).unwrap(), 0);

        // 2,000,000.00 UDT channel: 25% = 500,000.00 UDT, 60% = 1,200,000.00 UDT
        let cap = 2_000_000_000_000u128;
        let exact_25 = 500_000_000_000u128;
        let just_below_25 = 499_999_999_999u128; // 24.99999999995%

        assert!(!is_below_rebalance_threshold(exact_25, cap));
        assert_eq!(compute_auto_rebalance_target(exact_25, cap).unwrap(), 0);

        assert!(is_below_rebalance_threshold(just_below_25, cap));
        assert_eq!(
            compute_auto_rebalance_target(just_below_25, cap).unwrap(),
            700_000_000_001
        );

        // Exact non-divisible threshold check: capacity = 101 -> 25% = 25.25 -> 25 is < 25%, 26 is >= 25%
        assert!(is_below_rebalance_threshold(25, 101));
        assert!(!is_below_rebalance_threshold(26, 101));

        // Degenerate capacity == 1, outbound == 0 -> threshold true, desired_60 == 0 -> Ok(0)
        assert!(is_below_rebalance_threshold(0, 1));
        assert_eq!(compute_auto_rebalance_target(0, 1).unwrap(), 0);
    }

    #[test]
    fn manual_reset_target_enforces_60_percent_boundary() {
        assert_eq!(compute_manual_reset_target(0, 0).unwrap(), 0);
        assert_eq!(compute_manual_reset_target(0, 1).unwrap(), 0);

        let cap = 2_000_000_000_000u128;
        let exact_60 = 1_200_000_000_000u128;
        let just_below_60 = 1_199_999_999_999u128; // 59.99999999995%
        let initial_50 = 1_000_000_000_000u128;

        assert_eq!(compute_manual_reset_target(exact_60, cap).unwrap(), 0);
        assert_eq!(
            compute_manual_reset_target(exact_60 + 123, cap).unwrap(),
            0
        );
        assert_eq!(compute_manual_reset_target(just_below_60, cap).unwrap(), 1);
        assert_eq!(
            compute_manual_reset_target(initial_50, cap).unwrap(),
            200_000_000_000
        );
        // Exact non-divisible capacity check for manual reset:
        // capacity = 101 -> desired_60 = (101 * 60) / 100 = 60 -> outbound = 60 returns Ok(0)
        assert_eq!(compute_manual_reset_target(60, 101).unwrap(), 0);
        assert_eq!(compute_manual_reset_target(59, 101).unwrap(), 1);
    }

    #[test]
    fn overflow_safe_u128_near_u64_max_and_u128_max() {
        // Multi-channel capacity > u64::MAX where target still fits inside u64
        let cap = u128::from(u64::MAX) * 2;
        let desired_60 = compute_target_60_udt(cap);
        assert_eq!(
            desired_60,
            (cap / 100) * 60 + ((cap % 100) * 60) / 100
        );

        let outbound = desired_60 - 500_000;
        assert_eq!(
            compute_manual_reset_target(outbound, cap).unwrap(),
            500_000
        );

        // Large u128 capacity where capacity * 60 overflows u128, yet target fits inside u64
        let huge_cap = u128::MAX / 50;
        let huge_desired_60 = compute_target_60_udt(huge_cap);
        assert_eq!(
            compute_manual_reset_target(huge_desired_60 - 500, huge_cap).unwrap(),
            500
        );
        assert_eq!(
            compute_manual_reset_target(huge_desired_60, huge_cap).unwrap(),
            0
        );

        // Divisible u128::MAX boundary (rem == 0) + outbound > capacity near u128::MAX
        let div4_cap = (u128::MAX / 4) * 4;
        assert!(is_below_rebalance_threshold((div4_cap / 4) - 1, div4_cap));
        assert!(!is_below_rebalance_threshold(div4_cap / 4, div4_cap));
        assert!(!is_below_rebalance_threshold(u128::MAX, div4_cap));

        // When target itself exceeds u64::MAX, returns DomainError::Internal (never panics/truncates)
        let auto_err = compute_auto_rebalance_target(0, cap).unwrap_err();
        assert!(matches!(auto_err, DomainError::Internal(_)));
        let manual_err = compute_manual_reset_target(0, cap).unwrap_err();
        assert!(matches!(manual_err, DomainError::Internal(_)));

        // Near u128::MAX does not panic or overflow
        let huge = u128::MAX;
        assert!(is_below_rebalance_threshold(huge / 4, huge));
        assert!(!is_below_rebalance_threshold((huge / 4) + 1, huge));
        let target_60_huge = compute_target_60_udt(huge);
        assert!(target_60_huge > huge / 2);
        assert_eq!(compute_manual_reset_target(target_60_huge, huge).unwrap(), 0);
    }

    #[test]
    fn outbound_percent_formats_clean_integer_percentages() {
        assert_eq!(compute_outbound_percent(0, 0), 0);
        assert_eq!(compute_outbound_percent(500_000_000_000, 2_000_000_000_000), 25);
        assert_eq!(compute_outbound_percent(499_999_999_999, 2_000_000_000_000), 24);
        assert_eq!(compute_outbound_percent(1_200_000_000_000, 2_000_000_000_000), 60);
        assert_eq!(compute_outbound_percent(3_000_000_000_000, 2_000_000_000_000), 100);
        assert_eq!(compute_outbound_percent(u128::MAX / 2, u128::MAX), 50);
        assert_eq!(compute_outbound_percent(u128::MAX, u128::MAX / 2), 100);
    }
}
