import test from "node:test";
import assert from "node:assert/strict";
import type { ZipEntryMeta } from "./api-client.ts";
import { filterZipEntries, formatShortHash } from "./zip-filter.ts";

test("formatShortHash abbreviates 64-char SHA-256 digests cleanly", () => {
  assert.equal(
    formatShortHash("9f4c1234567890abcdef1234567890abcdef1234567890abcdef1234567828a1"),
    "9f4c...28a1"
  );
  assert.equal(formatShortHash("abcd"), "abcd");
});

test("filterZipEntries matches paths case-insensitively and handles 5,000 entries under 100 ms", () => {
  const entries: ZipEntryMeta[] = Array.from({ length: 5_000 }, (_, index) => ({
    path:
      index === 4_321
        ? "02_3D_Renders/Hero_Key_4K.png"
        : `assets/bundle_${String(index).padStart(4, "0")}/texture_${index}.png`,
    size_bytes: 1024 + index,
    sha256: `${index.toString(16).padStart(4, "0")}${"a".repeat(60)}`,
  }));

  const all = filterZipEntries(entries, "   ");
  assert.equal(all.length, 5_000);

  const startMs = performance.now();
  const filtered = filterZipEntries(entries, "hero_key_4k");
  const elapsedMs = performance.now() - startMs;

  assert.equal(filtered.length, 1);
  assert.equal(filtered[0]?.path, "02_3D_Renders/Hero_Key_4K.png");
  assert.ok(
    elapsedMs < 100,
    `Expected 5,000-entry filter to finish in < 100 ms, took ${elapsedMs.toFixed(2)} ms`
  );

  const empty = filterZipEntries(entries, "nonexistent-archive-member");
  assert.equal(empty.length, 0);
});
