-- A shared key may carry its own credential. Sharing a key hands every account
-- the operator's upstream credential; it does not remove the credential the
-- provider requires. Ownership stays NULL, so the key is still shared, and the
-- credential-shape constraints apply exactly as they do to a personal key.
ALTER TABLE provider_keys
  DROP CONSTRAINT IF EXISTS provider_keys_owner_none;