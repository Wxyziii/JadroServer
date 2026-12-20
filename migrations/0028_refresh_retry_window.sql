-- When a refresh token was rotated. A repeat within a short window is a lost reply, not theft.
ALTER TABLE identity_spent_refresh ADD COLUMN spent_at INTEGER;
