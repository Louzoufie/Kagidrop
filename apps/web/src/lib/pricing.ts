/**
 * Exact BigInt UDT pricing parity with `apps/api/src/domain/pricing.rs` (`FR-2`, `AD-3`).
 */

export const UDT_DECIMALS = 6;
export const BASE_UNITS_PER_UDT = 1_000_000n;
export const MIN_NET_UDT_BASE = 1_000_000n;
export const MAX_NET_UDT_BASE = 100_000_000_000n;
export const LSP_FEE_PPM = 15_000n;
export const PPM_DENOMINATOR = 1_000_000n;

const DECIMAL_PRICE_RE = /^(\d+)(?:\.(\d+))?$/;

export interface PriceBreakdown {
  netUdtBase: bigint;
  feeBase: bigint;
  buyerTotalBase: bigint;
}

export type ParsePriceResult =
  | { ok: true; pricing: PriceBreakdown }
  | { ok: false; error: string };

/**
 * Computes exact additive `ceil(1.5%)` LSP fee and Buyer total from base UDT units.
 */
export function calculatePricing(netUdtBase: bigint): PriceBreakdown {
  if (netUdtBase < MIN_NET_UDT_BASE || netUdtBase > MAX_NET_UDT_BASE) {
    throw new RangeError(
      `netUdtBase must be within ${MIN_NET_UDT_BASE}..${MAX_NET_UDT_BASE}`
    );
  }

  const feeBase =
    (netUdtBase * LSP_FEE_PPM + (PPM_DENOMINATOR - 1n)) / PPM_DENOMINATOR;
  const buyerTotalBase = netUdtBase + feeBase;

  return {
    netUdtBase,
    feeBase,
    buyerTotalBase,
  };
}

/**
 * Verifies exact additive `ceil(1.5%)` LSP fee and Buyer total parity for unsigned base units.
 */
export function isExactAdditivePricing(
  netUdtBase: bigint,
  feeBase: bigint,
  buyerTotalBase: bigint
): boolean {
  if (netUdtBase < 0n || feeBase < 0n || buyerTotalBase < 0n) {
    return false;
  }
  const expectedFee =
    (netUdtBase * LSP_FEE_PPM + (PPM_DENOMINATOR - 1n)) / PPM_DENOMINATOR;
  return feeBase === expectedFee && netUdtBase + feeBase === buyerTotalBase;
}

/**
 * Parses a decimal UDT input (`1.00` to `100,000.00 UDT`, up to `6` decimals) into base units.
 */
export function parseNetPriceToBase(rawInput: string): ParsePriceResult {
  const trimmed = rawInput.trim();
  if (trimmed.length === 0) {
    return {
      ok: false,
      error: "Enter a net payout between 1.00 and 100,000.00 UDT",
    };
  }

  const match = DECIMAL_PRICE_RE.exec(trimmed);
  if (!match) {
    return {
      ok: false,
      error: "Enter a positive decimal UDT amount using digits and an optional decimal point",
    };
  }

  const wholePart = match[1];
  const fracPart = match[2] ?? "";

  if (fracPart.length > UDT_DECIMALS) {
    return {
      ok: false,
      error: "UDT amounts support at most 6 decimal places",
    };
  }

  const paddedFrac = fracPart.padEnd(UDT_DECIMALS, "0");
  const netUdtBase = BigInt(wholePart) * BASE_UNITS_PER_UDT + BigInt(paddedFrac);

  if (netUdtBase < MIN_NET_UDT_BASE) {
    return {
      ok: false,
      error: "Minimum net payout is 1.00 UDT",
    };
  }

  if (netUdtBase > MAX_NET_UDT_BASE) {
    return {
      ok: false,
      error: "Maximum net payout is 100,000.00 UDT",
    };
  }

  return {
    ok: true,
    pricing: calculatePricing(netUdtBase),
  };
}

/**
 * Formats non-negative 6-decimal base units to 2 decimals with comma grouping (half-up rounding).
 */
export function formatUdtTwoDecimals(baseUnits: bigint): string {
  if (baseUnits < 0n) {
    throw new RangeError("UDT base amount must be non-negative");
  }

  // 1 cent (0.01 UDT) = 10_000 base units; half-up adds 5_000 before dividing by 10_000.
  const roundedCents = (baseUnits + 5_000n) / 10_000n;
  const whole = roundedCents / 100n;
  const cents = roundedCents % 100n;
  const groupedWhole = whole
    .toString()
    .replace(/\B(?=(\d{3})+(?!\d))/g, ",");

  return `${groupedWhole}.${cents.toString().padStart(2, "0")}`;
}
