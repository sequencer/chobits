-- Grants identify a specific revision of the saved credential.
ALTER TABLE user_secrets ADD COLUMN version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0);
ALTER TABLE secret_leases ADD COLUMN secret_version INTEGER NOT NULL DEFAULT 1 CHECK (secret_version > 0);
