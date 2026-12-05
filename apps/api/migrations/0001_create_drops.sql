-- Story 2.2: Initial `drops` table schema (`AD-6`, `AD-7`, `AD-10`, `NFR-4`).
-- Never stores `#s` (`salt_b64url`) or unrevealed `K` preimage bytes.

CREATE TABLE IF NOT EXISTS drops (
    drop_id               TEXT PRIMARY KEY,
    is_demo               INTEGER NOT NULL DEFAULT 0,
    status                TEXT NOT NULL CHECK (status IN ('Pending','Held','Settled','Cancelled','Expired')),
    payment_hash          TEXT NOT NULL UNIQUE,
    hold_invoice          TEXT NOT NULL,
    seller_token_hash     TEXT NOT NULL,
    net_udt_base          TEXT NOT NULL,
    fee_base              TEXT NOT NULL,
    buyer_total_base      TEXT NOT NULL,
    manifest_json         TEXT NOT NULL,
    preview_object_key    TEXT NOT NULL,
    preview_content_type  TEXT NOT NULL,
    ciphertext_object_key TEXT NOT NULL,
    settled_preimage_hex  TEXT,
    expiry_unix           INTEGER NOT NULL,
    created_at            INTEGER NOT NULL,
    updated_at            INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_drops_active ON drops(status, expiry_unix);
CREATE INDEX IF NOT EXISTS idx_drops_created_ttl ON drops(created_at);
