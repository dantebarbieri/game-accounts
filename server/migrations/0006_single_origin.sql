-- One address for every game (docs/single-origin.md). A passkey only works on the
-- host that created it. The default keeps the previous release's inserts correct.
-- Safe to run twice, because a rollback removes this migration's record.
ALTER TABLE passkeys ADD COLUMN IF NOT EXISTS rp_id text NOT NULL DEFAULT 'accounts.danteb.com';

-- At most one unused link per account. A used or replaced link is gone.
CREATE TABLE IF NOT EXISTS recovery_links(
 account_id uuid PRIMARY KEY REFERENCES accounts ON DELETE CASCADE,
 token_hash bytea NOT NULL UNIQUE,
 expires_at timestamptz NOT NULL,
 created_at timestamptz NOT NULL DEFAULT now()
);
