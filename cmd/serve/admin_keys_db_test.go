package main

import (
	"bytes"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/gin-gonic/gin"

	"github.com/minhhhduc/gnvipi/internal/auth"
	"github.com/minhhhduc/gnvipi/internal/providerstore"
)

const (
	keyTestSecret      = "sk-issue203-secret-abcd1234"
	keyBasicSecret     = `{"username":"issue203","password":"hunter2-wxyz"}`
	keyTestProviderID  = "issue203-provider"
	keyTestProviderURL = "https://api.issue203.test"
	keyCSRFPassword    = "Topaz-River8-Cinder!"
)

func newAdminKeyring(t *testing.T) *providerstore.Keyring {
	t.Helper()
	ring, err := providerstore.NewKeyring(1, bytes.Repeat([]byte{0x2b}, providerstore.MasterKeySize), nil)
	if err != nil {
		t.Fatalf("new keyring: %v", err)
	}
	return ring
}

func insertTestProvider(t *testing.T, h *dbAdminHarness, baseURL string) {
	t.Helper()
	if _, err := h.pool.Exec(t.Context(), `
		INSERT INTO providers (id, name, protocol, base_url)
		VALUES ($1, $1, 'openai-chat', $2)`, keyTestProviderID, baseURL); err != nil {
		t.Fatalf("insert provider %s: %v", keyTestProviderID, err)
	}
}

func keysPath(keyID string) string {
	path := "/admin/api/providers/" + keyTestProviderID + "/keys"
	if keyID != "" {
		return path + "/" + keyID
	}
	return path
}

func createTestKey(t *testing.T, h *dbAdminHarness, headers map[string]string, body gin.H) map[string]any {
	t.Helper()
	res := makeRequest(t, h.engine, http.MethodPost, keysPath(""), body, headers)
	if res.Code != http.StatusCreated {
		t.Fatalf("create key = %d, want 201 (body %s)", res.Code, res.Body.String())
	}
	created := decodeBody(t, res)
	if id, _ := created["id"].(string); id == "" {
		t.Fatalf("create key omitted id: %v", created)
	}
	assertNoKeySecretMaterial(t, created)
	return created
}

// assertNoKeySecretMaterial fails when a payload carries ciphertext, nonce, key
// version, secret-shaped fields or any known plaintext secret.
func assertNoKeySecretMaterial(t *testing.T, value any, secrets ...string) {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatalf("marshal payload: %v", err)
	}
	for _, secret := range append([]string{keyTestSecret, "hunter2-wxyz"}, secrets...) {
		if secret != "" && bytes.Contains(raw, []byte(secret)) {
			t.Fatalf("payload exposed the plaintext secret %q: %s", secret, raw)
		}
	}
	var walk func(any)
	walk = func(value any) {
		switch value := value.(type) {
		case map[string]any:
			for key, nested := range value {
				switch strings.ToLower(key) {
				case "secret", "secret_enc", "secret_nonce", "secret_kver":
					t.Fatalf("payload exposed %q: %#v", key, value)
				}
				walk(nested)
			}
		case []any:
			for _, nested := range value {
				walk(nested)
			}
		}
	}
	walk(value)
}

func fieldErrorFields(body map[string]any) []string {
	raw, _ := body["field_errors"].([]any)
	fields := make([]string, 0, len(raw))
	for _, item := range raw {
		entry, ok := item.(map[string]any)
		if !ok {
			continue
		}
		if field, ok := entry["field"].(string); ok {
			fields = append(fields, field)
		}
	}
	return fields
}

func assertFieldError(t *testing.T, body map[string]any, want string) {
	t.Helper()
	for _, field := range fieldErrorFields(body) {
		if field == want {
			return
		}
	}
	t.Fatalf("field_errors = %v, want %q (body %v)", fieldErrorFields(body), want, body)
}

func keyAuditActions(t *testing.T, h *dbAdminHarness, keyID string) []string {
	t.Helper()
	rows, err := h.pool.Query(t.Context(), `SELECT action FROM audit_log WHERE key_id = $1::uuid ORDER BY id`, keyID)
	if err != nil {
		t.Fatalf("read key audit rows: %v", err)
	}
	defer rows.Close()
	var actions []string
	for rows.Next() {
		var action string
		if err := rows.Scan(&action); err != nil {
			t.Fatalf("scan key audit action: %v", err)
		}
		actions = append(actions, action)
	}
	if err := rows.Err(); err != nil {
		t.Fatalf("read key audit rows: %v", err)
	}
	return actions
}

func storedKeySecret(t *testing.T, h *dbAdminHarness, keyID string) (enc, nonce []byte, last4 string) {
	t.Helper()
	if err := h.pool.QueryRow(t.Context(), `
		SELECT secret_enc, secret_nonce, COALESCE(secret_last4, '')
		FROM provider_keys WHERE id = $1::uuid`, keyID).Scan(&enc, &nonce, &last4); err != nil {
		t.Fatalf("read stored key secret: %v", err)
	}
	return enc, nonce, last4
}

// keyActor is one authenticated caller with the headers it uses.
type keyActor struct {
	userID  string
	headers map[string]string
}

func prepareKeyActor(t *testing.T, h *dbAdminHarness, username string, role auth.Role) keyActor {
	t.Helper()
	userID := createContractUser(t, h, username, role)
	clearMustChangePassword(t, h, userID)
	if role == auth.RoleUser {
		session, csrf := h.login(t, username, dbUserPassword)
		res := makeRequest(t, h.engine, http.MethodPost, "/admin/api/users/"+userID+"/password", gin.H{
			"current_password": dbUserPassword,
			"password":         keyCSRFPassword,
		}, cookieAuth(session, csrf))
		if res.Code != http.StatusNoContent {
			t.Fatalf("prepare session for %s = %d (body %s)", username, res.Code, res.Body.String())
		}
		return keyActor{userID: userID, headers: cookieAuth(session, csrf)}
	}
	raw, _ := createContractAdminToken(t, h, userID, bearer(h.token))
	return keyActor{userID: userID, headers: bearer(raw)}
}

