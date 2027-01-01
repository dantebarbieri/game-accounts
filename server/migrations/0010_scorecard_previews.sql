-- The path a link preview service sees can read the summary only.
-- Give existing links a preview too, without changing their view tokens.
ALTER TABLE manual_shares ADD COLUMN preview_id uuid NOT NULL DEFAULT gen_random_uuid() UNIQUE;
