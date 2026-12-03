package providerstore

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5"
)

func modelcrudProvider(t *testing.T, ctx context.Context, tx pgx.Tx, providerID string) {
	t.Helper()
	if _, err := tx.Exec(ctx,
		`INSERT INTO providers (id, name, protocol, base_url) VALUES ($1, $1, 'openai-chat', 'https://modelcrud.example/v1')`,
		providerID); err != nil {
		t.Fatalf("insert provider %s: %v", providerID, err)
	}
}

func modelcrudUser(t *testing.T, ctx context.Context, tx pgx.Tx, username string) string {
	t.Helper()
	var id string
	if err := tx.QueryRow(ctx,
		`INSERT INTO users (username, role, password_hash) VALUES ($1, 'user', 'x') RETURNING id::text`,
		username).Scan(&id); err != nil {
		t.Fatalf("insert user %s: %v", username, err)
	}
	return id
}

func modelcrudKey(t *testing.T, ctx context.Context, tx pgx.Tx, providerID, ownerID, name string) KeyRow {
	t.Helper()
	var id string
	if err := tx.QueryRow(ctx, `SELECT gen_random_uuid()::text`).Scan(&id); err != nil {
		t.Fatalf("generate key id: %v", err)
	}
	if _, err := tx.Exec(ctx,
		`INSERT INTO provider_keys (id, provider_id, owner_id, name, auth_scheme)
		 VALUES ($1::uuid, $2, NULLIF($3, '')::uuid, $4, 'none')`,
		id, providerID, ownerID, name); err != nil {
		t.Fatalf("insert key %s: %v", name, err)
	}
	return KeyRow{ID: id, ProviderID: providerID, OwnerID: ownerID, Name: name, Enabled: true, AuthScheme: SchemeNone}
}

func modelcrudModels(t *testing.T, ctx context.Context, tx pgx.Tx, key KeyRow) []KeyModel {
	t.Helper()
	models, err := ListKeyModels(ctx, tx, key.ID)
	if err != nil {
		t.Fatalf("list models of %s: %v", key.Name, err)
	}
	return models
}

// TestUpsertKeyModelMovesWithinAnOwnerScope pins the model/key mechanism: one
// model row belongs to one key, and writing the same alias onto another key of
// the same owner moves it instead of duplicating it.
func TestUpsertKeyModelMovesWithinAnOwnerScope(t *testing.T) {
	dsn := integrationDSN(t)
	integrationEnsureSchema(t, dsn)
	pool := integrationPool(t, dsn)
	ctx := t.Context()
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("begin transaction: %v", err)
	}
	defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback

	suffix := strings.ReplaceAll(integrationUUID(t, ctx, pool), "-", "")[:12]
	providerID := "mc-" + suffix
	modelcrudProvider(t, ctx, tx, providerID)
	owner := modelcrudUser(t, ctx, tx, "mc-owner-"+suffix)
	first := modelcrudKey(t, ctx, tx, providerID, owner, "first")
	second := modelcrudKey(t, ctx, tx, providerID, owner, "second")

	model := KeyModel{Alias: "m1", UpstreamModel: "up-one"}
	if err := UpsertKeyModel(ctx, tx, first, "", "", model); err != nil {
		t.Fatalf("insert model: %v", err)
	}
	if got := modelcrudModels(t, ctx, tx, first); len(got) != 1 || got[0].UpstreamModel != "up-one" {
		t.Fatalf("first key models = %+v, want the inserted model", got)
	}

	model.UpstreamModel = "up-moved"
	if err := UpsertKeyModel(ctx, tx, second, first.ID, "", model); err != nil {
		t.Fatalf("move model: %v", err)
	}
	if got := modelcrudModels(t, ctx, tx, first); len(got) != 0 {
		t.Fatalf("source key models = %+v, want the alias moved away", got)
	}
	if got := modelcrudModels(t, ctx, tx, second); len(got) != 1 || got[0].UpstreamModel != "up-moved" {
		t.Fatalf("target key models = %+v, want the moved model", got)
	}

	model.UpstreamModel = "up-updated"
	if err := UpsertKeyModel(ctx, tx, second, second.ID, "", model); err != nil {
		t.Fatalf("update model: %v", err)
	}
	if got := modelcrudModels(t, ctx, tx, second); len(got) != 1 || got[0].UpstreamModel != "up-updated" {
		t.Fatalf("updated models = %+v, want one updated row", got)
	}

	if err := UpsertKeyModel(ctx, tx, second, second.ID, "m1", KeyModel{Alias: "m2", UpstreamModel: "up-updated"}); err != nil {
		t.Fatalf("rename model: %v", err)
	}
	if got := modelcrudModels(t, ctx, tx, second); len(got) != 1 || got[0].Alias != "m2" {
		t.Fatalf("renamed models = %+v, want one m2 row", got)
	}

	if err := UpsertKeyModel(ctx, tx, second, "", "", KeyModel{Alias: "bad alias", UpstreamModel: "up"}); !errors.Is(err, ErrInvalidConfig) {
		t.Fatalf("invalid alias error = %v, want ErrInvalidConfig", err)
	}

	removed, err := DeleteKeyModel(ctx, tx, second.ID, "m2")
	if err != nil || !removed {
		t.Fatalf("delete model = %v, %v; want removed", removed, err)
	}
	if removed, err := DeleteKeyModel(ctx, tx, second.ID, "m2"); err != nil || removed {
		t.Fatalf("second delete = %v, %v; want no row removed", removed, err)
	}
}

