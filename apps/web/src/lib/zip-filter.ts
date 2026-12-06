/**
 * High-speed client-side ZIP entry filtering (`<= 5,000` entries in `< 100 ms`)
 * and abbreviated SHA-256 digest formatting.
 */

import type { ZipEntryMeta } from "./api-client.ts";

/**
 * Filters verified archive entries by case-insensitive path substring.
 */
export function filterZipEntries(
  entries: readonly ZipEntryMeta[],
  query: string
): ZipEntryMeta[] {
  const normalized = query.trim().toLowerCase();
  if (normalized.length === 0) {
    return [...entries];
  }

  const matches: ZipEntryMeta[] = [];
  for (let i = 0; i < entries.length; i += 1) {
    const entry = entries[i];
    if (entry.path.toLowerCase().includes(normalized)) {
      matches.push(entry);
    }
  }
  return matches;
}

/**
 * Abbreviates a 64-character SHA-256 digest to `9f4c...28a1` for compact tabular display.
 */
export function formatShortHash(sha256Hex: string): string {
  if (sha256Hex.length <= 10) {
    return sha256Hex;
  }
  return `${sha256Hex.slice(0, 4)}...${sha256Hex.slice(-4)}`;
}
