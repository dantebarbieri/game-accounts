-- Turn reminders are chosen per game; invite alerts are their own choice.
ALTER TABLE push_subscriptions ADD COLUMN invites boolean NOT NULL DEFAULT false;
