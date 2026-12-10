CREATE TABLE skyjo_legacy_import (
 singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
 opened_at timestamptz NOT NULL DEFAULT now(),
 closes_at timestamptz NOT NULL DEFAULT now()+interval '90 days'
);
CREATE TABLE skyjo_legacy_users (
 legacy_user_id uuid PRIMARY KEY,
 account_id uuid NOT NULL UNIQUE REFERENCES accounts,
 legacy_username text NOT NULL UNIQUE,
 password_hash text,
 needs_rename boolean NOT NULL DEFAULT false,
 claimed_at timestamptz CHECK(claimed_at IS NULL OR password_hash IS NULL),
 failed_attempts integer NOT NULL DEFAULT 0 CHECK(failed_attempts>=0),
 locked_until timestamptz,
 imported_at timestamptz NOT NULL DEFAULT now()
);
CREATE SEQUENCE skyjo_legacy_names;
ALTER TABLE auth_flows ADD COLUMN claim_name text;
ALTER TABLE auth_flows ADD CONSTRAINT legacy_claim_reference
 FOREIGN KEY(legacy_user_id) REFERENCES skyjo_legacy_users(legacy_user_id);
CREATE INDEX pending_claim_browser ON auth_flows(browser_binding_hash)
 WHERE op='claim' AND consumed_at IS NULL;

CREATE FUNCTION immutable_skyjo_mapping() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='DELETE' THEN
  RAISE EXCEPTION 'legacy mappings are immutable' USING ERRCODE='23514';
 END IF;
 IF NEW.legacy_user_id IS DISTINCT FROM OLD.legacy_user_id
    OR NEW.account_id IS DISTINCT FROM OLD.account_id
    OR NEW.legacy_username IS DISTINCT FROM OLD.legacy_username THEN
  RAISE EXCEPTION 'legacy mappings are immutable' USING ERRCODE='23514';
 END IF;
 RETURN NEW;
END;
$$;
CREATE TRIGGER immutable_skyjo_mapping BEFORE UPDATE OR DELETE ON skyjo_legacy_users
 FOR EACH ROW EXECUTE FUNCTION immutable_skyjo_mapping();
