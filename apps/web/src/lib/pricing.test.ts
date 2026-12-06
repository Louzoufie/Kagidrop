import test from "node:test";
import assert from "node:assert/strict";
import {
  calculatePricing,
  formatUdtTwoDecimals,
  isExactAdditivePricing,
  MAX_NET_UDT_BASE,
  MIN_NET_UDT_BASE,
  parseNetPriceToBase,
} from "./pricing.ts";

test("calculatePricing matches Rust div_ceil(15_000, 1_000_000) parity exactly", () => {
  const standard = calculatePricing(150_000_000n);
  assert.deepEqual(standard, {
    netUdtBase: 150_000_000n,
    feeBase: 2_250_000n,
    buyerTotalBase: 152_250_000n,
  });

  const ceilCase = calculatePricing(1_000_001n);
  assert.deepEqual(ceilCase, {
    netUdtBase: 1_000_001n,
    feeBase: 15_001n,
    buyerTotalBase: 1_015_002n,
  });

  assert.equal(calculatePricing(MIN_NET_UDT_BASE).feeBase, 15_000n);
  assert.equal(calculatePricing(MAX_NET_UDT_BASE).feeBase, 1_500_000_000n);
});

test("parseNetPriceToBase accepts valid 1.00..100000.00 UDT strings up to 6 decimals", () => {
  const res150 = parseNetPriceToBase("150");
  assert.equal(res150.ok, true);
  if (res150.ok) {
    assert.equal(res150.pricing.netUdtBase, 150_000_000n);
    assert.equal(res150.pricing.feeBase, 2_250_000n);
    assert.equal(res150.pricing.buyerTotalBase, 152_250_000n);
  }

  const resTrimmed = parseNetPriceToBase("  1.000001 ");
  assert.equal(resTrimmed.ok, true);
  if (resTrimmed.ok) {
    assert.equal(resTrimmed.pricing.netUdtBase, 1_000_001n);
  }

  const resMax = parseNetPriceToBase("100000.000000");
  assert.equal(resMax.ok, true);
  if (resMax.ok) {
    assert.equal(resMax.pricing.netUdtBase, 100_000_000_000n);
  }
});

test("parseNetPriceToBase rejects 0, negative, >100000, >6 decimals, and non-numeric input", () => {
  for (const invalid of [
    "",
    "   ",
    "0",
    "0.999999",
    "-5",
    "100000.000001",
    "100001",
    "1.1234567",
    "abc",
    "150.00.0",
    "150,00",
    "1e2",
    ".50",
    "150.",
  ]) {
    const parsed = parseNetPriceToBase(invalid);
    assert.equal(parsed.ok, false, `expected '${invalid}' to be rejected`);
  }
});

test("formatUdtTwoDecimals formats tabular 2-decimal UDT strings and rejects negative input", () => {
  assert.equal(formatUdtTwoDecimals(150_000_000n), "150.00");
  assert.equal(formatUdtTwoDecimals(2_250_000n), "2.25");
  assert.equal(formatUdtTwoDecimals(152_250_000n), "152.25");
  assert.equal(formatUdtTwoDecimals(1_000_000n), "1.00");
  assert.equal(formatUdtTwoDecimals(1_005_000n), "1.01");
  assert.equal(formatUdtTwoDecimals(1_004_999n), "1.00");
  assert.equal(formatUdtTwoDecimals(100_000_000_000n), "100,000.00");
  assert.equal(formatUdtTwoDecimals(101_500_000_000n), "101,500.00");
  assert.throws(() => formatUdtTwoDecimals(-1n), RangeError);
});

test("isExactAdditivePricing validates ceil(1.5%) additive fee and rejects tampered fees/totals or negative bigints", () => {
  assert.equal(isExactAdditivePricing(1_000_001n, 15_001n, 1_015_002n), true);
  assert.equal(isExactAdditivePricing(150_000_000n, 2_250_000n, 152_250_000n), true);
  // Floor rounding of 1.5% on 1_000_001 must be rejected
  assert.equal(isExactAdditivePricing(1_000_001n, 15_000n, 1_015_001n), false);
  // Valid fee paired with tampered total must be rejected
  assert.equal(isExactAdditivePricing(1_000_001n, 15_001n, 1_015_001n), false);
  assert.equal(isExactAdditivePricing(-1n, 0n, -1n), false);
});
