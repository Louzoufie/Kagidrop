import test from "node:test";
import assert from "node:assert/strict";
import type { DemoDropItemDto } from "./api-client.ts";
import {
  buildDemoDropHref,
  formatDemoDropMeta,
  getDemoDropsPollDelayMs,
} from "./demo-drops.ts";

test("buildDemoDropHref builds /d/:id#s=:salt and rejects invalid drop_id or salt", () => {
  assert.equal(
    buildDemoDropHref("kd_01JE0ABC1234567890XYZ123", "k9P2mV8xQ4rT7nB1wZ5cAA"),
    "/d/kd_01JE0ABC1234567890XYZ123#s=k9P2mV8xQ4rT7nB1wZ5cAA"
  );
  assert.equal(
    buildDemoDropHref("kd_id/with space", "k9P2mV8xQ4rT7nB1wZ5cAA"),
    "/d/kd_id%2Fwith%20space#s=k9P2mV8xQ4rT7nB1wZ5cAA"
  );

  assert.throws(() => buildDemoDropHref("", "k9P2mV8xQ4rT7nB1wZ5cAA"));
  assert.throws(() => buildDemoDropHref("   ", "k9P2mV8xQ4rT7nB1wZ5cAA"));
  assert.throws(() =>
    buildDemoDropHref("kd_01JE0ABC1234567890XYZ123", "short-salt")
  );
  // 22nd character must be [AQgw] for canonical 16-byte unpadded base64url
  assert.throws(() =>
    buildDemoDropHref("kd_01JE0ABC1234567890XYZ123", "k9P2mV8xQ4rT7nB1wZ5cAB")
  );
});

test("formatDemoDropMeta formats byte size, net UDT, and buyer total in tabular 2-decimal format", () => {
  const drop: DemoDropItemDto = {
    drop_id: "kd_01JE0ABC1234567890XYZ123",
    filename: "Hero_Sculpt_Studio_HD.png",
    file_type: "png",
    plaintext_size_bytes: 26_624,
    net_udt_base: "25000000",
    fee_base: "375000",
    buyer_total_base: "25375000",
    salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAA",
    status: "Pending",
  };
  const meta = formatDemoDropMeta(drop);

  assert.equal(meta.fileTypeBadge, "PNG");
  assert.equal(meta.sizeLabel, "26.0 KB");
  assert.equal(meta.netLabel, "25.00 UDT");
  assert.equal(meta.totalLabel, "25.38 UDT");
  assert.equal(meta.summaryLabel, "26.0 KB · 25.38 UDT total");
});

test("getDemoDropsPollDelayMs selects 2s when replenishing, 10s steady-state, and 5s on error with retryAfterSecs floor", () => {
  assert.equal(getDemoDropsPollDelayMs(0, false), 2_000);
  assert.equal(getDemoDropsPollDelayMs(1, false), 2_000);
  assert.equal(getDemoDropsPollDelayMs(2, false), 10_000);
  assert.equal(getDemoDropsPollDelayMs(2, true), 5_000);
  assert.equal(getDemoDropsPollDelayMs(0, true), 5_000);
  assert.equal(getDemoDropsPollDelayMs(0, true, 12), 12_000);
  assert.equal(getDemoDropsPollDelayMs(2, true, 2), 5_000);
  assert.equal(getDemoDropsPollDelayMs(2, false, 15), 15_000);
  assert.equal(getDemoDropsPollDelayMs(0, true, null), 5_000);
});