func TestDBAdminKeys_RoleMatrix(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)
	admin := prepareKeyActor(t, h, "key-admin", auth.RoleAdmin)
	user := prepareKeyActor(t, h, "key-user", auth.RoleUser)

	userKey := createTestKey(t, h, user.headers, gin.H{"name": "user key", "secret": keyTestSecret})
	if userKey["owner_id"] != user.userID || userKey["has_secret"] != true {
		t.Fatalf("user key = %v, want owner %s with a stored secret", userKey, user.userID)
	}

	otherID := createContractUser(t, h, "key-other", auth.RoleUser)
	res := makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "cross owner", "secret": keyTestSecret, "owner_id": otherID,
	}, user.headers)
	if res.Code != http.StatusForbidden {
		t.Fatalf("user create key for another owner = %d, want 403 (body %s)", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "shared", "auth_scheme": "none", "owner_id": nil,
	}, user.headers)
	if res.Code != http.StatusForbidden {
		t.Fatalf("user create shared key = %d, want 403 (body %s)", res.Code, res.Body.String())
	}

	res = makeRequest(t, h.engine, http.MethodGet, keysPath(""), nil, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("user list keys = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	listed := decodeBody(t, res)
	if items, _ := listed["keys"].([]any); len(items) != 1 {
		t.Fatalf("user list = %v, want only the caller's key", listed)
	}
	assertNoKeySecretMaterial(t, listed)

	// A key is always created for the caller; a superuser cannot create one for
	// another account either.
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "owner managed", "secret": keyTestSecret, "owner_id": user.userID,
	}, bearer(h.token))
	if res.Code != http.StatusForbidden {
		t.Fatalf("superuser create key for another owner = %d, want 403 (body %s)", res.Code, res.Body.String())
	}

	userKeyID, _ := userKey["id"].(string)
	res = makeRequest(t, h.engine, http.MethodGet, keysPath(userKeyID), nil, user.headers)
	if res.Code != http.StatusOK || decodeBody(t, res)["owner_id"] != user.userID {
		t.Fatalf("user read own key = %d %s, want 200", res.Code, res.Body.String())
	}

	adminOwn := createTestKey(t, h, admin.headers, gin.H{"name": "admin private", "secret": keyTestSecret})
	adminOwnID, _ := adminOwn["id"].(string)
	if adminOwn["owner_id"] != admin.userID {
		t.Fatalf("admin own key owner = %v, want %s", adminOwn["owner_id"], admin.userID)
	}
	for _, call := range []struct {
		method string
		body   any
	}{
		{http.MethodGet, nil},
		{http.MethodPut, gin.H{"name": "hijacked"}},
		{http.MethodDelete, nil},
	} {
		res = makeRequest(t, h.engine, call.method, keysPath(adminOwnID), call.body, user.headers)
		if res.Code != http.StatusNotFound {
			t.Fatalf("user %s foreign key = %d, want 404 (body %s)", call.method, res.Code, res.Body.String())
		}
	}
	res = makeRequest(t, h.engine, http.MethodGet, keysPath(""), nil, user.headers)
	if items, _ := decodeBody(t, res)["keys"].([]any); len(items) != 1 {
		t.Fatalf("user list = %v, want only the caller's key (shared keys are not listed)", items)
	}

	// The operator manages its own keys and the shared ones, never a user's key.
	shared := createTestKey(t, h, bearer(h.token), gin.H{
		"name": "shared", "auth_scheme": "none", "owner_id": nil,
	})
	sharedID, _ := shared["id"].(string)
	res = makeRequest(t, h.engine, http.MethodGet, keysPath(""), nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("superuser list keys = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	if items, _ := decodeBody(t, res)["keys"].([]any); len(items) != 1 {
		t.Fatalf("superuser list = %v, want only its shared key", items)
	}
	res = makeRequest(t, h.engine, http.MethodPut, keysPath(sharedID), gin.H{"enabled": false}, bearer(h.token))
	if res.Code != http.StatusOK || decodeBody(t, res)["enabled"] != false {
		t.Fatalf("superuser disable shared key = %d %s, want 200 disabled", res.Code, res.Body.String())
	}
	for _, call := range []struct {
		method string
		path   string
		body   any
	}{
		{http.MethodGet, keysPath(userKeyID), nil},
		{http.MethodPut, keysPath(userKeyID), gin.H{"name": "owner renamed"}},
		{http.MethodPut, keysPath(userKeyID), gin.H{"enabled": false}},
		{http.MethodDelete, keysPath(userKeyID), nil},
		{http.MethodPost, keysPath(userKeyID) + "/test", nil},
	} {
		res = makeRequest(t, h.engine, call.method, call.path, call.body, bearer(h.token))
		if res.Code != http.StatusNotFound {
			t.Fatalf("superuser %s user key = %d, want 404 (body %s)", call.method, res.Code, res.Body.String())
		}
	}
	for _, call := range []struct {
		method string
		body   any
	}{
		{http.MethodGet, nil},
		{http.MethodPut, gin.H{"enabled": false}},
		{http.MethodDelete, nil},
	} {
		res = makeRequest(t, h.engine, call.method, keysPath(userKeyID), call.body, admin.headers)
		if res.Code != http.StatusNotFound {
			t.Fatalf("admin %s user key = %d, want 404 (body %s)", call.method, res.Code, res.Body.String())
		}
	}
	res = makeRequest(t, h.engine, http.MethodDelete, keysPath(userKeyID), nil, user.headers)
	if res.Code != http.StatusNoContent {
		t.Fatalf("user delete own key = %d, want 204 (body %s)", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodGet, keysPath(userKeyID), nil, bearer(h.token))
	if res.Code != http.StatusNotFound {
		t.Fatalf("read deleted key = %d, want 404 (body %s)", res.Code, res.Body.String())
	}

	res = makeRequest(t, h.engine, http.MethodDelete, keysPath(adminOwnID), nil, admin.headers)
	if res.Code != http.StatusNoContent {
		t.Fatalf("admin delete own key = %d, want 204 (body %s)", res.Code, res.Body.String())
	}
}

func TestDBAdminKeys_SecretMaskingAndAudit(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)

	created := createTestKey(t, h, bearer(h.token), gin.H{"name": "masked", "secret": keyTestSecret})
	if created["has_secret"] != true || created["secret_last4"] != "1234" {
		t.Fatalf("created key = %v, want has_secret and last4 1234", created)
	}
	keyID, _ := created["id"].(string)
	enc, nonce, last4 := storedKeySecret(t, h, keyID)
	if len(enc) == 0 || len(nonce) != providerstore.SecretNonceSize || last4 != "1234" {
		t.Fatalf("stored secret = enc %d bytes nonce %d last4 %q, want ciphertext, 12-byte nonce and 1234", len(enc), len(nonce), last4)
	}
	if bytes.Contains(enc, []byte(keyTestSecret)) {
		t.Fatal("stored ciphertext contains the plaintext secret")
	}

	res := makeRequest(t, h.engine, http.MethodGet, keysPath(keyID), nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("read key = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	read := decodeBody(t, res)
	assertNoKeySecretMaterial(t, read)
	for _, field := range []string{"id", "provider_id", "owner_id", "name", "enabled", "auth_scheme",
		"auth_header_name", "has_secret", "secret_last4", "has_key_env", "has_key_ref",
		"key_env", "key_ref", "created_at", "updated_at"} {
		if _, ok := read[field]; !ok {
			t.Fatalf("key response omitted %q: %v", field, read)
		}
	}

	var leaked int
	if err := h.pool.QueryRow(t.Context(), `
		SELECT count(*) FROM audit_log WHERE details::text LIKE '%' || $1 || '%'`,
		keyTestSecret).Scan(&leaked); err != nil {
		t.Fatalf("scan audit leakage: %v", err)
	}
	if leaked != 0 {
		t.Fatalf("%d audit rows contain the plaintext secret", leaked)
	}
	var actions []string
	rows, err := h.pool.Query(t.Context(), `SELECT action FROM audit_log WHERE key_id = $1::uuid ORDER BY id`, keyID)
	if err != nil {
		t.Fatalf("read key audit rows: %v", err)
	}
	defer rows.Close()
	for rows.Next() {
		var action string
		if err := rows.Scan(&action); err != nil {
			t.Fatalf("scan audit action: %v", err)
		}
		actions = append(actions, action)
	}
	if err := rows.Err(); err != nil {
		t.Fatalf("read key audit rows: %v", err)
	}
	if len(actions) != 1 || actions[0] != "key.create" {
		t.Fatalf("key audit actions = %v, want [key.create]", actions)
	}
}

func TestDBAdminKeys_UpdateKeepsSecretAndExplicitClear(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)

	created := createTestKey(t, h, bearer(h.token), gin.H{"name": "keep secret", "secret": keyTestSecret})
	keyID, _ := created["id"].(string)
	beforeEnc, beforeNonce, _ := storedKeySecret(t, h, keyID)

	res := makeRequest(t, h.engine, http.MethodPut, keysPath(keyID), gin.H{"name": "renamed"}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("rename = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	updated := decodeBody(t, res)
	if updated["has_secret"] != true || updated["secret_last4"] != "1234" || updated["name"] != "renamed" {
		t.Fatalf("renamed key = %v, want unchanged secret and new name", updated)
	}
	afterEnc, afterNonce, _ := storedKeySecret(t, h, keyID)
	if !bytes.Equal(beforeEnc, afterEnc) || !bytes.Equal(beforeNonce, afterNonce) {
		t.Fatal("an update without a secret re-encrypted the stored secret")
	}

	res = makeRequest(t, h.engine, http.MethodPut, keysPath(keyID), gin.H{"secret": ""}, bearer(h.token))
	if res.Code != http.StatusOK || decodeBody(t, res)["has_secret"] != true {
		t.Fatalf("empty secret patch = %d %s, want the stored secret kept", res.Code, res.Body.String())
	}

	res = makeRequest(t, h.engine, http.MethodPut, keysPath(keyID), gin.H{"clear_secret": true}, bearer(h.token))
	if res.Code != http.StatusUnprocessableEntity {
		t.Fatalf("clear enabled secret = %d, want 422 (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "credential")

	res = makeRequest(t, h.engine, http.MethodPut, keysPath(keyID), gin.H{"enabled": false, "clear_secret": true}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("disable and clear = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	cleared := decodeBody(t, res)
	if cleared["has_secret"] != false || cleared["secret_last4"] != "" || cleared["enabled"] != false {
		t.Fatalf("cleared key = %v, want no secret and disabled", cleared)
	}
	var nulls int
	if err := h.pool.QueryRow(t.Context(), `
		SELECT count(*) FROM provider_keys
		WHERE id = $1::uuid AND secret_enc IS NULL AND secret_nonce IS NULL
		  AND secret_kver IS NULL AND secret_last4 IS NULL`, keyID).Scan(&nulls); err != nil {
		t.Fatalf("check cleared secret columns: %v", err)
	}
	if nulls != 1 {
		t.Fatal("clear_secret left secret columns populated")
	}

	res = makeRequest(t, h.engine, http.MethodPut, keysPath(keyID), gin.H{"enabled": true, "key_env": "GNVIPI_KEY_ISSUE203"}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("key_env replacement = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	replaced := decodeBody(t, res)
	if replaced["has_key_env"] != true || replaced["key_env"] != "GNVIPI_KEY_ISSUE203" || replaced["has_secret"] != false {
		t.Fatalf("key_env key = %v, want key_env only", replaced)
	}
	res = makeRequest(t, h.engine, http.MethodPut, keysPath(keyID), gin.H{"clear_secret": true}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("clear_secret with key_env = %d, want 200 (body %s)", res.Code, res.Body.String())
	}

	res = makeRequest(t, h.engine, http.MethodPut, keysPath(keyID), gin.H{"secret": "sk-issue203-rotated-9876"}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("rotate secret = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	rotated := decodeBody(t, res)
	if rotated["has_secret"] != true || rotated["secret_last4"] != "9876" || rotated["has_key_env"] != false {
		t.Fatalf("rotated key = %v, want the new secret and no key_env", rotated)
	}
	assertNoKeySecretMaterial(t, rotated)
}

// TestDBAdminKeys_AliasUniquenessPerKey pins the reported user-account bug:
// an alias belongs to a key, so a second key of the same account may carry the
// same alias. A duplicate inside one key still conflicts.
func TestDBAdminKeys_AliasUniquenessPerKey(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)
	user := prepareKeyActor(t, h, "alias-user", auth.RoleUser)

	first := createTestKey(t, h, user.headers, gin.H{"name": "first", "secret": keyTestSecret})
	second := createTestKey(t, h, user.headers, gin.H{"name": "second", "secret": keyTestSecret})
	for _, key := range []map[string]any{first, second} {
		res := makeRequest(t, h.engine, http.MethodPut, keysPath(key["id"].(string))+"/models", gin.H{
			"models": []gin.H{{"alias": "reused-alias", "upstream_model": "upstream"}},
		}, user.headers)
		if res.Code != http.StatusOK {
			t.Fatalf("alias on %v = %d, want 200 (body %s)", key["name"], res.Code, res.Body.String())
		}
	}
	res := makeRequest(t, h.engine, http.MethodPut, keysPath(first["id"].(string))+"/models", gin.H{
		"models": []gin.H{
			{"alias": "duplicate", "upstream_model": "a"},
			{"alias": "duplicate", "upstream_model": "b"},
		},
	}, user.headers)
	if res.Code != http.StatusBadRequest {
		t.Fatalf("duplicate alias in one payload = %d, want 400 (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "alias")
}

// TestDBAdminProviderModels_ModelCentricCRUD pins the model/key mechanism: a
// model is one row that names the key serving it, and changing the key moves
// the row instead of duplicating it.
func TestDBAdminProviderModels_ModelCentricCRUD(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)
	user := prepareKeyActor(t, h, "model-user", auth.RoleUser)
	keyA := createTestKey(t, h, user.headers, gin.H{"name": "a", "secret": keyTestSecret})
	keyB := createTestKey(t, h, user.headers, gin.H{"name": "b", "secret": keyTestSecret})
	keyAID, _ := keyA["id"].(string)
	keyBID, _ := keyB["id"].(string)
	const modelsPath = "/admin/api/providers/" + keyTestProviderID + "/models"

	modelRows := func() []any {
		t.Helper()
		res := makeRequest(t, h.engine, http.MethodGet, modelsPath, nil, user.headers)
		if res.Code != http.StatusOK {
			t.Fatalf("list models = %d (body %s)", res.Code, res.Body.String())
		}
		rows, _ := decodeBody(t, res)["models"].([]any)
		return rows
	}
	if rows := modelRows(); len(rows) != 0 {
		t.Fatalf("initial models = %v, want none", rows)
	}

	// The request is trimmed, and the response echoes the stored alias.
	res := makeRequest(t, h.engine, http.MethodPut, modelsPath, gin.H{
		"key_id": keyAID, "alias": " m/1 ", "upstream_model": " up-one ",
	}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("add model = %d (body %s)", res.Code, res.Body.String())
	}
	added := decodeBody(t, res)["model"].(map[string]any)
	if added["alias"] != "m/1" || added["upstream_model"] != "up-one" || added["key_id"] != keyAID {
		t.Fatalf("added model = %v, want trimmed m/1 on key a", added)
	}

	// Moving the row to key b removes it from key a in the same write.
	res = makeRequest(t, h.engine, http.MethodPut, modelsPath, gin.H{
		"key_id": keyBID, "from_key_id": keyAID, "alias": "m/1", "upstream_model": "up-moved",
	}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("move model = %d (body %s)", res.Code, res.Body.String())
	}
	rows := modelRows()
	if len(rows) != 1 {
		t.Fatalf("models after move = %v, want one row", rows)
	}
	row := rows[0].(map[string]any)
	if row["key_id"] != keyBID || row["upstream_model"] != "up-moved" {
		t.Fatalf("moved row = %v, want key b with the new upstream", row)
	}

	// Renaming names the stored alias explicitly.
	res = makeRequest(t, h.engine, http.MethodPut, modelsPath, gin.H{
		"key_id": keyBID, "from_key_id": keyBID, "from_alias": "m/1", "alias": "m/2", "upstream_model": "up-moved",
	}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("rename model = %d (body %s)", res.Code, res.Body.String())
	}
	rows = modelRows()
	if len(rows) != 1 || rows[0].(map[string]any)["alias"] != "m/2" || rows[0].(map[string]any)["key_id"] != keyBID {
		t.Fatalf("models after rename = %v, want m/2 on key b", rows)
	}

	// The same alias on another key of the same owner is a separate model.
	res = makeRequest(t, h.engine, http.MethodPut, modelsPath, gin.H{
		"key_id": keyAID, "alias": "m/1", "upstream_model": "up-own",
	}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("add same alias on another key = %d (body %s)", res.Code, res.Body.String())
	}
	if rows := modelRows(); len(rows) != 2 {
		t.Fatalf("models after reusing the alias = %v, want two rows", rows)
	}

	res = makeRequest(t, h.engine, http.MethodDelete, modelsPath, gin.H{"key_id": keyBID, "alias": "m/2"}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("delete model = %d (body %s)", res.Code, res.Body.String())
	}
	if rows := modelRows(); len(rows) != 1 {
		t.Fatalf("models after delete = %v, want the other key's row", rows)
	}

	// A key the caller does not own is the same 404 a missing key gets.
	rootKey := createTestKey(t, h, bearer(h.token), gin.H{"name": "root", "secret": keyTestSecret})
	res = makeRequest(t, h.engine, http.MethodPut, modelsPath, gin.H{
		"key_id": rootKey["id"], "alias": "foreign", "upstream_model": "up",
	}, user.headers)
	if res.Code != http.StatusNotFound {
		t.Fatalf("add model on a foreign key = %d, want 404 (body %s)", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodDelete, modelsPath, gin.H{"key_id": keyAID, "alias": "missing"}, user.headers)
	if res.Code != http.StatusNotFound {
		t.Fatalf("delete missing model = %d, want 404 (body %s)", res.Code, res.Body.String())
	}

	// The superuser's list is scoped to its own and shared keys, so the user's
	// rows do not leak into it.
	res = makeRequest(t, h.engine, http.MethodGet, modelsPath, nil, bearer(h.token))
	if rows, _ := decodeBody(t, res)["models"].([]any); len(rows) != 0 {
		t.Fatalf("superuser models = %v, want none for a user-only provider", rows)
	}
}

func TestDBAdminProviderModels_RejectsMalformedSourceKey(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)
	user := prepareKeyActor(t, h, "model-source-user", auth.RoleUser)
	key := createTestKey(t, h, user.headers, gin.H{"name": "destination", "secret": keyTestSecret})

	res := makeRequest(t, h.engine, http.MethodPut, "/admin/api/providers/"+keyTestProviderID+"/models", gin.H{
		"key_id": key["id"], "from_key_id": "not-a-uuid", "alias": "m", "upstream_model": "up",
	}, user.headers)
	if res.Code != http.StatusNotFound {
		t.Fatalf("move from malformed source key = %d, want 404 (body %s)", res.Code, res.Body.String())
	}
}

func TestDBAdminProviderModels_RoleOwnershipMatrix(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)
	const modelsPath = "/admin/api/providers/" + keyTestProviderID + "/models"
	admin := prepareKeyActor(t, h, "model-matrix-admin", auth.RoleAdmin)
	user := prepareKeyActor(t, h, "model-matrix-user", auth.RoleUser)
	rootID := insertRootUser(t, h, "model-matrix-root")
	rootToken, _ := createContractAdminToken(t, h, rootID, bearer(h.token))
	actors := []struct {
		name     string
		headers  map[string]string
		canShare bool
	}{
		{name: "superuser", headers: bearer(h.token), canShare: true},
		{name: "admin", headers: admin.headers},
		{name: "user", headers: user.headers},
		{name: "root", headers: bearer(rootToken), canShare: true},
	}

	victim := prepareKeyActor(t, h, "model-matrix-victim", auth.RoleUser)
	res := makeRequest(t, h.engine, http.MethodPost, modelsPath, gin.H{
		"alias": "victim-model", "upstream_model": "victim-up", "secret": keyTestSecret,
	}, victim.headers)
	if res.Code != http.StatusCreated {
		t.Fatalf("create victim model = %d (body %s)", res.Code, res.Body.String())
	}
	victimKeyID := decodeBody(t, res)["model"].(map[string]any)["key_id"].(string)

	for _, actor := range actors {
		t.Run(actor.name, func(t *testing.T) {
			res := makeRequest(t, h.engine, http.MethodPost, modelsPath, gin.H{
				"alias": "own-" + actor.name, "upstream_model": "own-up", "secret": keyTestSecret,
			}, actor.headers)
			if res.Code != http.StatusCreated {
				t.Fatalf("create own model = %d (body %s)", res.Code, res.Body.String())
			}
			ownKeyID := decodeBody(t, res)["model"].(map[string]any)["key_id"].(string)

			res = makeRequest(t, h.engine, http.MethodPut, modelsPath, gin.H{
				"key_id": ownKeyID, "from_key_id": victimKeyID,
				"alias": "victim-model", "upstream_model": "hijacked",
			}, actor.headers)
			if res.Code != http.StatusNotFound {
				t.Fatalf("move another owner's model = %d, want 404 (body %s)", res.Code, res.Body.String())
			}

			res = makeRequest(t, h.engine, http.MethodPost, modelsPath, gin.H{
				"alias": "shared-" + actor.name, "upstream_model": "shared-up", "shared": true,
			}, actor.headers)
			want := http.StatusForbidden
			if actor.canShare {
				want = http.StatusCreated
			}
			if res.Code != want {
				t.Fatalf("create shared model = %d, want %d (body %s)", res.Code, want, res.Body.String())
			}

			res = makeRequest(t, h.engine, http.MethodDelete, modelsPath, gin.H{
				"key_id": ownKeyID, "alias": "own-" + actor.name,
			}, actor.headers)
			if res.Code != http.StatusOK {
				t.Fatalf("delete own model = %d (body %s)", res.Code, res.Body.String())
			}
		})
	}

	res = makeRequest(t, h.engine, http.MethodGet, modelsPath, nil, victim.headers)
	rows, _ := decodeBody(t, res)["models"].([]any)
	if len(rows) != 1 || rows[0].(map[string]any)["upstream_model"] != "victim-up" {
		t.Fatalf("victim model after cross-owner attempts = %v, want unchanged victim-up", rows)
	}
}

// TestDBAdminProviderModels_CreateOwnsKey pins the hierarchy: creating a model
// creates the key that serves it, and removing the model removes that key.
func TestDBAdminProviderModels_CreateOwnsKey(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)
	user := prepareKeyActor(t, h, "model-owner", auth.RoleUser)
	const modelsPath = "/admin/api/providers/" + keyTestProviderID + "/models"

	res := makeRequest(t, h.engine, http.MethodPost, modelsPath, gin.H{
		"alias": "m/1", "upstream_model": "up", "secret": keyTestSecret,
	}, user.headers)
	if res.Code != http.StatusCreated {
		t.Fatalf("create model = %d (body %s)", res.Code, res.Body.String())
	}
	model := decodeBody(t, res)["model"].(map[string]any)
	keyID, _ := model["key_id"].(string)
	if keyID == "" || model["key_last4"] != "1234" || model["key_auth_scheme"] != "bearer" {
		t.Fatalf("created model = %v, want a bearer key ending 1234", model)
	}
	if model["alias"] != "m/1" || model["upstream_model"] != "up" {
		t.Fatalf("created model = %v, want the requested alias/upstream", model)
	}
	if actions := keyAuditActions(t, h, keyID); len(actions) != 1 || actions[0] != "key.create" {
		t.Fatalf("model create audit = %v, want [key.create]", actions)
	}

	res = makeRequest(t, h.engine, http.MethodGet, keysPath(""), nil, user.headers)
	keys, _ := decodeBody(t, res)["keys"].([]any)
	if len(keys) != 1 {
		t.Fatalf("keys after model create = %v, want the model's own key", keys)
	}
	key := keys[0].(map[string]any)
	if key["id"] != keyID || key["name"] != "m/1" {
		t.Fatalf("model key = %v, want %s named m/1", key, keyID)
	}

	res = makeRequest(t, h.engine, http.MethodDelete, modelsPath, gin.H{"key_id": keyID, "alias": "m/1"}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("delete model = %d (body %s)", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodGet, keysPath(""), nil, user.headers)
	if keys, _ := decodeBody(t, res)["keys"].([]any); len(keys) != 0 {
		t.Fatalf("keys after model delete = %v, want the model's key removed", keys)
	}
	if actions := keyAuditActions(t, h, keyID); len(actions) != 2 ||
		actions[0] != "key.create" || actions[1] != "key.delete" {
		t.Fatalf("model delete audit = %v, want [key.create key.delete]", actions)
	}

	// A provider that needs no credential creates an auth-none key.
	res = makeRequest(t, h.engine, http.MethodPost, modelsPath, gin.H{
		"alias": "no-auth", "upstream_model": "up",
	}, user.headers)
	if res.Code != http.StatusCreated {
		t.Fatalf("create model without credential = %d (body %s)", res.Code, res.Body.String())
	}
	if got := decodeBody(t, res)["model"].(map[string]any)["key_auth_scheme"]; got != "none" {
		t.Fatalf("no-credential model scheme = %v, want none", got)
	}
}

// TestDBAdminProviderModels_MultiKeyModel pins the hierarchy: one provider
// holds many models, and one model holds many keys.
func TestDBAdminProviderModels_MultiKeyModel(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)
	user := prepareKeyActor(t, h, "multi-key-model", auth.RoleUser)
	const modelsPath = "/admin/api/providers/" + keyTestProviderID + "/models"

	create := func(keyName, secret string) map[string]any {
		t.Helper()
		res := makeRequest(t, h.engine, http.MethodPost, modelsPath, gin.H{
			"alias": "m", "upstream_model": "up", "key_name": keyName, "secret": secret,
		}, user.headers)
		if res.Code != http.StatusCreated {
			t.Fatalf("create key %s = %d (body %s)", keyName, res.Code, res.Body.String())
		}
		return decodeBody(t, res)["model"].(map[string]any)
	}
	first := create("alpha", keyTestSecret)
	second := create("beta", keyTestSecret+"-two")
	if first["key_id"] == second["key_id"] {
		t.Fatalf("two keys of one model share id %v", first["key_id"])
	}
	firstID, _ := first["key_id"].(string)
	secondID, _ := second["key_id"].(string)

	rows := func() []any {
		t.Helper()
		res := makeRequest(t, h.engine, http.MethodGet, modelsPath, nil, user.headers)
		items, _ := decodeBody(t, res)["models"].([]any)
		return items
	}
	if got := rows(); len(got) != 2 {
		t.Fatalf("model rows = %v, want two keys under one model", got)
	}

	// Editing the model updates every key row.
	res := makeRequest(t, h.engine, http.MethodPut, modelsPath, gin.H{
		"alias": "m2", "from_alias": "m", "key_owner_id": user.userID, "upstream_model": "up2",
	}, user.headers)
	if res.Code != http.StatusOK || decodeBody(t, res)["updated"] != float64(2) {
		t.Fatalf("model-level update = %d %s, want two rows updated", res.Code, res.Body.String())
	}
	for _, item := range rows() {
		row := item.(map[string]any)
		if row["alias"] != "m2" || row["upstream_model"] != "up2" {
			t.Fatalf("row after model update = %v, want m2/up2", row)
		}
	}

	// Removing one key keeps the model and its other key.
	res = makeRequest(t, h.engine, http.MethodDelete, modelsPath, gin.H{
		"key_id": second["key_id"], "alias": "m2",
	}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("remove one key = %d (body %s)", res.Code, res.Body.String())
	}
	if got := rows(); len(got) != 1 {
		t.Fatalf("rows after removing one key = %v, want one", got)
	}
	if actions := keyAuditActions(t, h, secondID); len(actions) != 2 ||
		actions[0] != "key.create" || actions[1] != "key.delete" {
		t.Fatalf("detached key audit = %v, want [key.create key.delete]", actions)
	}

	// Removing the model removes every remaining key.
	res = makeRequest(t, h.engine, http.MethodDelete, modelsPath, gin.H{
		"alias": "m2", "key_owner_id": user.userID,
	}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("remove model = %d (body %s)", res.Code, res.Body.String())
	}
	if got := rows(); len(got) != 0 {
		t.Fatalf("rows after removing the model = %v, want none", got)
	}
	res = makeRequest(t, h.engine, http.MethodGet, keysPath(""), nil, user.headers)
	if keys, _ := decodeBody(t, res)["keys"].([]any); len(keys) != 0 {
		t.Fatalf("keys after removing the model = %v, want none", keys)
	}
	if actions := keyAuditActions(t, h, firstID); len(actions) != 2 ||
		actions[0] != "key.create" || actions[1] != "key.delete" {
		t.Fatalf("aggregate model delete audit = %v, want [key.create key.delete]", actions)
	}
}

// TestDBAdminKeys_ShareToggle pins the key-row share control: a superuser
// moves a key between the shared and owned scopes without losing its
// credential, and a non-superuser cannot share.
func TestDBAdminKeys_ShareToggle(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)
	const modelsPath = "/admin/api/providers/" + keyTestProviderID + "/models"

	res := makeRequest(t, h.engine, http.MethodPost, modelsPath, gin.H{
		"alias": "m", "upstream_model": "up", "secret": keyTestSecret,
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("create model = %d (body %s)", res.Code, res.Body.String())
	}
	model := decodeBody(t, res)["model"].(map[string]any)
	keyID, _ := model["key_id"].(string)

	res = makeRequest(t, h.engine, http.MethodPut, keysPath(keyID)+"/owner", gin.H{"shared": true}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("share key = %d (body %s)", res.Code, res.Body.String())
	}
	shared := decodeBody(t, res)
	if shared["owner_id"] != nil || shared["has_secret"] != true || shared["secret_last4"] != "1234" {
		t.Fatalf("shared key = %v, want an ownerless key keeping the credential", shared)
	}
	sharedID, _ := shared["id"].(string)
	if actions := keyAuditActions(t, h, keyID); len(actions) == 0 || actions[len(actions)-1] != "key.delete" {
		t.Fatalf("share audit on original key = %v, want trailing key.delete", actions)
	}

	res = makeRequest(t, h.engine, http.MethodGet, modelsPath, nil, bearer(h.token))
	rows, _ := decodeBody(t, res)["models"].([]any)
	if len(rows) != 1 || rows[0].(map[string]any)["key_owner_id"] != nil {
		t.Fatalf("models after share = %v, want the shared scope", rows)
	}

	res = makeRequest(t, h.engine, http.MethodPut, keysPath(sharedID)+"/owner", gin.H{"shared": false}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("unshare key = %d (body %s)", res.Code, res.Body.String())
	}
	if owner := decodeBody(t, res)["owner_id"]; owner != h.superuser.ID {
		t.Fatalf("unshared owner = %v, want %s", owner, h.superuser.ID)
	}
	if actions := keyAuditActions(t, h, sharedID); len(actions) == 0 || actions[len(actions)-1] != "key.delete" {
		t.Fatalf("unshare audit on shared key = %v, want trailing key.delete", actions)
	}

	user := prepareKeyActor(t, h, "share-user", auth.RoleUser)
	userModel := makeRequest(t, h.engine, http.MethodPost, modelsPath, gin.H{
		"alias": "u", "upstream_model": "up", "secret": keyTestSecret,
	}, user.headers)
	if userModel.Code != http.StatusCreated {
		t.Fatalf("user create model = %d (body %s)", userModel.Code, userModel.Body.String())
	}
	userKeyID := decodeBody(t, userModel)["model"].(map[string]any)["key_id"].(string)
	res = makeRequest(t, h.engine, http.MethodPut, keysPath(userKeyID)+"/owner", gin.H{"shared": true}, user.headers)
	if res.Code != http.StatusForbidden {
		t.Fatalf("user share key = %d, want 403 (body %s)", res.Code, res.Body.String())
	}
}

func TestDBAdminKeys_BasicAuthSecret(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)

	res := makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "basic", "auth_scheme": "basic", "secret": "not-json",
	}, bearer(h.token))
	if res.Code != http.StatusUnprocessableEntity {
		t.Fatalf("non-JSON basic secret = %d, want 422 (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "credential")

	created := createTestKey(t, h, bearer(h.token), gin.H{
		"name": "basic", "auth_scheme": "basic", "secret": keyBasicSecret,
	})
	if created["secret_last4"] != "wxyz" || created["has_secret"] != true {
		t.Fatalf("basic key = %v, want last4 of the password", created)
	}
	keyID, _ := created["id"].(string)

	var row providerstore.KeyRow
	var enc, nonce []byte
	var kver int
	var last4 string
	if err := h.pool.QueryRow(t.Context(), `
		SELECT id::text, provider_id, COALESCE(owner_id::text, ''), name, enabled,
		       auth_scheme, COALESCE(auth_header_name, ''), COALESCE(key_env, ''),
		       COALESCE(key_ref, ''), secret_enc, secret_nonce, secret_kver, secret_last4
		FROM provider_keys WHERE id = $1::uuid`, keyID).Scan(
		&row.ID, &row.ProviderID, &row.OwnerID, &row.Name, &row.Enabled,
		&row.AuthScheme, &row.AuthHeaderName, &row.KeyEnv, &row.KeyRef,
		&enc, &nonce, &kver, &last4); err != nil {
		t.Fatalf("read basic key row: %v", err)
	}
	row.SecretEnc, row.SecretNonce, row.SecretKVer, row.SecretLast4 = enc, nonce, kver, last4
	if bytes.Contains(enc, []byte("issue203")) {
		t.Fatal("basic secret ciphertext contains the plaintext username")
	}
	credential, err := providerstore.ResolveKeyCredential(t.Context(), row, h.state.keyring, nil)
	if err != nil {
		t.Fatalf("resolve basic credential: %v", err)
	}
	if credential.Basic.Username != "issue203" || credential.Basic.Password != "hunter2-wxyz" {
		t.Fatalf("resolved basic credential = %+v, want the stored JSON pair", credential.Basic)
	}

	res = makeRequest(t, h.engine, http.MethodGet, keysPath(keyID), nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("read basic key = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	assertNoKeySecretMaterial(t, decodeBody(t, res))

	res = makeRequest(t, h.engine, http.MethodPut, keysPath(keyID), gin.H{"auth_scheme": "bearer"}, bearer(h.token))
	if res.Code != http.StatusUnprocessableEntity {
		t.Fatalf("scheme change with stored secret = %d, want 422 (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "credential")
}

func TestDBAdminKeys_KeyLabelAndAliasScope(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)

	first := createTestKey(t, h, bearer(h.token), gin.H{"name": "duplicate", "secret": keyTestSecret})
	res := makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "duplicate", "secret": keyTestSecret,
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("second key with the same label = %d, want 201 (body %s)", res.Code, res.Body.String())
	}
	if secondID, _ := decodeBody(t, res)["id"].(string); secondID == "" || secondID == first["id"] {
		t.Fatalf("second key id = %q, want a fresh id distinct from %v", secondID, first["id"])
	}

	user := prepareKeyActor(t, h, "key-dup-user", auth.RoleUser)
	other := createTestKey(t, h, user.headers, gin.H{
		"name": "duplicate", "secret": keyTestSecret,
	})
	otherID, _ := other["id"].(string)

	res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "shared name", "auth_scheme": "none", "owner_id": nil,
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("create shared key = %d, want 201 (body %s)", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "shared name", "auth_scheme": "none", "owner_id": nil,
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("second shared key with the same label = %d, want 201 (body %s)", res.Code, res.Body.String())
	}

	firstID, _ := first["id"].(string)
	res = makeRequest(t, h.engine, http.MethodPut, keysPath(firstID)+"/models", gin.H{
		"models": []gin.H{
			{"alias": "issue203/*", "upstream_model": ""},
			{"alias": "gpt-issue203", "upstream_model": "gpt-4o-mini"},
		},
	}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("write models = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodGet, keysPath(firstID)+"/models", nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("read models = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	models := decodeBody(t, res)
	if items, _ := models["models"].([]any); len(items) != 2 {
		t.Fatalf("models = %v, want two mappings", models)
	}

	// Aliases are per key: another owner may reuse one, and two keys of the same
	// owner may carry the same alias without a conflict.
	res = makeRequest(t, h.engine, http.MethodPut, keysPath(otherID)+"/models", gin.H{
		"models": []gin.H{{"alias": "gpt-issue203", "upstream_model": "gpt-4o"}},
	}, user.headers)
	if res.Code != http.StatusOK {
		t.Fatalf("alias reused in another owner scope = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	second := createTestKey(t, h, bearer(h.token), gin.H{"name": "second owner key", "secret": keyTestSecret})
	secondID, _ := second["id"].(string)
	res = makeRequest(t, h.engine, http.MethodPut, keysPath(secondID)+"/models", gin.H{
		"models": []gin.H{{"alias": "gpt-issue203", "upstream_model": "gpt-4o"}},
	}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("alias reused on a second key of one owner = %d, want 200 (body %s)", res.Code, res.Body.String())
	}

	res = makeRequest(t, h.engine, http.MethodPut, keysPath(firstID)+"/models", gin.H{
		"models": []gin.H{
			{"alias": "dup-alias", "upstream_model": "a"},
			{"alias": "dup-alias", "upstream_model": "b"},
		},
	}, bearer(h.token))
	if res.Code != http.StatusBadRequest {
		t.Fatalf("duplicate alias in one payload = %d, want 400 (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "alias")

	// The failed write left the previous mappings intact.
	res = makeRequest(t, h.engine, http.MethodGet, keysPath(firstID)+"/models", nil, bearer(h.token))
	if items, _ := decodeBody(t, res)["models"].([]any); len(items) != 2 {
		t.Fatalf("models after refused write = %v, want the two original mappings", items)
	}
}

func TestDBAdminKeys_ValidationAndCredentialSources(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)

	res := makeRequest(t, h.engine, http.MethodGet, "/admin/api/providers/missing-provider/keys", nil, bearer(h.token))
	if res.Code != http.StatusNotFound {
		t.Fatalf("list keys for unknown provider = %d, want 404 (body %s)", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{"name": " ", "secret": keyTestSecret}, bearer(h.token))
	if res.Code != http.StatusBadRequest && res.Code != http.StatusUnprocessableEntity {
		t.Fatalf("empty key name = %d, want a field error (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "name")
	res = makeRequest(t, h.engine, http.MethodGet, keysPath("not-a-uuid"), nil, bearer(h.token))
	if res.Code != http.StatusNotFound {
		t.Fatalf("malformed key id = %d, want 404 (body %s)", res.Code, res.Body.String())
	}

	for _, body := range []gin.H{
		{"name": "reserved env", "key_env": "GNVIPI_MASTER_KEY"},
		{"name": "both sources", "secret": keyTestSecret, "key_env": "GNVIPI_KEY_X"},
		{"name": "none with secret", "auth_scheme": "none", "secret": keyTestSecret},
		{"name": "header without name", "auth_scheme": "header", "secret": keyTestSecret},
	} {
		res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), body, bearer(h.token))
		if res.Code != http.StatusUnprocessableEntity {
			t.Fatalf("create %v = %d, want 422 (body %s)", body["name"], res.Code, res.Body.String())
		}
		assertFieldError(t, decodeBody(t, res), "credential")
	}

	// An auth header name cannot pick its own scheme: without auth_scheme the
	// request is ambiguous, so it is refused on the auth_scheme field.
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "header name without scheme", "auth_header_name": "X-Issue203", "secret": keyTestSecret,
	}, bearer(h.token))
	if res.Code != http.StatusBadRequest {
		t.Fatalf("auth_header_name without auth_scheme = %d, want 400 (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "auth_scheme")

	// A credential with no auth_scheme defaults to bearer.
	defaulted := createTestKey(t, h, bearer(h.token), gin.H{"name": "default bearer", "secret": keyTestSecret})
	if defaulted["auth_scheme"] != providerstore.SchemeBearer {
		t.Fatalf("scheme-less credential = %v, want the bearer default", defaulted["auth_scheme"])
	}

	// An enabled non-none key needs exactly one credential source, so a scheme
	// without a secret is refused on the credential field, not by a raw DB
	// constraint error.
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "bearer without secret", "auth_scheme": "bearer",
	}, bearer(h.token))
	if res.Code != http.StatusUnprocessableEntity {
		t.Fatalf("bearer key without a credential = %d, want 422 (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "credential")

	// Switching a key to "none" while handing over a secret must not silently
	// discard the credential.
	live := createTestKey(t, h, bearer(h.token), gin.H{"name": "none transition", "secret": keyTestSecret})
	res = makeRequest(t, h.engine, http.MethodPut, keysPath(live["id"].(string)), gin.H{
		"auth_scheme": "none", "secret": keyTestSecret,
	}, bearer(h.token))
	if res.Code != http.StatusUnprocessableEntity {
		t.Fatalf("update to none with secret = %d, want 422 (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "credential")

	// A key_ref names an entry in the imported secrets file, which this gateway
	// materializes into stored ciphertext at startup and never reads again. A
	// fresh reference is therefore refused for every role, the superuser included:
	// accepting one would create a key no request can route.
	for _, caller := range []struct {
		name    string
		headers map[string]string
	}{
		{"user", prepareKeyActor(t, h, "key-ref-user", auth.RoleUser).headers},
		{"superuser", bearer(h.token)},
	} {
		res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
			"name": caller.name + " ref", "key_ref": "env:ISSUE203",
		}, caller.headers)
		if res.Code != http.StatusUnprocessableEntity {
			t.Fatalf("%s key_ref create = %d, want 422 (body %s)", caller.name, res.Code, res.Body.String())
		}
		assertFieldError(t, decodeBody(t, res), "key_ref")
	}

	// A shared key carries its own credential: sharing it with every account
	// does not remove the credential the provider requires. Its owner stays null
	// and the credential is never returned.
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(""), gin.H{
		"name": "shared bearer", "auth_scheme": "bearer", "secret": keyTestSecret, "owner_id": nil,
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("shared bearer key = %d, want 201 (body %s)", res.Code, res.Body.String())
	}
	shared := decodeBody(t, res)
	if shared["owner_id"] != nil {
		t.Fatalf("shared key owner_id = %v, want null", shared["owner_id"])
	}
	if shared["has_secret"] != true || shared["auth_scheme"] != "bearer" {
		t.Fatalf("shared key = %v, want a bearer key with a stored secret", shared)
	}
	assertNoKeySecretMaterial(t, shared)

	// Unknown provider on create is a 404, not a foreign-key 500.
	res = makeRequest(t, h.engine, http.MethodPost, "/admin/api/providers/ghost/keys", gin.H{"name": "x"}, bearer(h.token))
	if res.Code != http.StatusNotFound {
		t.Fatalf("create key for unknown provider = %d, want 404 (body %s)", res.Code, res.Body.String())
	}
}

func TestDBAdminKeys_TestEndpoint(t *testing.T) {
	h := newDBAdminHarness(t)
	basicAuth := "Basic " + base64.StdEncoding.EncodeToString([]byte("issue203:hunter2-wxyz"))
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.Header.Get("Authorization") {
		case "Bearer " + keyTestSecret, basicAuth:
			w.Header().Set("Content-Type", "application/json")
			if _, err := w.Write([]byte(`{"data":[]}`)); err != nil {
				t.Errorf("write upstream response: %v", err)
			}
		default:
			w.WriteHeader(http.StatusUnauthorized)
			if _, err := w.Write([]byte(`{"error":"bad credential"}`)); err != nil {
				t.Errorf("write upstream response: %v", err)
			}
		}
	}))
	t.Cleanup(upstream.Close)
	insertTestProvider(t, h, upstream.URL)

	key := createTestKey(t, h, bearer(h.token), gin.H{"name": "probe", "secret": keyTestSecret})
	keyID, _ := key["id"].(string)
	res := makeRequest(t, h.engine, http.MethodPost, keysPath(keyID)+"/test", nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("key test = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	result := decodeBody(t, res)
	if result["ok"] != true || result["status_code"] != float64(http.StatusOK) {
		t.Fatalf("key test result = %v, want ok with status 200", result)
	}
	assertNoKeySecretMaterial(t, result)

	// A rejected credential is a result, not an error, and never echoes the secret.
	wrong := createTestKey(t, h, bearer(h.token), gin.H{"name": "probe wrong", "secret": "sk-issue203-wrong-9999"})
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(wrong["id"].(string))+"/test", nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("key test rejection = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	rejected := decodeBody(t, res)
	if rejected["ok"] != false || rejected["status_code"] != float64(http.StatusUnauthorized) || rejected["status"] != "auth_failure" {
		t.Fatalf("rejected key test = %v, want auth_failure 401", rejected)
	}
	assertNoKeySecretMaterial(t, rejected, "sk-issue203-wrong-9999")

	basic := createTestKey(t, h, bearer(h.token), gin.H{
		"name": "probe basic", "auth_scheme": "basic", "secret": keyBasicSecret,
	})
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(basic["id"].(string))+"/test", nil, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("basic key test = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	basicResult := decodeBody(t, res)
	if basicResult["ok"] != true {
		t.Fatalf("basic key test = %v, want ok", basicResult)
	}
	assertNoKeySecretMaterial(t, basicResult, "hunter2-wxyz", "issue203:hunter2-wxyz")

	// A key without any credential cannot be probed.
	noneKey := createTestKey(t, h, bearer(h.token), gin.H{"name": "probe none", "auth_scheme": "none"})
	res = makeRequest(t, h.engine, http.MethodPost, keysPath(noneKey["id"].(string))+"/test", nil, bearer(h.token))
	if res.Code != http.StatusUnprocessableEntity {
		t.Fatalf("key test without credential = %d, want 422 (body %s)", res.Code, res.Body.String())
	}
	assertFieldError(t, decodeBody(t, res), "credential")
}

// TestDBAdminKeys_ModelPayloadCanonicalValidation keeps rows that the snapshot
// loader would reject out of the database: the canonical validator runs inside
// ReplaceKeyModels, not a weaker request-local copy.
func TestDBAdminKeys_ModelPayloadCanonicalValidation(t *testing.T) {
	h := newDBAdminHarness(t)
	insertTestProvider(t, h, keyTestProviderURL)
	key := createTestKey(t, h, bearer(h.token), gin.H{"name": "canonical models", "secret": keyTestSecret})
	keyID, _ := key["id"].(string)

	res := makeRequest(t, h.engine, http.MethodPut, keysPath(keyID)+"/models", gin.H{
		"models": []gin.H{{"alias": "gpt-issue203", "upstream_model": "gpt-4o"}},
	}, bearer(h.token))
	if res.Code != http.StatusOK {
		t.Fatalf("seed models = %d, want 200 (body %s)", res.Code, res.Body.String())
	}

	for _, tc := range []struct {
		name  string
		model gin.H
	}{
		{"alias with space", gin.H{"alias": "bad alias", "upstream_model": "m"}},
		{"empty fallback", gin.H{"alias": "a", "upstream_model": "m", "fallbacks": []string{""}}},
		{"wildcard fallback", gin.H{"alias": "a", "upstream_model": "m", "fallbacks": []string{"*"}}},
		{"status out of range", gin.H{"alias": "a", "upstream_model": "m", "fallback_statuses": []int{99}}},
		{"legacy position overflow", gin.H{"alias": "a", "upstream_model": "m", "legacy_position": 2147483648}},
	} {
		res = makeRequest(t, h.engine, http.MethodPut, keysPath(keyID)+"/models", gin.H{
			"models": []gin.H{tc.model},
		}, bearer(h.token))
		if res.Code != http.StatusUnprocessableEntity {
			t.Fatalf("%s = %d, want 422 (body %s)", tc.name, res.Code, res.Body.String())
		}
		assertFieldError(t, decodeBody(t, res), "models")
	}

	res = makeRequest(t, h.engine, http.MethodGet, keysPath(keyID)+"/models", nil, bearer(h.token))
	if items, _ := decodeBody(t, res)["models"].([]any); len(items) != 1 {
		t.Fatalf("models after rejected writes = %v, want the seed mapping", items)
	}
}
