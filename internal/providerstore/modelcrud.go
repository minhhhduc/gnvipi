package providerstore

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
)

// ErrKeyModelNotFound means the model row a move or delete names does not exist
// in the caller's scope.
var ErrKeyModelNotFound = errors.New("providerstore: key model not found")

// UpsertKeyModel writes one model onto key.
//
// fromKeyID and fromAlias name the row being edited. When fromKeyID differs
// from key.ID the row moves, which the schema permits only within one owner
// scope: the UPDATE is scoped by provider and owner, so a foreign source is
// simply not found. fromAlias defaults to the new alias, so a rename names the
// stored alias explicitly. An empty fromKeyID updates the model already on key,
// or inserts it.
func UpsertKeyModel(ctx context.Context, q Querier, key KeyRow, fromKeyID, fromAlias string, model KeyModel) error {
	alias := strings.TrimSpace(model.Alias)
	upstream := strings.TrimSpace(model.UpstreamModel)
	fallbacks, err := json.Marshal(model.Fallbacks)
	if err != nil {
		return fmt.Errorf("providerstore: encode fallbacks: %w", err)
	}
	if model.Fallbacks == nil {
		fallbacks = []byte(`[]`)
	}
	statuses, err := json.Marshal(model.FallbackStatuses)
	if err != nil {
		return fmt.Errorf("providerstore: encode fallback statuses: %w", err)
	}
	if model.FallbackStatuses == nil {
		statuses = []byte(`[]`)
	}
	row := KeyModelRow{
		KeyID:            key.ID,
		ProviderID:       key.ProviderID,
		OwnerID:          key.OwnerID,
		Alias:            alias,
		UpstreamModel:    upstream,
		Hidden:           model.Hidden,
		Fallbacks:        fallbacks,
		FallbackStatuses: statuses,
		AllowShadow:      model.AllowShadow,
		LegacyPosition:   model.LegacyPosition,
	}
	if err := ValidateKeyModelRow(row); err != nil {
		return err
	}

	if fromKeyID == "" {
		tag, err := q.Exec(ctx, `UPDATE key_models
			SET upstream_model = $2, hidden = $3, fallbacks = $4::jsonb,
			    fallback_statuses = $5::jsonb, allow_shadow = $6, legacy_position = $7
			WHERE key_id = $1::uuid AND alias = $8`,
			key.ID, upstream, model.Hidden, string(fallbacks), string(statuses),
			model.AllowShadow, model.LegacyPosition, alias)
		if err != nil {
			return keyModelConstraintError(err)
		}
		if tag.RowsAffected() == 1 {
			return nil
		}
		if _, err := q.Exec(ctx, `INSERT INTO key_models
			(key_id, provider_id, owner_id, alias, upstream_model, hidden,
			 fallbacks, fallback_statuses, allow_shadow, legacy_position)
			VALUES ($1::uuid, $2, NULLIF($3, '')::uuid, $4, $5, $6, $7::jsonb, $8::jsonb, $9, $10)`,
			key.ID, key.ProviderID, key.OwnerID, alias, upstream, model.Hidden,
			string(fallbacks), string(statuses), model.AllowShadow, model.LegacyPosition); err != nil {
			return keyModelConstraintError(err)
		}
		return nil
	}

	fromAlias = strings.TrimSpace(fromAlias)
	if fromAlias == "" {
		fromAlias = alias
	}
	tag, err := q.Exec(ctx, `UPDATE key_models
		SET key_id = $1::uuid, alias = $2, upstream_model = $3, hidden = $4, fallbacks = $5::jsonb,
		    fallback_statuses = $6::jsonb, allow_shadow = $7, legacy_position = $8
		WHERE key_id = $9::uuid AND alias = $10
		  AND provider_id = $11 AND owner_id IS NOT DISTINCT FROM NULLIF($12, '')::uuid`,
		key.ID, alias, upstream, model.Hidden, string(fallbacks), string(statuses),
		model.AllowShadow, model.LegacyPosition, fromKeyID, fromAlias, key.ProviderID, key.OwnerID)
	if err != nil {
		return keyModelConstraintError(err)
	}
	if tag.RowsAffected() == 0 {
		return ErrKeyModelNotFound
	}
	return nil
}

// DeleteKeyModel removes one alias from one key and reports whether a row was
// removed.
func DeleteKeyModel(ctx context.Context, q Querier, keyID, alias string) (bool, error) {
	tag, err := q.Exec(ctx, `DELETE FROM key_models WHERE key_id = $1::uuid AND alias = $2`,
		keyID, strings.TrimSpace(alias))
	if err != nil {
		return false, fmt.Errorf("providerstore: delete key model: %w", err)
	}
	return tag.RowsAffected() == 1, nil
}
