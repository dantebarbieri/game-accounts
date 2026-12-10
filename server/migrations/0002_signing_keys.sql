CREATE TABLE signing_keys (
    kid text PRIMARY KEY,
    public_key bytea NOT NULL CHECK (octet_length(public_key) = 32),
    state text NOT NULL CHECK (state IN ('published', 'current', 'retiring', 'removed')),
    published_at timestamptz NOT NULL,
    activated_at timestamptz,
    retire_at timestamptz,
    removed_at timestamptz,
    slot text CHECK (slot IN ('current', 'next'))
);

CREATE UNIQUE INDEX one_current_signing_key
    ON signing_keys (state) WHERE state = 'current';
CREATE UNIQUE INDEX one_key_per_slot
    ON signing_keys (slot) WHERE slot IS NOT NULL;

CREATE TABLE session_signing_keys (
    session_id uuid NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    kid text NOT NULL REFERENCES signing_keys (kid),
    first_signed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (session_id, kid)
);

CREATE INDEX sessions_by_signing_key ON session_signing_keys (kid, session_id);
