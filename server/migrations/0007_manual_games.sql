-- Games played in person and scored by hand (docs/manual-games.md). They are
-- unverified, never rated and have no replay. Each one is also a `history_games`
-- row with source 'manual', so history lists them next to verified games.
ALTER TABLE history_games DROP CONSTRAINT IF EXISTS history_games_source_check;
ALTER TABLE history_games ADD CONSTRAINT history_games_source_check CHECK(source IN ('report','match','manual'));

CREATE TABLE manual_games(
 history_id uuid PRIMARY KEY REFERENCES history_games ON DELETE CASCADE,
 recorder uuid NOT NULL REFERENCES accounts,
 client_id uuid NOT NULL,
 game_id text NOT NULL REFERENCES games,
 record jsonb NOT NULL,
 record_sha256 bytea NOT NULL,
 recorder_seat text,
 created_at timestamptz NOT NULL DEFAULT now(),
 updated_at timestamptz NOT NULL DEFAULT now(),
 UNIQUE(recorder,client_id)
);
CREATE INDEX manual_games_by_recorder ON manual_games(recorder,updated_at DESC,history_id DESC);

-- Seats claimed by other accounts, and their pending claim links. A seat that is
-- neither claimed nor offered has no row. Only the link's hash is stored.
CREATE TABLE manual_seats(
 history_id uuid NOT NULL REFERENCES manual_games ON DELETE CASCADE,
 seat_id text NOT NULL,
 account_id uuid REFERENCES accounts,
 claimed_at timestamptz,
 claim_hash bytea UNIQUE,
 claim_expires_at timestamptz,
 PRIMARY KEY(history_id,seat_id),
 UNIQUE(history_id,account_id),
 CHECK((account_id IS NULL)=(claimed_at IS NULL)),
 CHECK((claim_hash IS NULL)=(claim_expires_at IS NULL)),
 CHECK(account_id IS NULL OR claim_hash IS NULL)
);
CREATE INDEX manual_seats_account ON manual_seats(account_id) WHERE account_id IS NOT NULL;
