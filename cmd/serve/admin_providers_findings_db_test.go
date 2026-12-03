package main

import (
	"bytes"
	"net/http"
	"testing"

	"github.com/gin-gonic/gin"

	"github.com/minhhhduc/gnvipi/internal/auth"
)

// TestDBAdminProviders_V2AuthPersistsAsProviderKey proves a v2 auth block is
// written as a provider_keys row through the key encryption path, and that a
// later auth update patches that same key instead of dropping it.
func TestDBAdminProviders_V2AuthPersistsAsProviderKey(t *testing.T) {
	h := newDBAdminHarness(t)
	const providerID = "issue204-auth"
	res := makeRequest(t, h.engine, http.MethodPost, providersAPIPath(""), gin.H{
		"id": providerID, "name": "Auth", "protocol": "openai-chat",
		"base_url": "https://issue204.example/v1", "enabled": true,
		"auth":   gin.H{"scheme": "bearer", "key": dbProviderSecret},
		"models": []any{gin.H{"alias": "auth-alias", "upstream_model": "m"}},
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("create with auth = %d, want 201 (body %s)", res.Code, res.Body.String())
	}
	view := decodeBody(t, res)
	authBlock, _ := view["auth"].(map[string]any)
	if authBlock["scheme"] != "bearer" {
		t.Fatalf("created auth = %v, want bearer", view["auth"])
	}
	assertNoKeySecretMaterial(t, view)
	if models, _ := view["models"].([]any); len(models) != 1 {
		t.Fatalf("created models = %v, want the one auth-backed mapping", view["models"])
	}
	ownerID, scheme, keyEnv, hasSecret := providerKeyAuth(t, h, providerID)
	if ownerID != h.superuser.ID || scheme != "bearer" || keyEnv != "" || !hasSecret {
		t.Fatalf("stored key owner=%q scheme=%q key_env=%q has_secret=%v", ownerID, scheme, keyEnv, hasSecret)
	}
	var keyID string
	if err := h.pool.QueryRow(t.Context(), `SELECT id::text FROM provider_keys WHERE provider_id = $1`, providerID).Scan(&keyID); err != nil {
		t.Fatalf("read key id: %v", err)
	}
	if count := keyModelCount(t, h, keyID); count != 1 {
		t.Fatalf("key_models = %d, want 1", count)
	}

	res = makeRequest(t, h.engine, http.MethodPut, providersAPIPath(providerID), gin.H{
		"id": providerID, "name": "Auth", "protocol": "openai-chat",
		"base_url": "https://issue204.example/v1", "enabled": true,
		"auth": gin.H{"scheme": "bearer", "key_env": "GNVIPI_KEY_ISSUE204"},
	}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("update auth = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	ownerID, scheme, keyEnv, hasSecret = providerKeyAuth(t, h, providerID)
	if ownerID != h.superuser.ID || scheme != "bearer" || keyEnv != "GNVIPI_KEY_ISSUE204" || hasSecret {
		t.Fatalf("updated key owner=%q scheme=%q key_env=%q has_secret=%v", ownerID, scheme, keyEnv, hasSecret)
	}
	if count := keyModelCount(t, h, keyID); count != 1 {
		t.Fatalf("key_models = %d after an auth-only update, want the mapping kept", count)
	}
}

// TestDBAdminProviders_EchoedModelsAreNotAWrite proves the console echo of a
// multi-key provider's aggregate models is a no-op, not the 409 a real write
// gets.
func TestDBAdminProviders_EchoedModelsAreNotAWrite(t *testing.T) {
	h := newDBAdminHarness(t)
	const providerID = "issue204-echo"
	createDBProvider(t, h, gin.H{
		"id": providerID, "name": "Echo", "protocol": "openai-chat",
		"base_url": "https://issue204.example/v1", "enabled": true,
	})
	first := createDBProviderKey(t, h, providerID, gin.H{"name": "echo one", "secret": dbProviderSecret})
	second := createDBProviderKey(t, h, providerID, gin.H{"name": "echo two", "secret": dbProviderSecret + "-two"})
	firstID, _ := first["id"].(string)
	secondID, _ := second["id"].(string)
	aliases := []string{"echo-a", "echo-b"}
	for i, keyID := range []string{firstID, secondID} {
		res := makeRequest(t, h.engine, http.MethodPut,
			providersAPIPath(providerID)+"/keys/"+keyID+"/models",
			gin.H{"models": []any{gin.H{"alias": aliases[i], "upstream_model": "m"}}},
			bearer(h.token))
		if res.Code != http.StatusOK {
			t.Fatalf("seed key models = %d (body %s)", res.Code, res.Body.String())
		}
	}

	res := makeRequest(t, h.engine, http.MethodGet, providersAPIPath(providerID), nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("get provider = %d (body %s)", res.Code, res.Body.String())
	}
	view := decodeBody(t, res)
	models, _ := view["models"].([]any)
	if len(models) != 2 {
		t.Fatalf("aggregate models = %v, want two", view["models"])
	}

	// The SPA sends the GET body back on save. The unchanged models list must
	// survive the two-key provider without a 409.
	res = makeRequest(t, h.engine, http.MethodPut, providersAPIPath(providerID), gin.H{
		"id": providerID, "name": "Echo", "protocol": "openai-chat",
		"base_url": "https://issue204.example/v1", "enabled": true,
		"models": models,
	}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("echoed models write = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	if got := keyModelCount(t, h, firstID); got != 1 {
		t.Fatalf("first key models = %d after an echo, want 1", got)
	}
	if got := keyModelCount(t, h, secondID); got != 1 {
		t.Fatalf("second key models = %d after an echo, want 1", got)
	}
}

// TestDBAdminProviders_ProviderModelsRespectKeyOwnership proves a provider-level
// models write follows the per-key reach rules: an admin may not rewrite a
// foreign key's aliases.
func TestDBAdminProviders_ProviderModelsRespectKeyOwnership(t *testing.T) {
	h := newDBAdminHarness(t)
	const providerID = "issue204-owner-key"
	createDBProvider(t, h, gin.H{
		"id": providerID, "name": "Ownership", "protocol": "openai-chat",
		"base_url": "https://issue204.example/v1", "enabled": true,
		"auth": gin.H{"scheme": "bearer", "key": dbProviderSecret},
	})
	adminID := createContractUser(t, h, "issue204-admin", auth.RoleAdmin)
	clearMustChangePassword(t, h, adminID)
	adminToken, _ := createContractAdminToken(t, h, adminID, bearer(h.token))

	res := makeRequest(t, h.engine, http.MethodPut, providersAPIPath(providerID), gin.H{
		"id": providerID, "name": "Ownership", "protocol": "openai-chat",
		"base_url": "https://issue204.example/v1", "enabled": true,
		"models": []any{gin.H{"alias": "admin-write", "upstream_model": "m"}},
	}, bearer(adminToken))
	if res.Code != http.StatusForbidden {
		t.Fatalf("admin foreign-key models write = %d, want 403 (body %s)", res.Code, res.Body.String())
	}

	// An admin may write models on a key it owns.
	const ownProviderID = "issue204-admin-key"
	res = makeRequest(t, h.engine, http.MethodPost, providersAPIPath(""), gin.H{
		"id": ownProviderID, "name": "Admin key", "protocol": "openai-chat",
		"base_url": "https://issue204.example/v1", "enabled": true,
		"auth": gin.H{"scheme": "bearer", "key": dbProviderSecret + "-admin"},
	}, bearer(adminToken))
	if res.Code != http.StatusCreated {
		t.Fatalf("admin creates provider = %d (body %s)", res.Code, res.Body.String())
	}
	ownerID, _, _, _ := providerKeyAuth(t, h, ownProviderID)
	if ownerID != adminID {
		t.Fatalf("admin-created key owner = %q, want %q", ownerID, adminID)
	}
	res = makeRequest(t, h.engine, http.MethodPut, providersAPIPath(ownProviderID), gin.H{
		"id": ownProviderID, "name": "Admin key", "protocol": "openai-chat",
		"base_url": "https://issue204.example/v1", "enabled": true,
		"models": []any{gin.H{"alias": "admin-own", "upstream_model": "m"}},
	}, bearer(adminToken))
	if res.Code != http.StatusOK {
		t.Fatalf("admin own-key models write = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
}

// TestDBAdminProviders_UserViewOmitsForeignKeys proves a user-role read does not
// project another owner's key material.
func TestDBAdminProviders_UserViewOmitsForeignKeys(t *testing.T) {
	h := newDBAdminHarness(t)
	const providerID = "issue204-user-view"
	res := makeRequest(t, h.engine, http.MethodPost, providersAPIPath(""), gin.H{
		"id": providerID, "name": "User view", "protocol": "openai-chat",
		"base_url": "https://issue204.example/v1", "enabled": true,
		"auth":   gin.H{"scheme": "bearer", "key": dbProviderSecret},
		"models": []any{gin.H{"alias": "owner-only", "upstream_model": "m"}},
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("owner creates provider = %d (body %s)", res.Code, res.Body.String())
	}
	userID := createContractUser(t, h, "issue204-viewer", auth.RoleUser)
	clearMustChangePassword(t, h, userID)
	// A user-role account holds gateway tokens, never admin tokens, so it
	// reaches the admin API through a browser session.
	session, _ := h.login(t, "issue204-viewer", dbUserPassword)
	userHeaders := map[string]string{"Cookie": auth.SessionCookieName + "=" + session}

	res = makeRequest(t, h.engine, http.MethodGet, providersAPIPath(providerID), nil, userHeaders)
	if res.Code != http.StatusOK {
		t.Fatalf("user get provider = %d (body %s)", res.Code, res.Body.String())
	}
	view := decodeBody(t, res)
	if authBlock, _ := view["auth"].(map[string]any); authBlock["scheme"] != "none" {
		t.Fatalf("user auth = %v, want none for a foreign-only provider", view["auth"])
	}
	if models, _ := view["models"].([]any); len(models) != 0 {
		t.Fatalf("user models = %v, want no foreign aliases", view["models"])
	}

	res = makeRequest(t, h.engine, http.MethodGet, providersAPIPath(providerID), nil, bearer(h.token))
	if authBlock, _ := decodeBody(t, res)["auth"].(map[string]any); authBlock["scheme"] != "bearer" {
		t.Fatalf("owner auth = %v, want the owner's key", authBlock)
	}
}

// TestDBAdminProviders_OperatorViewOmitsForeignKeys proves the provider view is
// per account for every role: a superuser sees only its own and shared keys,
// never a user's key, aliases or credential, and only a superuser manages a
// shared key.
func TestDBAdminProviders_OperatorViewOmitsForeignKeys(t *testing.T) {
	h := newDBAdminHarness(t)
	const providerID = "operator-scope"
	createDBProvider(t, h, gin.H{
		"id": providerID, "name": "Operator scope", "protocol": "openai-chat",
		"base_url": "https://operator-scope.example/v1", "enabled": true,
	})
	keyBase := providersAPIPath(providerID) + "/keys"
	user := prepareKeyActor(t, h, "operator-scope-user", auth.RoleUser)
	res := makeRequest(t, h.engine, http.MethodPost, keyBase, gin.H{"name": "user key", "secret": keyTestSecret}, user.headers)
	if res.Code != http.StatusCreated {
		t.Fatalf("user creates own key = %d (body %s)", res.Code, res.Body.String())
	}
	userKey := decodeBody(t, res)
	res = makeRequest(t, h.engine, http.MethodPut, keyBase+"/"+userKey["id"].(string)+"/models", gin.H{
		"models": []gin.H{{"alias": "user-only", "upstream_model": "m"}},
	}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("user writes own models = %d (body %s)", res.Code, res.Body.String())
	}

	res = makeRequest(t, h.engine, http.MethodGet, providersAPIPath(providerID), nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("superuser get provider = %d (body %s)", res.Code, res.Body.String())
	}
	view := decodeBody(t, res)
	if authBlock, _ := view["auth"].(map[string]any); authBlock["scheme"] != "none" {
		t.Fatalf("superuser auth = %v, want none for a user-only key", view["auth"])
	}
	if models, _ := view["models"].([]any); len(models) != 0 {
		t.Fatalf("superuser models = %v, want no user aliases", view["models"])
	}
	res = makeRequest(t, h.engine, http.MethodGet, keyBase, nil, bearer(h.token))
	if items, _ := decodeBody(t, res)["keys"].([]any); len(items) != 0 {
		t.Fatalf("superuser key list = %v, want no user keys", items)
	}

	// A shared key belongs to the operator, so an admin cannot manage it.
	shared := makeRequest(t, h.engine, http.MethodPost, keyBase, gin.H{"name": "shared", "auth_scheme": "none", "owner_id": nil}, bearer(h.token))
	if shared.Code != http.StatusCreated {
		t.Fatalf("superuser creates shared key = %d (body %s)", shared.Code, shared.Body.String())
	}
	sharedPath := keyBase + "/" + decodeBody(t, shared)["id"].(string)
	adminID := createContractUser(t, h, "operator-scope-admin", auth.RoleAdmin)
	clearMustChangePassword(t, h, adminID)
	adminToken, _ := createContractAdminToken(t, h, adminID, bearer(h.token))
	for _, call := range []struct {
		method string
		body   any
	}{
		{http.MethodGet, nil},
		{http.MethodPut, gin.H{"enabled": false}},
		{http.MethodDelete, nil},
	} {
		res = makeRequest(t, h.engine, call.method, sharedPath, call.body, bearer(adminToken))
		if res.Code != http.StatusNotFound {
			t.Fatalf("admin %s shared key = %d, want 404 (body %s)", call.method, res.Code, res.Body.String())
		}
	}
}

// TestDBAdminProviders_AuthUpdateSkipsForeignKeys proves a provider auth update
// never rewrites another owner's key: the operator's own key is created and the
// user's key keeps its stored credential.
func TestDBAdminProviders_AuthUpdateSkipsForeignKeys(t *testing.T) {
	h := newDBAdminHarness(t)
	const providerID = "operator-auth-scope"
	createDBProvider(t, h, gin.H{
		"id": providerID, "name": "Operator auth", "protocol": "openai-chat",
		"base_url": "https://operator-auth.example/v1", "enabled": true,
	})
	keyBase := providersAPIPath(providerID) + "/keys"
	user := prepareKeyActor(t, h, "operator-auth-user", auth.RoleUser)
	res := makeRequest(t, h.engine, http.MethodPost, keyBase, gin.H{"name": "user key", "secret": keyTestSecret}, user.headers)
	if res.Code != http.StatusCreated {
		t.Fatalf("user creates own key = %d (body %s)", res.Code, res.Body.String())
	}
	userKeyID, _ := decodeBody(t, res)["id"].(string)
	beforeEnc, beforeNonce, beforeLast4 := storedKeySecret(t, h, userKeyID)

	res = makeRequest(t, h.engine, http.MethodPut, providersAPIPath(providerID), gin.H{
		"id": providerID, "name": "Operator auth", "protocol": "openai-chat",
		"base_url": "https://operator-auth.example/v1", "enabled": true,
		"auth": gin.H{"scheme": "bearer", "key": "sk-operator-owned"},
	}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("superuser updates provider auth = %d (body %s)", res.Code, res.Body.String())
	}
	afterEnc, afterNonce, afterLast4 := storedKeySecret(t, h, userKeyID)
	if !bytes.Equal(beforeEnc, afterEnc) || !bytes.Equal(beforeNonce, afterNonce) || beforeLast4 != afterLast4 {
		t.Fatal("provider auth update rewrote another owner's key")
	}
	var owners []string
	rows, err := h.pool.Query(t.Context(), `SELECT COALESCE(owner_id::text, '') FROM provider_keys WHERE provider_id = $1 ORDER BY owner_id`, providerID)
	if err != nil {
		t.Fatalf("read provider keys: %v", err)
	}
	defer rows.Close()
	for rows.Next() {
		var owner string
		if err := rows.Scan(&owner); err != nil {
			t.Fatalf("scan owner: %v", err)
		}
		owners = append(owners, owner)
	}
	if len(owners) != 2 {
		t.Fatalf("provider key owners = %v, want the superuser's own key plus the user's", owners)
	}
	seen := map[string]bool{owners[0]: true, owners[1]: true}
	if !seen[h.superuser.ID] || !seen[user.userID] {
		t.Fatalf("provider key owners = %v, want superuser %s and user %s", owners, h.superuser.ID, user.userID)
	}
}

// TestDBAdminProviders_PersonalAliasOutranksSharedInView proves provider-level
// projection follows request routing precedence: when a personal and a shared
// mapping share an alias, the caller sees its own mapping, never the shared
// upstream configuration.
func TestDBAdminProviders_PersonalAliasOutranksSharedInView(t *testing.T) {
	h := newDBAdminHarness(t)
	const providerID = "shared-alias-overlap"
	createDBProvider(t, h, gin.H{
		"id": providerID, "name": "Shared alias overlap", "protocol": "openai-chat",
		"base_url": "https://shared-alias-overlap.example/v1", "enabled": true,
	})
	user := prepareKeyActor(t, h, "shared-alias-user", auth.RoleUser)

	keys := []struct {
		id       string
		ownerID  string
		name     string
		upstream string
		position int
	}{
		{id: "00000000-0000-0000-0000-000000000001", name: "operator", upstream: "shared-upstream", position: 1},
		{id: "ffffffff-ffff-ffff-ffff-ffffffffffff", ownerID: user.userID, name: "personal", upstream: "personal-upstream", position: 2},
	}
	for _, key := range keys {
		if _, err := h.pool.Exec(t.Context(), `
			INSERT INTO provider_keys (id, provider_id, owner_id, name, auth_scheme)
			VALUES ($1::uuid, $2, NULLIF($3, '')::uuid, $4, 'none')`,
			key.id, providerID, key.ownerID, key.name); err != nil {
			t.Fatalf("insert %s key: %v", key.name, err)
		}
		if _, err := h.pool.Exec(t.Context(), `
			INSERT INTO key_models (key_id, alias, upstream_model, legacy_position)
			VALUES ($1::uuid, 'overlap', $2, $3)`, key.id, key.upstream, key.position); err != nil {
			t.Fatalf("insert %s model: %v", key.name, err)
		}
	}

	res := makeRequest(t, h.engine, http.MethodGet, providersAPIPath(providerID), nil, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("user get provider = %d (body %s)", res.Code, res.Body.String())
	}
	models, _ := decodeBody(t, res)["models"].([]any)
	if len(models) != 1 {
		t.Fatalf("user models = %v, want one alias", models)
	}
	model := models[0].(map[string]any)
	if model["upstream_model"] != "personal-upstream" {
		t.Fatalf("user model = %v, want the personal upstream", model)
	}
	if bytes.Contains(res.Body.Bytes(), []byte("shared-upstream")) {
		t.Fatalf("user provider view leaked the shared upstream: %s", res.Body.String())
	}
}

// TestDBAdminProviders_SharedWildcardHidesUpstream proves a shared wildcard
// keeps its callable pattern but still redacts the operator's upstream and
// fallbacks from a regular user.
func TestDBAdminProviders_SharedWildcardHidesUpstream(t *testing.T) {
	h := newDBAdminHarness(t)
	const providerID = "shared-wildcard"
	createDBProvider(t, h, gin.H{
		"id": providerID, "name": "Shared wildcard", "protocol": "openai-chat",
		"base_url": "https://shared-wildcard.example/v1", "enabled": true,
	})
	shared := createDBProviderKey(t, h, providerID, gin.H{
		"name": "operator wildcard", "auth_scheme": "none", "owner_id": nil,
	})
	sharedID, _ := shared["id"].(string)
	res := makeRequest(t, h.engine, http.MethodPut,
		providersAPIPath(providerID)+"/keys/"+sharedID+"/models", gin.H{
			"models": []gin.H{{
				"alias": "operator/*", "upstream_model": "operator-upstream/*",
				"fallbacks": []string{"operator/fallback"},
			}},
		}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("write shared wildcard = %d (body %s)", res.Code, res.Body.String())
	}

	user := prepareKeyActor(t, h, "shared-wildcard-user", auth.RoleUser)
	res = makeRequest(t, h.engine, http.MethodGet, providersAPIPath(providerID), nil, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("user get provider = %d (body %s)", res.Code, res.Body.String())
	}
	models, _ := decodeBody(t, res)["models"].([]any)
	if len(models) != 1 {
		t.Fatalf("user models = %v, want the shared wildcard", models)
	}
	model := models[0].(map[string]any)
	if model["alias"] != "operator/*" || model["upstream_model"] != "" {
		t.Fatalf("user wildcard = %v, want the pattern with no upstream", model)
	}
	if fallbacks, _ := model["fallbacks"].([]any); len(fallbacks) != 0 {
		t.Fatalf("user wildcard fallbacks = %v, want none", fallbacks)
	}
	if bytes.Contains(res.Body.Bytes(), []byte("operator-upstream")) ||
		bytes.Contains(res.Body.Bytes(), []byte("operator/fallback")) {
		t.Fatalf("user provider view leaked shared wildcard configuration: %s", res.Body.String())
	}
}

// TestDBAdminProviders_TestEndpointUsesDatabaseRow proves Test Connection routes
// to the database provider instead of 404ing against the file store.
func TestDBAdminProviders_TestEndpointUsesDatabaseRow(t *testing.T) {
	h := newDBAdminHarness(t)
	const providerID = "issue204-test"
	createDBProvider(t, h, gin.H{
		"id": providerID, "name": "Test", "protocol": "openai-chat",
		"base_url": "http://127.0.0.1:1/v1", "enabled": true,
		"auth": gin.H{"scheme": "bearer", "key": dbProviderSecret},
	})
	res := makeRequest(t, h.engine, http.MethodPost, providersAPIPath(providerID)+"/test", nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("provider test = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	if _, ok := decodeBody(t, res)["ok"]; !ok {
		t.Fatalf("provider test response = %s, want a connection result", res.Body.String())
	}
}
