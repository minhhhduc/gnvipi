-- Model aliases are unique per key, not per owner. The table's primary key
-- (key_id, alias) already enforces that, so dropping the owner-scoped index lets
-- one account's two keys carry the same alias without changing routing: the
-- key-aware resolver orders candidates per key deterministically.
DROP INDEX IF EXISTS key_models_owned_alias_uq;