// TestUpsertKeyModelKeepsOwnerScopesApart proves a move never crosses owners:
// the same alias on another owner's key is a separate model row.
func TestUpsertKeyModelKeepsOwnerScopesApart(t *testing.T) {
	dsn := integrationDSN(t)
	integrationEnsureSchema(t, dsn)
	pool := integrationPool(t, dsn)
	ctx := t.Context()
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("begin transaction: %v", err)
	}
	defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback

	suffix := strings.ReplaceAll(integrationUUID(t, ctx, pool), "-", "")[:12]
	providerID := "mc-" + suffix
	modelcrudProvider(t, ctx, tx, providerID)
	owner := modelcrudUser(t, ctx, tx, "mc-owner-"+suffix)
	other := modelcrudUser(t, ctx, tx, "mc-other-"+suffix)
	mine := modelcrudKey(t, ctx, tx, providerID, owner, "mine")
	theirs := modelcrudKey(t, ctx, tx, providerID, other, "theirs")

	model := KeyModel{Alias: "shared-name", UpstreamModel: "up"}
	if err := UpsertKeyModel(ctx, tx, mine, "", "", model); err != nil {
		t.Fatalf("insert own model: %v", err)
	}
	if err := UpsertKeyModel(ctx, tx, theirs, "", "", model); err != nil {
		t.Fatalf("insert other owner model: %v", err)
	}
	if got := modelcrudModels(t, ctx, tx, mine); len(got) != 1 {
		t.Fatalf("own models = %+v, want the alias to stay", got)
	}
	if got := modelcrudModels(t, ctx, tx, theirs); len(got) != 1 {
		t.Fatalf("other owner models = %+v, want an independent row", got)
	}
	// A move cannot pull a model across owner scopes.
	if err := UpsertKeyModel(ctx, tx, theirs, mine.ID, "", KeyModel{Alias: "shared-name", UpstreamModel: "hijack"}); !errors.Is(err, ErrKeyModelNotFound) {
		t.Fatalf("cross-owner move error = %v, want ErrKeyModelNotFound", err)
	}
	if got := modelcrudModels(t, ctx, tx, mine); len(got) != 1 || got[0].UpstreamModel != "up" {
		t.Fatalf("own models after refused move = %+v, want the original row", got)
	}
}

