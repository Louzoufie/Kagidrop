-- Story 3.2: Singleton `telemetry_counters` table (`AD-9`, `AD-10`).
-- Persists non-rebalance dashboard KPIs across 7-day `drops` TTL purges.

CREATE TABLE IF NOT EXISTS telemetry_counters (
    id                       INTEGER PRIMARY KEY CHECK (id = 1),
    cumulative_lsp_fees_base TEXT NOT NULL DEFAULT '0',
    settled_drops_count      INTEGER NOT NULL DEFAULT 0,
    auto_refunds_count       INTEGER NOT NULL DEFAULT 0,
    last_rebalance_unix      INTEGER,
    last_rebalance_status    TEXT NOT NULL DEFAULT 'Idle',
    updated_at               INTEGER NOT NULL
);

INSERT OR IGNORE INTO telemetry_counters (id, updated_at) VALUES (1, unixepoch());
