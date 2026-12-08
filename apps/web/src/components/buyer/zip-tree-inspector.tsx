"use client";

import { useEffect, useId, useMemo, useRef, useState } from "react";
import { Search } from "lucide-react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import { SecondaryButton } from "@/components/ui/primitives";
import type { ZipEntryMeta } from "@/lib/api-client";
import { formatFileSize } from "@/lib/file-validation";
import { filterZipEntries, formatShortHash } from "@/lib/zip-filter";

const MAX_VISIBLE_ZIP_ROWS = 200;

export interface ZipTreeInspectorProps {
  entries: readonly ZipEntryMeta[];
  totalCount: number;
}

/**
 * Client-side searchable semantic ZIP archive inspector (`<= 5,000` entries in `< 100 ms`),
 * with keyboard-scrollable table region and debounced polite match announcements.
 */
export function ZipTreeInspector({
  entries,
  totalCount,
}: ZipTreeInspectorProps) {
  const { announce } = useLiveAnnouncer();
  const searchInputId = useId();
  const captionId = useId();
  const [query, setQuery] = useState("");
  const [showAllRows, setShowAllRows] = useState(false);
  const didMountRef = useRef(false);

  const filteredEntries = useMemo(
    () => filterZipEntries(entries, query),
    [entries, query]
  );

  const visibleEntries =
    showAllRows || filteredEntries.length <= MAX_VISIBLE_ZIP_ROWS
      ? filteredEntries
      : filteredEntries.slice(0, MAX_VISIBLE_ZIP_ROWS);

  const hasHiddenMatches = filteredEntries.length > visibleEntries.length;

  useEffect(() => {
    setShowAllRows(false);
  }, [entries]);

  useEffect(() => {
    if (!didMountRef.current) {
      didMountRef.current = true;
      return;
    }

    const timer = window.setTimeout(() => {
      announce(
        filteredEntries.length === 0
          ? "No matching archive entries"
          : `Showing ${visibleEntries.length} of ${filteredEntries.length} matching files (${totalCount} total)`
      );
    }, 250);

    return () => window.clearTimeout(timer);
  }, [filteredEntries.length, query, totalCount, visibleEntries.length, announce]);

  return (
    <div
      data-testid="zip-tree-inspector"
      className="overflow-hidden rounded-[8px] border border-border-hairline bg-bg-deep"
    >
      <div className="flex flex-col gap-2 border-b border-border-hairline bg-bg-surface p-3 sm:flex-row sm:items-center sm:justify-between sm:gap-3">
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <label
            htmlFor={searchInputId}
            className="shrink-0 text-[12px] font-medium text-text-secondary"
          >
            Search files
          </label>
          <div className="relative min-w-0 flex-1">
            <Search
              size={14}
              strokeWidth={1.5}
              className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-text-muted"
              aria-hidden="true"
            />
            <input
              id={searchInputId}
              data-testid="zip-filter-input"
              type="search"
              autoComplete="off"
              spellCheck={false}
              value={query}
              onChange={(event) => {
                setQuery(event.target.value);
                setShowAllRows(false);
              }}
              placeholder="Filter by path"
              className="min-h-[44px] w-full rounded-[8px] border border-border-strong bg-bg-deep py-2 pr-3 pl-9 text-[16px] text-text-primary placeholder:text-text-muted md:min-h-[36px] md:text-[13px]"
            />
          </div>
        </div>

        <span className="shrink-0 font-mono text-[12px] text-text-secondary">
          {visibleEntries.length < filteredEntries.length
            ? `${visibleEntries.length} of ${filteredEntries.length} matched (${totalCount} total)`
            : `${filteredEntries.length} / ${totalCount} matching`}
        </span>
      </div>

      <div
        tabIndex={0}
        role="region"
        aria-labelledby={captionId}
        className="max-h-[360px] overflow-auto focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-focus-ring"
      >
        <table className="w-full border-separate border-spacing-0 text-left text-[13px]">
          <caption id={captionId} className="visually-hidden">
            Verified archive file entries with byte sizes and SHA-256 digests
          </caption>
          <thead className="sticky top-0 z-10 bg-bg-surface">
            <tr className="text-[12px] font-medium text-text-secondary">
              <th
                scope="col"
                className="border-b border-border-hairline px-4 py-3 font-medium"
              >
                Entry Path
              </th>
              <th
                scope="col"
                className="border-b border-border-hairline px-4 py-3 text-right font-medium"
              >
                Size
              </th>
              <th
                scope="col"
                className="border-b border-border-hairline px-4 py-3 text-right font-medium"
              >
                SHA-256
              </th>
            </tr>
          </thead>
          <tbody>
            {visibleEntries.length === 0 ? (
              <tr>
                <td
                  colSpan={3}
                  className="px-4 py-8 text-center text-[13px] text-text-secondary"
                >
                  No matching archive entries
                </td>
              </tr>
            ) : (
              visibleEntries.map((entry, index) => (
                <tr
                  key={`${entry.path}-${index}`}
                  className="transition-colors motion-reduce:transition-none hover:bg-bg-surface/60"
                >
                  <td className="border-b border-border-hairline px-4 py-2 font-mono text-[13px] whitespace-nowrap text-text-primary">
                    {entry.path}
                  </td>
                  <td className="border-b border-border-hairline px-4 py-2 text-right font-mono text-[12px] whitespace-nowrap text-text-secondary">
                    {formatFileSize(entry.size_bytes)}
                  </td>
                  <td
                    className="border-b border-border-hairline px-4 py-2 text-right font-mono text-[12px] whitespace-nowrap text-text-muted"
                    title={entry.sha256}
                  >
                    {formatShortHash(entry.sha256)}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>

      {hasHiddenMatches ? (
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border-hairline bg-bg-surface px-4 py-2 text-[12px] text-text-secondary">
          <span>
            Showing first {visibleEntries.length} of {filteredEntries.length} matching entries
          </span>
          <SecondaryButton onClick={() => setShowAllRows(true)}>
            Show all {filteredEntries.length}
          </SecondaryButton>
        </div>
      ) : null}
    </div>
  );
}
