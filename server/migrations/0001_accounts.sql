CREATE EXTENSION IF NOT EXISTS citext;
CREATE TABLE accounts (
 id uuid PRIMARY KEY, kind text NOT NULL CHECK(kind IN ('guest','full','legacy_unclaimed','bot')),
 name citext NOT NULL UNIQUE, name_changed_at timestamptz, flag text,
 is_owner boolean NOT NULL DEFAULT false, status text NOT NULL DEFAULT 'active'
 CHECK(status IN ('active','suspended','deleted','retired')),
 appear_offline boolean NOT NULL DEFAULT false,
 created_at timestamptz NOT NULL DEFAULT now(), last_seen_at timestamptz NOT NULL DEFAULT now(),
 deleted_at timestamptz
);
CREATE TABLE held_names(name citext PRIMARY KEY, account_id uuid NOT NULL REFERENCES accounts, until_at timestamptz NOT NULL);
CREATE TABLE games (
 id text PRIMARY KEY, display_name text NOT NULL, origin text NOT NULL UNIQUE,
 credential_hash bytea NOT NULL UNIQUE, accepting_new boolean NOT NULL DEFAULT true,
 min_duration_secs integer NOT NULL DEFAULT 60, min_moves integer NOT NULL DEFAULT 2
);
CREATE TABLE sessions(
 id uuid PRIMARY KEY, account_id uuid NOT NULL REFERENCES accounts, family_id uuid NOT NULL UNIQUE,
 reauth_at timestamptz, reauth_method text, signing_kid text,
 created_at timestamptz NOT NULL DEFAULT now(), last_used_at timestamptz NOT NULL DEFAULT now(),
 expires_at timestamptz NOT NULL, revoked_at timestamptz
);
CREATE TABLE refresh_tokens(
 token_hash bytea PRIMARY KEY, session_id uuid NOT NULL REFERENCES sessions ON DELETE CASCADE,
 generation integer NOT NULL, rotated_at timestamptz, created_at timestamptz NOT NULL DEFAULT now(),
 UNIQUE(session_id,generation)
);
CREATE TABLE revocations(
 seq bigserial PRIMARY KEY, kind text NOT NULL, subject text NOT NULL,
 until timestamptz, created_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE passkeys(
 cred_id bytea PRIMARY KEY, account_id uuid NOT NULL REFERENCES accounts ON DELETE CASCADE,
 passkey jsonb NOT NULL, label text NOT NULL DEFAULT 'Passkey',
 created_at timestamptz NOT NULL DEFAULT now(), last_used_at timestamptz
);
CREATE TABLE oauth_identities(
 provider text NOT NULL, subject text NOT NULL, account_id uuid NOT NULL REFERENCES accounts,
 created_at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY(provider,subject)
);
CREATE TABLE auth_flows(
 id uuid PRIMARY KEY, op text NOT NULL, account_id uuid REFERENCES accounts,
 session_id uuid REFERENCES sessions ON DELETE CASCADE,
 browser_binding_hash bytea NOT NULL, pkce_verifier text NOT NULL, oidc_nonce text NOT NULL,
 return_to text NOT NULL, legacy_user_id uuid, provider text,
 ceremony jsonb, expires_at timestamptz NOT NULL, consumed_at timestamptz
);
CREATE TABLE friendships(
 a uuid REFERENCES accounts, b uuid REFERENCES accounts,
 status text NOT NULL CHECK(status IN ('pending','accepted')), requested_by uuid NOT NULL,
 created_at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY(a,b), CHECK(a<b)
);
CREATE TABLE blocks(
 blocker uuid REFERENCES accounts, blocked uuid REFERENCES accounts,
 created_at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY(blocker,blocked), CHECK(blocker<>blocked)
);
CREATE TABLE bot_profiles(
 account_id uuid PRIMARY KEY REFERENCES accounts, game_id text NOT NULL REFERENCES games,
 strategy text NOT NULL, strategy_version text NOT NULL, description text NOT NULL,
 UNIQUE(game_id,strategy)
);
CREATE TABLE calibrations(
 id uuid PRIMARY KEY, pool text NOT NULL, run_at timestamptz NOT NULL, games integer NOT NULL,
 seeds jsonb NOT NULL, engine_build text NOT NULL, results jsonb NOT NULL,
 status text NOT NULL, imported_by uuid
);
CREATE TABLE matches(
 id uuid PRIMARY KEY, game_id text NOT NULL REFERENCES games, local_ref uuid NOT NULL,
 pool text NOT NULL, rules_version text NOT NULL, source text NOT NULL, request_id uuid,
 time_control jsonb NOT NULL, open_payload jsonb NOT NULL, open_eligibility jsonb NOT NULL,
 room_code text NOT NULL, opened_at timestamptz NOT NULL DEFAULT now(),
 status text NOT NULL DEFAULT 'open' CHECK(status IN ('open','finished','void')), void_reason text,
 UNIQUE(game_id,local_ref)
);
CREATE UNIQUE INDEX one_room_per_request ON matches(game_id,request_id) WHERE request_id IS NOT NULL;
CREATE TABLE match_players(
 match_id uuid REFERENCES matches, seat integer NOT NULL, account_id uuid NOT NULL REFERENCES accounts,
 bot_at_open boolean NOT NULL, rated boolean NOT NULL, PRIMARY KEY(match_id,seat)
);
CREATE UNIQUE INDEX one_human_seat ON match_players(match_id,account_id) WHERE NOT bot_at_open;
CREATE TABLE match_seat_outcomes(
 match_id uuid REFERENCES matches, seat integer NOT NULL, kind text NOT NULL,
 locked_place integer, at timestamptz NOT NULL, received_at timestamptz NOT NULL DEFAULT now(),
 PRIMARY KEY(match_id,seat), FOREIGN KEY(match_id,seat) REFERENCES match_players
);
CREATE TABLE match_results(
 match_id uuid PRIMARY KEY REFERENCES matches, payload jsonb NOT NULL, payload_sha256 bytea NOT NULL,
 synthesized boolean NOT NULL, rated boolean NOT NULL, eligibility jsonb NOT NULL,
 received_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE rating_events(
 seq bigserial PRIMARY KEY, pool text NOT NULL, match_id uuid NOT NULL UNIQUE REFERENCES matches,
 algo text NOT NULL, algo_version text NOT NULL, config jsonb NOT NULL, players jsonb NOT NULL,
 applied_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE ratings(
 account_id uuid REFERENCES accounts, pool text NOT NULL, algo text NOT NULL,
 r double precision NOT NULL, rd double precision NOT NULL, vol double precision,
 games integer NOT NULL DEFAULT 0, last_rated_at timestamptz, fixed boolean NOT NULL DEFAULT false,
 calibration_id uuid REFERENCES calibrations, PRIMARY KEY(account_id,pool)
);
CREATE TABLE pandemic_opponents(
 pool text NOT NULL, difficulty text NOT NULL, players integer NOT NULL,
 r double precision NOT NULL, rd double precision NOT NULL, calibration_id uuid REFERENCES calibrations,
 PRIMARY KEY(pool,difficulty,players)
);
CREATE TABLE game_stats(
 account_id uuid REFERENCES accounts, game_id text REFERENCES games, key text NOT NULL,
 value jsonb NOT NULL, PRIMARY KEY(account_id,game_id,key)
);
CREATE TABLE match_turns(
 match_id uuid PRIMARY KEY REFERENCES matches, rev bigint NOT NULL, to_move integer[] NOT NULL,
 deadline timestamptz, updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE push_subscriptions(
 id uuid PRIMARY KEY, account_id uuid NOT NULL REFERENCES accounts ON DELETE CASCADE,
 endpoint text NOT NULL UNIQUE, p256dh text NOT NULL, auth text NOT NULL,
 games text[] NOT NULL, failures integer NOT NULL DEFAULT 0,
 created_at timestamptz NOT NULL DEFAULT now(), last_ok_at timestamptz
);
CREATE TABLE push_deliveries(
 subscription_id uuid REFERENCES push_subscriptions ON DELETE CASCADE, match_id uuid REFERENCES matches,
 turn_rev bigint NOT NULL, kind text NOT NULL, PRIMARY KEY(subscription_id,match_id,turn_rev,kind)
);
CREATE TABLE reports(
 id uuid PRIMARY KEY, reporter uuid REFERENCES accounts, target uuid REFERENCES accounts,
 reason text NOT NULL, context jsonb NOT NULL, created_at timestamptz NOT NULL DEFAULT now(),
 resolved_at timestamptz, resolution text
);
CREATE TABLE sanctions(
 id uuid PRIMARY KEY, account_id uuid REFERENCES accounts, kind text NOT NULL, reason text NOT NULL,
 until timestamptz, created_by uuid REFERENCES accounts,
 created_at timestamptz NOT NULL DEFAULT now(), lifted_at timestamptz
);
CREATE TABLE audit_log(
 id bigserial PRIMARY KEY, actor uuid, action text NOT NULL, target text,
 data jsonb NOT NULL, at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE invites(
 id uuid PRIMARY KEY, from_account uuid REFERENCES accounts, to_account uuid REFERENCES accounts,
 game_id text REFERENCES games, room_code text NOT NULL, expires_at timestamptz NOT NULL
);
CREATE TABLE events(
 seq bigserial PRIMARY KEY, account_id uuid REFERENCES accounts, game_id text REFERENCES games,
 kind text NOT NULL, payload jsonb NOT NULL, created_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE rate_limits(
 bucket text NOT NULL, subject bytea NOT NULL, window_at timestamptz NOT NULL,
 count integer NOT NULL, PRIMARY KEY(bucket,subject,window_at)
);
CREATE INDEX open_matches ON matches(game_id,opened_at) WHERE status='open';
CREATE INDEX account_matches ON match_players(account_id);
CREATE INDEX account_events ON events(account_id,seq);
CREATE TABLE presence(
 account_id uuid REFERENCES accounts, game_id text REFERENCES games, state text NOT NULL,
 room_code text, updated_at timestamptz NOT NULL, PRIMARY KEY(account_id,game_id)
);
CREATE FUNCTION reject_bot_identity_use() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE column_name text; account uuid;
BEGIN
 FOREACH column_name IN ARRAY TG_ARGV LOOP
  account := (to_jsonb(NEW)->>column_name)::uuid;
  IF EXISTS(SELECT 1 FROM accounts WHERE id=account AND kind='bot') THEN
   RAISE EXCEPTION 'bot accounts cannot use identity or social features' USING ERRCODE='23514';
  END IF;
 END LOOP;
 RETURN NEW;
END;
$$;
CREATE TRIGGER human_sessions BEFORE INSERT OR UPDATE ON sessions FOR EACH ROW EXECUTE FUNCTION reject_bot_identity_use('account_id');
CREATE TRIGGER human_passkeys BEFORE INSERT OR UPDATE ON passkeys FOR EACH ROW EXECUTE FUNCTION reject_bot_identity_use('account_id');
CREATE TRIGGER human_oauth BEFORE INSERT OR UPDATE ON oauth_identities FOR EACH ROW EXECUTE FUNCTION reject_bot_identity_use('account_id');
CREATE TRIGGER human_friendships BEFORE INSERT OR UPDATE ON friendships FOR EACH ROW EXECUTE FUNCTION reject_bot_identity_use('a','b');
CREATE TRIGGER human_blocks BEFORE INSERT OR UPDATE ON blocks FOR EACH ROW EXECUTE FUNCTION reject_bot_identity_use('blocker','blocked');
CREATE TRIGGER human_reports BEFORE INSERT OR UPDATE ON reports FOR EACH ROW EXECUTE FUNCTION reject_bot_identity_use('reporter','target');
CREATE TRIGGER human_invites BEFORE INSERT OR UPDATE ON invites FOR EACH ROW EXECUTE FUNCTION reject_bot_identity_use('from_account','to_account');
CREATE TRIGGER human_presence BEFORE INSERT OR UPDATE ON presence FOR EACH ROW EXECUTE FUNCTION reject_bot_identity_use('account_id');
