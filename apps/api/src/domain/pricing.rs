//! UDT invoice pricing bounds and additive 1.5% LSP fee calculation (`FR-2`, `AD-3`).

use serde::{Deserialize, Serialize};

use crate::domain::error::DomainError;

/// Minimum Seller net price in 6-decimal UDT base units (`1.00 UDT`).
pub const MIN_NET_UDT_BASE: u64 = 1_000_000;

/// Maximum Seller net price in 6-decimal UDT base units (`100,000.00 UDT`).
pub const MAX_NET_UDT_BASE: u64 = 100_000_000_000;

/// Additive KagiDrop LSP proportional fee rate in parts-per-million (`15,000 ppm` = `1.5%`).
pub const LSP_FEE_PPM: u64 = 15_000;

/// Parts-per-million denominator (`1,000,000`).
pub const PPM_DENOMINATOR: u64 = 1_000_000;

/// Validated Seller net price, additive LSP fee, and Buyer total payable in base units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceBreakdown {
    pub net_udt_base: u64,
    pub fee_base: u64,
    pub buyer_total_base: u64,
}

/// Validates `net_udt_base` against `[1.00, 100,000.00]` UDT and computes the exact `1.5%` ceiling fee.
pub fn calculate_pricing(net_udt_base: u64) -> Result<PriceBreakdown, DomainError> {
    if !(MIN_NET_UDT_BASE..=MAX_NET_UDT_BASE).contains(&net_udt_base) {
        return Err(DomainError::InvalidPrice(format!(
            "net_udt_base must be within {MIN_NET_UDT_BASE}..={MAX_NET_UDT_BASE} (1.00 to 100,000.00 UDT), got {net_udt_base}"
        )));
    }

    let fee_u128 = (u128::from(net_udt_base) * u128::from(LSP_FEE_PPM))
        .div_ceil(u128::from(PPM_DENOMINATOR));
    let fee_base = u64::try_from(fee_u128)
        .map_err(|_| DomainError::Internal("fee_base calculation overflowed u64".to_string()))?;
    let buyer_total_base = net_udt_base
        .checked_add(fee_base)
        .ok_or_else(|| DomainError::Internal("buyer_total_base overflowed u64".to_string()))?;

    Ok(PriceBreakdown {
        net_udt_base,
        fee_base,
        buyer_total_base,
    })
}

/// Parses a decimal base-unit string strictly (unsigned ASCII digits only) and computes pricing.
pub fn parse_and_calculate_pricing(raw: &str) -> Result<PriceBreakdown, DomainError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DomainError::InvalidPrice(
            "net_udt_base must be an unsigned base-unit integer string".to_string(),
        ));
    }

    let parsed = raw.parse::<u64>().map_err(|_| {
        DomainError::InvalidPrice(format!(
            "net_udt_base '{raw}' exceeds supported integer bounds"
        ))
    })?;
    calculate_pricing(parsed)
}
