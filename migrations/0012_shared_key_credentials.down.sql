-- Re-adding the constraint fails while a shared key still carries a
-- credential; switch those keys to auth_scheme none (or clear their
-- credential) before rolling back.
ALTER TABLE provider_keys
  ADD CONSTRAINT provider_keys_owner_none
  CHECK (owner_id IS NOT NULL OR auth_scheme = 'none');