// TestUpsertKeyModelMovesBetweenSharedKeys keeps the shared scope movable too.
func TestUpsertKeyModelMovesBetweenSharedKeys(t *testing.T) {
	dsn := integrationDSN(t)
	integrationEnsureSchema(t, dsn)
	pool := integrationPool(t, dsn)
	ctx := t.Context()
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("begin transaction: %v", err)
	}
	defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback

	suffix := strings.ReplaceAll(integrationUUID(t, ctx, pool), "-", "")[:12]
	providerID := "mc-" + suffix
	modelcrudProvider(t, ctx, tx, providerID)
	first := modelcrudKey(t, ctx, tx, providerID, "", "shared-one")
	second := modelcrudKey(t, ctx, tx, providerID, "", "shared-two")

	model := KeyModel{Alias: "m1", UpstreamModel: "up"}
	if err := UpsertKeyModel(ctx, tx, first, "", "", model); err != nil {
		t.Fatalf("insert shared model: %v", err)
	}
	if err := UpsertKeyModel(ctx, tx, second, first.ID, "", model); err != nil {
		t.Fatalf("move shared model: %v", err)
	}
	if got := modelcrudModels(t, ctx, tx, first); len(got) != 0 {
		t.Fatalf("first shared key models = %+v, want moved away", got)
	}
	if got := modelcrudModels(t, ctx, tx, second); len(got) != 1 {
		t.Fatalf("second shared key models = %+v, want the model", got)
	}
	// Shared aliases stay provider-wide unique, unlike personal aliases.
	if err := UpsertKeyModel(ctx, tx, first, "", "", model); !errors.Is(err, ErrDuplicateSharedAlias) {
		t.Fatalf("shared alias collision error = %v, want ErrDuplicateSharedAlias", err)
	}
}

// TestCopyKeyToOwnerReencryptsAndMovesModels pins the share transition:
// ownership is part of the AAD, so the credential is re-encrypted into a new
// row and the model rows follow it.
func TestCopyKeyToOwnerReencryptsAndMovesModels(t *testing.T) {
	dsn := integrationDSN(t)
	integrationEnsureSchema(t, dsn)
	pool := integrationPool(t, dsn)
	ctx := t.Context()
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("begin transaction: %v", err)
	}
	defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback

	suffix := strings.ReplaceAll(integrationUUID(t, ctx, pool), "-", "")[:12]
	providerID := "sh-" + suffix
	modelcrudProvider(t, ctx, tx, providerID)
	owner := modelcrudUser(t, ctx, tx, "sh-owner-"+suffix)
	ring := testKeyring(t)
	keyID := integrationUUID(t, ctx, pool)
	original := sealKey(t, ring, KeyRow{
		ID: keyID, ProviderID: providerID, OwnerID: owner, Name: "sh-key", Enabled: true, AuthScheme: SchemeBearer,
	}, []byte("sk-shared"))
	if original.OwnerID != owner {
		t.Fatalf("sealed key owner = %q", original.OwnerID)
	}
	inserted, err := InsertProviderKey(ctx, tx, original)
	if err != nil {
		t.Fatalf("insert key: %v", err)
	}
	if err := UpsertKeyModel(ctx, tx, inserted.KeyRow, "", "", KeyModel{Alias: "m", UpstreamModel: "up"}); err != nil {
		t.Fatalf("insert model: %v", err)
	}

	copied, err := CopyKeyToOwner(ctx, tx, inserted.KeyRow, "", "shared-name", ring)
	if err != nil {
		t.Fatalf("copy key to shared: %v", err)
	}
	if copied.OwnerID != "" || copied.ID == inserted.ID || !copied.HasSecret() {
		t.Fatalf("copied key = %+v, want a fresh ownerless key with a secret", copied)
	}
	credential, err := ResolveKeyCredential(ctx, copied.KeyRow, ring, nil)
	if err != nil || credential.Raw != "sk-shared" {
		t.Fatalf("copied credential = %+v, %v; want the original plaintext", credential, err)
	}
	if models := modelcrudModels(t, ctx, tx, copied.KeyRow); len(models) != 1 || models[0].Alias != "m" {
		t.Fatalf("copied key models = %+v, want the moved model", models)
	}
	if _, err := GetProviderKey(ctx, tx, providerID, inserted.ID, false); !errors.Is(err, ErrKeyNotFound) {
		t.Fatalf("original key still readable: %v", err)
	}

	// Shared -> owned goes back to the acting user and keeps the credential.
	back, err := CopyKeyToOwner(ctx, tx, copied.KeyRow, owner, "owned-name", ring)
	if err != nil {
		t.Fatalf("copy key back to owned: %v", err)
	}
	if back.OwnerID != owner {
		t.Fatalf("owned key owner = %q, want %q", back.OwnerID, owner)
	}
	credential, err = ResolveKeyCredential(ctx, back.KeyRow, ring, nil)
	if err != nil || credential.Raw != "sk-shared" {
		t.Fatalf("owned credential = %+v, %v; want the original plaintext", credential, err)
	}
}
