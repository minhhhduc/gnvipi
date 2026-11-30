-- Re-adding the owner-scoped index fails while two keys of one owner carry the
-- same alias; clear the duplicates first.
CREATE UNIQUE INDEX key_models_owned_alias_uq
  ON key_models(provider_id, owner_id, alias) WHERE owner_id IS NOT NULL;