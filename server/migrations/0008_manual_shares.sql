-- Two kinds of link to a game scored by hand (docs/manual-games.md).
-- View-only: each player has their own, like a replay link (docs/replay-links.md).
CREATE TABLE manual_shares(
 history_id uuid NOT NULL REFERENCES manual_games ON DELETE CASCADE,
 account_id uuid NOT NULL REFERENCES accounts,
 token text NOT NULL UNIQUE,
 created_at timestamptz NOT NULL DEFAULT now(),
 PRIMARY KEY(history_id,account_id)
);
CREATE INDEX manual_shares_account ON manual_shares(account_id);

-- Claimable: one link for the whole table, where each player picks their seat.
-- Only its hash is stored, like the links for a single seat.
ALTER TABLE manual_games
 ADD COLUMN claim_hash bytea UNIQUE,
 ADD COLUMN claim_expires_at timestamptz,
 ADD CONSTRAINT manual_games_claim_check CHECK((claim_hash IS NULL)=(claim_expires_at IS NULL));
