package providerstore

import (
	"context"
	"fmt"
)

// CopyKeyToOwner recreates key under ownerID with the same credential and
// model rows, then deletes the original. Ownership is part of the secret AAD
// and the schema forbids scope drift, so a share toggle must re-encrypt into a
// new row rather than UPDATE owner_id.
func CopyKeyToOwner(ctx context.Context, q Querier, key KeyRow, ownerID, name string, keyring *Keyring) (KeyRecord, error) {
	id, err := NewKeyID(ctx, q)
	if err != nil {
		return KeyRecord{}, err
	}
	next := KeyRow{
		ID:             id,
		ProviderID:     key.ProviderID,
		OwnerID:        ownerID,
		Name:           name,
		Enabled:        key.Enabled,
		AuthScheme:     key.AuthScheme,
		AuthHeaderName: key.AuthHeaderName,
		KeyEnv:         key.KeyEnv,
		KeyRef:         key.KeyRef,
	}
	patch := KeyPatch{}
	if key.HasSecret() {
		if keyring == nil {
			return KeyRecord{}, ErrMissingMasterKey
		}
		plaintext, err := keyring.Decrypt(key.SecretEnc, key.SecretNonce, key.ID, key.ScopeOwner(), key.AuthScheme, key.SecretKVer)
		if err != nil {
			return KeyRecord{}, err
		}
		patch.Secret = plaintext
	}
	scheme := key.AuthScheme
	patch.AuthScheme = &scheme
	if key.AuthScheme == SchemeHeader {
		header := key.AuthHeaderName
		patch.AuthHeaderName = &header
	}
	next, err = ApplyKeyPatch(next, patch, keyring)
	if err != nil {
		return KeyRecord{}, err
	}
	record, err := InsertProviderKey(ctx, q, next)
	if err != nil {
		return KeyRecord{}, err
	}
	models, err := ListKeyModels(ctx, q, key.ID)
	if err != nil {
		return KeyRecord{}, err
	}
	if err := ReplaceKeyModels(ctx, q, record.KeyRow, models); err != nil {
		return KeyRecord{}, fmt.Errorf("providerstore: move key models: %w", err)
	}
	if err := DeleteProviderKey(ctx, q, key.ProviderID, key.ID); err != nil {
		return KeyRecord{}, err
	}
	return record, nil
}
