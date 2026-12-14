-- Private per-account activity feed. Unlike `events` (an SSE delivery queue),
-- rows here are durable and only ever read by their owner.
CREATE TABLE activity(
 id bigserial PRIMARY KEY, account_id uuid NOT NULL REFERENCES accounts,
 kind text NOT NULL, other_account uuid REFERENCES accounts, game_id text REFERENCES games,
 history_id uuid, payload jsonb NOT NULL DEFAULT '{}'::jsonb,
 created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX activity_feed ON activity(account_id,id DESC);
CREATE UNIQUE INDEX one_game_finished_activity ON activity(account_id,history_id) WHERE kind='game_finished';

-- One row per finished or abandoned game, keyed like `matches`.
CREATE TABLE history_games(
 id uuid PRIMARY KEY, game_id text NOT NULL REFERENCES games, local_ref uuid NOT NULL,
 match_id uuid REFERENCES matches, source text NOT NULL CHECK(source IN ('report','match')),
 started_at timestamptz, ended_at timestamptz NOT NULL,
 duration_secs bigint NOT NULL CHECK(duration_secs>=0), moves bigint NOT NULL CHECK(moves>=0),
 end_kind text NOT NULL CHECK(end_kind IN ('completed','abandoned')),
 rated boolean NOT NULL, pool text NOT NULL DEFAULT '', variant text NOT NULL DEFAULT '',
 rules_version text NOT NULL, engine_build text NOT NULL DEFAULT '',
 score_order text CHECK(score_order IN ('asc','desc')),
 replay jsonb NOT NULL, metadata jsonb NOT NULL DEFAULT '{}'::jsonb,
 report_sha256 bytea, received_at timestamptz NOT NULL DEFAULT now(),
 UNIQUE(game_id,local_ref)
);
CREATE TABLE history_players(
 history_id uuid NOT NULL REFERENCES history_games ON DELETE CASCADE, seat integer NOT NULL,
 account_id uuid REFERENCES accounts,
 kind text NOT NULL CHECK(kind IN ('full','guest','anonymous','bot')),
 display_name text, bot_strategy text, bot_version text, bot_difficulty text,
 place integer, result text NOT NULL CHECK(result IN ('win','loss','draw','none')),
 end_kind text NOT NULL CHECK(end_kind IN ('completed','forfeit','opponent_forfeit','abandoned')),
 score double precision, scores jsonb NOT NULL DEFAULT '{}'::jsonb, side text,
 PRIMARY KEY(history_id,seat)
);
CREATE INDEX history_players_account ON history_players(account_id) WHERE account_id IS NOT NULL;

-- Denormalized, owner-only rows that serve filtering and keyset pagination.
CREATE TABLE history_entries(
 account_id uuid NOT NULL REFERENCES accounts, history_id uuid NOT NULL REFERENCES history_games ON DELETE CASCADE,
 game_id text NOT NULL, seat integer NOT NULL, ended_at timestamptz NOT NULL,
 result text NOT NULL, end_kind text NOT NULL, place integer, score double precision,
 scores jsonb NOT NULL DEFAULT '{}'::jsonb, rated boolean NOT NULL, duration_secs bigint NOT NULL,
 opponents uuid[] NOT NULL DEFAULT '{}', bot_strategies text[] NOT NULL DEFAULT '{}',
 bot_difficulties text[] NOT NULL DEFAULT '{}', has_bot boolean NOT NULL, has_human boolean NOT NULL,
 facets jsonb NOT NULL DEFAULT '{}'::jsonb,
 PRIMARY KEY(account_id,history_id)
);
CREATE INDEX history_by_time ON history_entries(account_id,ended_at DESC,history_id DESC);
CREATE INDEX history_by_game ON history_entries(account_id,game_id,ended_at DESC,history_id DESC);
CREATE INDEX history_by_duration ON history_entries(account_id,duration_secs,history_id);
CREATE INDEX history_by_score ON history_entries(account_id,score,history_id) WHERE score IS NOT NULL;
CREATE INDEX history_opponents ON history_entries USING gin(opponents);
CREATE INDEX history_facets ON history_entries USING gin(facets jsonb_path_ops);
