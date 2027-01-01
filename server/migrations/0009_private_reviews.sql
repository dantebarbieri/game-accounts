-- Browser estimates belong to the owner's history only. Never use for ratings.
ALTER TABLE history_entries ADD COLUMN review jsonb;
CREATE INDEX history_review_recent ON history_entries(account_id, game_id, ended_at DESC)
    WHERE review IS NOT NULL;
