-- Absence of a row keeps Studio prediction entirely on the site.
CREATE TABLE IF NOT EXISTS studio_completion_provider (
    site_id TEXT PRIMARY KEY REFERENCES site_config(site_id),
    model TEXT NOT NULL,
    provider_json TEXT,
    key_ciphertext TEXT NOT NULL,
    key_nonce TEXT NOT NULL
);
