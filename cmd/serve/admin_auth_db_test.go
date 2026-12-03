package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/minhhhduc/gnvipi/internal/auth"
	"github.com/minhhhduc/gnvipi/migrations"
)

const (
	dbSuperuserUsername = "owner"
	dbSuperuserPassword = "Crimson-Harbor7-Velvet!"
	dbUserPassword      = "Tundra-Lantern7-Cobalt!"
	dbTestOrigin        = "http://127.0.0.1:8080"
)

// dbAdminHarness is the production admin wiring backed by a real PostgreSQL
// server: migrations, identity tables, sessions, tokens and audit rows.
type dbAdminHarness struct {
	engine    *gin.Engine
	pool      *pgxpool.Pool
	prefs     *modelPrefs
	state     *authState
	superuser *auth.User
	token     string
}

// newDBAdminHarness applies the real migrations and wires the admin API exactly
// as run() does in database mode. It skips unless GNVIPI_TEST_DATABASE_URL
// points at a disposable database.
func newDBAdminHarness(t *testing.T) *dbAdminHarness {
	t.Helper()
	dsn := os.Getenv("GNVIPI_TEST_DATABASE_URL")
	if dsn == "" {
		if os.Getenv("GNVIPI_REQUIRE_DB_TESTS") == "true" {
			t.Fatal("GNVIPI_TEST_DATABASE_URL is required when GNVIPI_REQUIRE_DB_TESTS=true")
		}
		t.Skip("GNVIPI_TEST_DATABASE_URL is not set; skipping DB-backed admin API tests")
	}
	ctx := t.Context()
	pool := newAdminTestPool(t, dsn)
	password, err := loadPasswordHashConfig(os.LookupEnv)
	if err != nil {
		t.Fatalf("load password hash configuration: %v", err)
	}
	state := newAuthState(pool, &password)
	state.keyring = newAdminKeyring(t)
	// The harness serves http://127.0.0.1:8080, i.e. a loopback bind, which is
	// the one configuration where plaintext cookies are allowed.
	state.loopbackBind = true
	superuser, err := auth.CreateFirstSuperuser(ctx, pool, auth.CreateSuperuserInput{
		Username:    dbSuperuserUsername,
		Email:       "owner@example.test",
		DisplayName: "Superuser",
		Password:    dbSuperuserPassword,
	}, state.password)
	if err != nil {
		t.Fatalf("create superuser: %v", err)
	}
	expiry := time.Now().Add(time.Hour)
	token, _, err := auth.CreateAPIToken(ctx, pool, auth.CreateAPITokenInput{
		UserID: superuser.ID,
		Kind:   auth.TokenKindAdmin,
		Name:   "harness",
		Scope:  auth.ScopeWrite,
		Expiry: auth.TokenExpiry{At: &expiry},
		Now:    time.Now(),
	})
	if err != nil {
		t.Fatalf("create harness token: %v", err)
	}

	gin.SetMode(gin.TestMode)
	prefs := setupTestPrefs(t)
	prefs.catalogRead = pool
	prefs.catalogWrite = pool
	engine := gin.New()
	engine.Use(adminAPIAuthorization(state))
	registerAdminAPIRoutes(engine, prefs, nil, nil, state)
	return &dbAdminHarness{engine: engine, pool: pool, prefs: prefs, state: state, superuser: superuser, token: token}
}

// adminTestDDLBase is the production schema up to the root account, with the
// hardcoded public search_path in 0001 rewritten so the schema installs into a
// throwaway schema. adminTestDDL appends the superuser rename on top; the
// runtime-grants test needs the two halves separated so 0002 executes in the
// same order as a real upgrade, against the pre-rename function name.
func adminTestDDLBase(schema string) (string, error) {
	raw, err := migrations.FS.ReadFile("0001_init.up.sql")
	if err != nil {
		return "", err
	}
	catalog, err := migrations.FS.ReadFile("0003_nvidia_catalog.up.sql")
	if err != nil {
		return "", err
	}
	routing, err := migrations.FS.ReadFile("0004_user_routing_prefs.up.sql")
	if err != nil {
		return "", err
	}
	nameLabel, err := migrations.FS.ReadFile("0005_key_name_label.up.sql")
	if err != nil {
		return "", err
	}
	rootAccount, err := migrations.FS.ReadFile("0006_root_account.up.sql")
	if err != nil {
		return "", err
	}
	ddl := strings.ReplaceAll(string(raw), "SET search_path = public, pg_temp", "SET search_path = "+schema+", pg_temp")
	return ddl + "\n" + string(catalog) + "\n" + string(routing) + "\n" + string(nameLabel) + "\n" + string(rootAccount), nil
}

// adminTestDDL is the current production schema: the base schema plus the
// owner-to-superuser rename.
func adminTestDDL(schema string) (string, error) {
	base, err := adminTestDDLBase(schema)
	if err != nil {
		return "", err
	}
	superuserRole, err := migrations.FS.ReadFile("0007_superuser_role.up.sql")
	if err != nil {
		return "", err
	}
	guardRootPromotion, err := migrations.FS.ReadFile("0008_guard_root_promotion.up.sql")
	if err != nil {
		return "", err
	}
	catalogInvalidation, err := migrations.FS.ReadFile("0009_nvidia_catalog_invalidation.up.sql")
	if err != nil {
		return "", err
	}
	maintGrants, err := migrations.FS.ReadFile("0010_maintenance_catalog_grants.up.sql")
	if err != nil {
		return "", err
	}
	tokenRevealCipher, err := migrations.FS.ReadFile("0011_api_token_reveal_cipher.up.sql")
	if err != nil {
		return "", err
	}
	sharedKeyCredentials, err := migrations.FS.ReadFile("0012_shared_key_credentials.up.sql")
	if err != nil {
		return "", err
	}
	keyModelAliases, err := migrations.FS.ReadFile("0013_key_models_key_alias.up.sql")
	if err != nil {
		return "", err
	}
	return base + "\n" + string(superuserRole) + "\n" + string(guardRootPromotion) + "\n" + string(catalogInvalidation) + "\n" + string(maintGrants) + "\n" + string(tokenRevealCipher) + "\n" + string(sharedKeyCredentials) + "\n" + string(keyModelAliases), nil
}

// newAdminTestPool installs the production schema into a throwaway schema, so
// these tests never touch the shared public tables other packages' DB tests use.
func newAdminTestPool(t *testing.T, dsn string) *pgxpool.Pool {
	t.Helper()
	ctx := t.Context()
	admin, err := pgxpool.New(ctx, dsn)
	if err != nil {
		t.Fatalf("connect admin pool: %v", err)
	}
	var suffix [8]byte
	if _, err := rand.Read(suffix[:]); err != nil {
		admin.Close()
		t.Fatalf("schema suffix: %v", err)
	}
	schema := "serve_admin_test_" + hex.EncodeToString(suffix[:])
	if _, err := admin.Exec(ctx, "CREATE EXTENSION IF NOT EXISTS citext"); err != nil {
		admin.Close()
		t.Fatalf("create citext extension: %v", err)
	}
	if _, err := admin.Exec(ctx, "CREATE SCHEMA "+schema); err != nil {
		admin.Close()
		t.Fatalf("create schema: %v", err)
	}

	cfg, err := pgxpool.ParseConfig(dsn)
	if err != nil {
		admin.Close()
		t.Fatalf("parse dsn: %v", err)
	}
	if cfg.ConnConfig.RuntimeParams == nil {
		cfg.ConnConfig.RuntimeParams = make(map[string]string)
	}
	// Tag this package's connections so listener assertions count only the
	// watchers this test package owns, not ones opened by another package that
	// shares GNVIPI_TEST_DATABASE_URL.
	cfg.ConnConfig.RuntimeParams["application_name"] = serveTestApplicationName
	cfg.AfterConnect = func(ctx context.Context, c *pgx.Conn) error {
		_, err := c.Exec(ctx, "SET search_path TO "+schema+", public")
		return err
	}
	pool, err := pgxpool.NewWithConfig(ctx, cfg)
	if err != nil {
		admin.Close()
		t.Fatalf("connect test pool: %v", err)
	}
	t.Cleanup(func() {
		pool.Close()
		_, _ = admin.Exec(context.Background(), "DROP SCHEMA IF EXISTS "+schema+" CASCADE") //nolint:errcheck // best-effort cleanup
		admin.Close()
	})
	ddl, err := adminTestDDL(schema)
	if err != nil {
		t.Fatalf("read embedded migration: %v", err)
	}
	if _, err := pool.Exec(ctx, ddl); err != nil {
		t.Fatalf("install admin test schema: %v", err)
	}
	return pool
}

func decodeBody(t *testing.T, res *httptest.ResponseRecorder) map[string]any {
	t.Helper()
	var body map[string]any
	if err := json.Unmarshal(res.Body.Bytes(), &body); err != nil {
		t.Fatalf("unmarshal %d: %v (body %s)", res.Code, err, res.Body.String())
	}
	return body
}

func assertNoPasswordMaterial(t *testing.T, value any, secrets ...string) {
	t.Helper()
	var walk func(any)
	walk = func(value any) {
		switch value := value.(type) {
		case map[string]any:
			for key, nested := range value {
				switch strings.ToLower(key) {
				case "password", "current_password", "old_password", "new_password", "password_hash":
					t.Fatalf("password field %q exposed in %#v", key, value)
				}
				walk(nested)
			}
		case []any:
			for _, nested := range value {
				walk(nested)
			}
		case string:
			if strings.HasPrefix(value, "$argon2id$") {
				t.Fatalf("Argon2 hash exposed: %q", value)
			}
			for _, secret := range secrets {
				if secret != "" && strings.Contains(value, secret) {
					t.Fatalf("submitted password exposed: %q", value)
				}
			}
		}
	}
	walk(value)
}

// cookieValue returns the value a browser keeps. A response may also carry an
// expired same-name cookie (used to clear the legacy Path=/admin pair), and a
// browser deletes that one instead of storing it.
func cookieValue(res *httptest.ResponseRecorder, name string) string {
	for _, c := range res.Result().Cookies() {
		if c.Name == name && c.Value != "" && c.MaxAge >= 0 {
			return c.Value
		}
	}
	return ""
}

// cookieAuth is the header set a browser sends on a cookie-authenticated
// request: session cookie, CSRF double-submit pair, matching Origin.
func cookieAuth(session, csrf string) map[string]string {
	return map[string]string{
		"Cookie":            auth.SessionCookieName + "=" + session + "; " + auth.CSRFCookieName + "=" + csrf,
		auth.CSRFHeaderName: csrf,
		"Origin":            dbTestOrigin,
	}
}

func bearer(raw string) map[string]string {
	return map[string]string{"Authorization": "Bearer " + raw}
}

func (h *dbAdminHarness) login(t *testing.T, username, password string) (session, csrf string) {
	t.Helper()
	res := makeRequest(t, h.engine, http.MethodPost, adminLoginPath, gin.H{"username": username, "password": password}, nil)
	if res.Code != http.StatusOK {
		t.Fatalf("login %s = %d, want 200 (body %s)", username, res.Code, res.Body.String())
	}
	body := decodeBody(t, res)
	session = cookieValue(res, auth.SessionCookieName)
	csrf, _ = body["csrf_token"].(string)
	if session == "" || csrf == "" {
		t.Fatalf("login %s did not set session and CSRF credentials (body %s)", username, res.Body.String())
	}
	return session, csrf
}

func TestDBAdminAuth_LoginSessionLogout(t *testing.T) {
	h := newDBAdminHarness(t)

	// Unauthenticated access to an identity route is refused before any handler.
	res := makeRequest(t, h.engine, http.MethodGet, "/admin/api/users", nil, nil)
	if res.Code != http.StatusUnauthorized || decodeBody(t, res)["code"] != "authentication_required" {
		t.Fatalf("anonymous GET /admin/api/users = %d %s, want 401 authentication_required", res.Code, res.Body.String())
	}

	res = makeRequest(t, h.engine, http.MethodPost, adminLoginPath, gin.H{"username": dbSuperuserUsername, "password": "Definitely-Not-The-Password9!"}, nil)
	if res.Code != http.StatusUnauthorized || decodeBody(t, res)["code"] != "invalid_credentials" {
		t.Fatalf("login with wrong password = %d %s, want 401 invalid_credentials", res.Code, res.Body.String())
	}

	session, csrf := h.login(t, dbSuperuserUsername, dbSuperuserPassword)

	res = makeRequest(t, h.engine, http.MethodGet, adminSessionPath, nil, map[string]string{
		"Cookie": auth.SessionCookieName + "=" + session,
	})
	if res.Code != http.StatusOK {
		t.Fatalf("GET %s = %d, want 200 (body %s)", adminSessionPath, res.Code, res.Body.String())
	}
	user, _ := decodeBody(t, res)["user"].(map[string]any)
	if user["id"] != h.superuser.ID || user["role"] != string(auth.RoleSuperuser) {
		t.Fatalf("session identity = %v, want superuser %s", user, h.superuser.ID)
	}

	// Signing in again from a browser that still holds the old cookie rotates
	// the session: the superseded token stops working immediately.
	res = makeRequest(t, h.engine, http.MethodPost, adminLoginPath, gin.H{
		"username": dbSuperuserUsername,
		"password": dbSuperuserPassword,
	}, map[string]string{"Cookie": auth.SessionCookieName + "=" + session})
	if res.Code != http.StatusOK {
		t.Fatalf("second login = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	rotated := cookieValue(res, auth.SessionCookieName)
	rotatedCSRF, _ := decodeBody(t, res)["csrf_token"].(string)
	if rotated == "" || rotated == session || rotatedCSRF == "" {
		t.Fatalf("second login did not rotate the session token (old %q, new %q)", session, rotated)
	}
	res = makeRequest(t, h.engine, http.MethodGet, adminSessionPath, nil, cookieAuth(session, csrf))
	if res.Code != http.StatusUnauthorized {
		t.Fatalf("superseded session = %d, want 401 (body %s)", res.Code, res.Body.String())
	}
	session, csrf = rotated, rotatedCSRF

	res = makeRequest(t, h.engine, http.MethodPost, adminLogoutPath, nil, cookieAuth(session, csrf))
	if res.Code != http.StatusNoContent {
		t.Fatalf("POST %s = %d, want 204 (body %s)", adminLogoutPath, res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodGet, adminSessionPath, nil, cookieAuth(session, csrf))
	if res.Code != http.StatusUnauthorized {
		t.Fatalf("session after logout = %d, want 401 (body %s)", res.Code, res.Body.String())
	}
}

func TestDBAdminAuth_RoleAndMustChangePassword(t *testing.T) {
	h := newDBAdminHarness(t)

	res := makeRequest(t, h.engine, http.MethodPost, "/admin/api/users", gin.H{
		"username": "viewer",
		"role":     string(auth.RoleUser),
		"password": dbUserPassword,
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("owner create user = %d, want 201 (body %s)", res.Code, res.Body.String())
	}
	created := decodeBody(t, res)
	viewerID, _ := created["id"].(string)
	if viewerID == "" || created["must_change_password"] != true {
		t.Fatalf("created user = %v, want an id and must_change_password", created)
	}

	session, csrf := h.login(t, "viewer", dbUserPassword)

	// A fresh account cannot use the console until the password changes.
	res = makeRequest(t, h.engine, http.MethodGet, "/admin/api/users", nil, cookieAuth(session, csrf))
	if res.Code != http.StatusForbidden || decodeBody(t, res)["code"] != "password_change_required" {
		t.Fatalf("GET /admin/api/users before password change = %d %s, want 403 password_change_required", res.Code, res.Body.String())
	}

	res = makeRequest(t, h.engine, http.MethodPost, adminPasswordPath, gin.H{
		"current_password": dbUserPassword,
		"new_password":     "Nimbus-Falcon4-Ember!",
	}, cookieAuth(session, csrf))
	if res.Code != http.StatusNoContent {
		t.Fatalf("POST %s = %d, want 204 (body %s)", adminPasswordPath, res.Code, res.Body.String())
	}

	// Still a role denial: the account may only reach itself.
	res = makeRequest(t, h.engine, http.MethodGet, "/admin/api/users", nil, cookieAuth(session, csrf))
	if res.Code != http.StatusForbidden || decodeBody(t, res)["code"] != "forbidden" {
		t.Fatalf("user GET /admin/api/users = %d %s, want 403 forbidden", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodGet, "/admin/api/users/"+viewerID, nil, cookieAuth(session, csrf))
	if res.Code != http.StatusOK {
		t.Fatalf("user GET own record = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodGet, "/admin/api/users/"+h.superuser.ID, nil, cookieAuth(session, csrf))
	if res.Code != http.StatusNotFound {
		t.Fatalf("user GET owner record = %d, want 404 (body %s)", res.Code, res.Body.String())
	}
}

func TestDBAdminAuth_TokenScopeAndUndeclaredRoute(t *testing.T) {
	h := newDBAdminHarness(t)

	res := makeRequest(t, h.engine, http.MethodPost, "/admin/api/tokens", gin.H{
		"name":       "reader",
		"kind":       string(auth.TokenKindAdmin),
		"scope":      string(auth.ScopeRead),
		"expires_at": time.Now().Add(time.Hour).UTC().Format(time.RFC3339),
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("create read token = %d, want 201 (body %s)", res.Code, res.Body.String())
	}
	raw, _ := decodeBody(t, res)["token"].(string)
	if raw == "" {
		t.Fatal("token creation did not return the plaintext token")
	}

	res = makeRequest(t, h.engine, http.MethodGet, "/admin/api/users", nil, bearer(raw))
	if res.Code != http.StatusOK {
		t.Fatalf("read token GET /admin/api/users = %d, want 200 (body %s)", res.Code, res.Body.String())
	}
	res = makeRequest(t, h.engine, http.MethodPost, "/admin/api/users", gin.H{
		"username": "sideeffect",
		"role":     string(auth.RoleUser),
		"password": dbUserPassword,
	}, bearer(raw))
	if res.Code != http.StatusForbidden || decodeBody(t, res)["code"] != "insufficient_scope" {
		t.Fatalf("read token POST /admin/api/users = %d %s, want 403 insufficient_scope", res.Code, res.Body.String())
	}

	// A route with no declaration in the permission table fails closed.
	ghost := gin.New()
	ghost.Use(adminAPIAuthorization(h.state))
	ghost.GET("/admin/api/ghost", func(c *gin.Context) { c.Status(http.StatusOK) })
	res = makeRequest(t, ghost, http.MethodGet, "/admin/api/ghost", nil, bearer(h.token))
	if res.Code != http.StatusInternalServerError || decodeBody(t, res)["code"] != "undeclared_route" {
		t.Fatalf("undeclared admin route = %d %s, want 500 undeclared_route", res.Code, res.Body.String())
	}
}

func TestDBAdminAuth_ExplicitBearerTakesPrecedenceOverCookie(t *testing.T) {
	h := newDBAdminHarness(t)
	session, _ := h.login(t, dbSuperuserUsername, dbSuperuserPassword)

	res := makeRequest(t, h.engine, http.MethodPost, "/admin/api/users", gin.H{
		"username": "bearer-wins",
		"role":     string(auth.RoleUser),
		"password": dbUserPassword,
	}, map[string]string{
		"Authorization": "Bearer " + h.token,
		"Cookie":        auth.SessionCookieName + "=" + session,
	})
	if res.Code != http.StatusCreated {
		t.Fatalf("bearer plus cookie POST = %d, want 201 without CSRF (body %s)", res.Code, res.Body.String())
	}

	res = makeRequest(t, h.engine, http.MethodGet, adminSessionPath, nil, map[string]string{
		"Authorization": "not-bearer",
		"Cookie":        auth.SessionCookieName + "=" + session,
	})
	if res.Code != http.StatusUnauthorized {
		t.Fatalf("malformed explicit authorization plus valid cookie = %d, want 401 (body %s)", res.Code, res.Body.String())
	}
}

func TestDBAdminAuth_AuditTrail(t *testing.T) {
	h := newDBAdminHarness(t)

	res := makeRequest(t, h.engine, http.MethodPost, "/admin/api/users", gin.H{
		"username": "audited",
		"role":     string(auth.RoleUser),
		"password": dbUserPassword,
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("create user = %d, want 201 (body %s)", res.Code, res.Body.String())
	}
	created := decodeBody(t, res)
	userID, _ := created["id"].(string)
	assertNoPasswordMaterial(t, created, dbUserPassword)

	// The write used the owner's admin token, so actor_id names that token while
	// user_id indexes the account affected by the mutation.
	var actorType, actorID, subjectUser, targetType, targetID string
	err := h.pool.QueryRow(t.Context(),
		`SELECT actor_type, actor_id::text, user_id::text, target_type, target_id FROM audit_log WHERE action = 'user.create' AND target_id = $1`,
		userID).Scan(&actorType, &actorID, &subjectUser, &targetType, &targetID)
	if err != nil {
		t.Fatalf("read user.create audit row: %v", err)
	}
	if actorType != "token" || actorID == "" || subjectUser != userID || targetType != "user" || targetID != userID {
		t.Fatalf("audit row = %s/%s subject %s target %s/%s, want token/<token id> subject %s target user/%s", actorType, actorID, subjectUser, targetType, targetID, userID, userID)
	}

	res = makeRequest(t, h.engine, http.MethodPost, "/admin/api/tokens", gin.H{
		"name":    "audited gateway token",
		"kind":    string(auth.TokenKindGateway),
		"user_id": userID,
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("create target token = %d, want 201 (body %s)", res.Code, res.Body.String())
	}
	createdTokenID, _ := decodeBody(t, res)["id"].(string)
	var tokenSubject string
	if err := h.pool.QueryRow(t.Context(),
		`SELECT user_id::text FROM audit_log WHERE action = 'token.create' AND target_id = $1`,
		createdTokenID).Scan(&tokenSubject); err != nil {
		t.Fatalf("read token.create audit row: %v", err)
	}
	if tokenSubject != userID {
		t.Fatalf("token.create subject = %s, want target user %s", tokenSubject, userID)
	}

	// An owner reset over the API must name the acting token too; only the CLI
	// reset legitimately records actor_type = 'system'.
	res = makeRequest(t, h.engine, http.MethodPost, "/admin/api/users/"+userID+"/password", gin.H{
		"password": dbUserPassword,
	}, bearer(h.token))
	if res.Code != http.StatusNoContent {
		t.Fatalf("owner reset = %d, want 204 (body %s)", res.Code, res.Body.String())
	}
	var resetActor, resetActorID, resetUser string
	err = h.pool.QueryRow(t.Context(),
		`SELECT actor_type, actor_id::text, user_id::text FROM audit_log WHERE action = 'user.password_reset' AND target_id = $1`,
		userID).Scan(&resetActor, &resetActorID, &resetUser)
	if err != nil {
		t.Fatalf("read user.password_reset audit row: %v", err)
	}
	if resetActor != "token" || resetActorID == "" || resetUser != userID {
		t.Fatalf("reset audit row = %s/%s user %s, want token/<token id> user %s", resetActor, resetActorID, resetUser, userID)
	}

	const changedPassword = "Quartz-Meadow8-Signal!"
	res = makeRequest(t, h.engine, http.MethodPost, adminPasswordPath, gin.H{
		"current_password": dbSuperuserPassword,
		"new_password":     changedPassword,
	}, bearer(h.token))
	if res.Code != http.StatusNoContent {
		t.Fatalf("bearer password change = %d, want 204 (body %s)", res.Code, res.Body.String())
	}
	var changeActor, changeActorID string
	err = h.pool.QueryRow(t.Context(),
		`SELECT actor_type, actor_id::text FROM audit_log WHERE action = 'user.password_change' AND target_id = $1 ORDER BY id DESC LIMIT 1`,
		h.superuser.ID).Scan(&changeActor, &changeActorID)
	if err != nil {
		t.Fatalf("read user.password_change audit row: %v", err)
	}
	if changeActor != "token" || changeActorID == "" {
		t.Fatalf("password change actor = %s/%s, want token/<token id>", changeActor, changeActorID)
	}
	rows, err := h.pool.Query(t.Context(), `SELECT details::text FROM audit_log WHERE action LIKE 'user.%'`)
	if err != nil {
		t.Fatalf("read user audit details: %v", err)
	}
	defer rows.Close()
	for rows.Next() {
		var raw string
		if err := rows.Scan(&raw); err != nil {
			t.Fatalf("scan user audit details: %v", err)
		}
		var details map[string]any
		if err := json.Unmarshal([]byte(raw), &details); err != nil {
			t.Fatalf("decode user audit details: %v", err)
		}
		assertNoPasswordMaterial(t, details, dbUserPassword, dbSuperuserPassword, changedPassword)
	}
	if err := rows.Err(); err != nil {
		t.Fatalf("iterate user audit details: %v", err)
	}

}

// TestDBAdminAuth_PlaintextLoginRequiresLoopback pins the transport rule: the
// new password endpoint must not be weaker than the file-token login it
// replaces, which has always refused cleartext logins off loopback.
func TestDBAdminAuth_PlaintextLoginRequiresLoopback(t *testing.T) {
	h := newDBAdminHarness(t)

	exposed := *h.state
	exposed.loopbackBind = false
	engine := gin.New()
	engine.Use(adminAPIAuthorization(&exposed))
	registerAdminAPIRoutes(engine, setupTestPrefs(t), nil, nil, &exposed)

	res := makeRequest(t, engine, http.MethodPost, adminLoginPath, gin.H{
		"username": dbSuperuserUsername,
		"password": dbSuperuserPassword,
	}, nil)
	if res.Code != http.StatusForbidden || decodeBody(t, res)["code"] != "https_required" {
		t.Fatalf("plaintext login on a public bind = %d %s, want 403 https_required", res.Code, res.Body.String())
	}

	// A session cookie captured elsewhere must not be replayed over plaintext.
	res = makeRequest(t, engine, http.MethodGet, adminSessionPath, nil, map[string]string{
		"Cookie": auth.SessionCookieName + "=whatever",
	})
	if res.Code != http.StatusForbidden || decodeBody(t, res)["code"] != "https_required" {
		t.Fatalf("plaintext session read on a public bind = %d %s, want 403 https_required", res.Code, res.Body.String())
	}
}

func TestDBAdminAuth_LogoutReportsRevocationFailure(t *testing.T) {
	h := newDBAdminHarness(t)
	h.pool.Close()

	engine := gin.New()
	engine.POST(adminLogoutPath, handleAdminLogout(h.state))
	res := makeRequest(t, engine, http.MethodPost, adminLogoutPath, nil, map[string]string{
		"Cookie": auth.SessionCookieName + "=known-session",
	})
	if res.Code != http.StatusInternalServerError {
		t.Fatalf("logout with unavailable session store = %d, want 500 (body %s)", res.Code, res.Body.String())
	}
}

// TestDBAdminAuth_LockoutDoesNotRevealAccounts keeps the lock threshold
// identical for existing and unknown usernames: a 429 reachable only for real
// accounts would turn sign-in into an existence oracle.
func TestDBAdminAuth_LockoutDoesNotRevealAccounts(t *testing.T) {
	h := newDBAdminHarness(t)

	res := makeRequest(t, h.engine, http.MethodPost, "/admin/api/users", gin.H{
		"username": "known",
		"role":     string(auth.RoleUser),
		"password": dbUserPassword,
	}, bearer(h.token))
	if res.Code != http.StatusCreated {
		t.Fatalf("create user = %d, want 201 (body %s)", res.Code, res.Body.String())
	}

	fail := func(username string) int {
		t.Helper()
		return makeRequest(t, h.engine, http.MethodPost, adminLoginPath, gin.H{
			"username": username,
			"password": "Wrong-Guess7-Anchor!",
		}, nil).Code
	}
	for _, username := range []string{"known", "ghost"} {
		for i := 0; i < 5; i++ {
			if code := fail(username); code != http.StatusUnauthorized {
				t.Fatalf("failure %d for %q = %d, want 401", i+1, username, code)
			}
		}
		if code := fail(username); code != http.StatusTooManyRequests {
			t.Fatalf("sixth failure for %q = %d, want 429", username, code)
		}
	}
}

func TestDBAdminAuth_OversizedLoginUsernameIsBounded(t *testing.T) {
	h := newDBAdminHarness(t)
	username := strings.Repeat("x", 1024)
	res := makeRequest(t, h.engine, http.MethodPost, adminLoginPath, gin.H{
		"username": username,
		"password": "Wrong-Guess7-Anchor!",
	}, nil)
	if res.Code != http.StatusUnauthorized {
		t.Fatalf("oversized username login = %d, want 401 (body %s)", res.Code, res.Body.String())
	}
	var storedLength int
	if err := h.pool.QueryRow(t.Context(), `SELECT length(username) FROM login_attempts ORDER BY id DESC LIMIT 1`).Scan(&storedLength); err != nil {
		t.Fatalf("read oversized login attempt: %v", err)
	}
	if storedLength > 64 {
		t.Fatalf("stored login username length = %d, want <= 64", storedLength)
	}
}

func TestDBAdminAuth_CreateUserValidatesBoundedFields(t *testing.T) {
	h := newDBAdminHarness(t)
	for _, tc := range []struct {
		name  string
		body  gin.H
		field string
	}{
		{
			name:  "short username",
			body:  gin.H{"username": "ab", "password": dbUserPassword},
			field: "username",
		},
		{
			name:  "long display name",
			body:  gin.H{"username": "bounded-user", "display_name": strings.Repeat("x", 201), "password": dbUserPassword},
			field: "display_name",
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			res := makeRequest(t, h.engine, http.MethodPost, "/admin/api/users", tc.body, bearer(h.token))
			if res.Code != http.StatusBadRequest || decodeBody(t, res)["field"] != tc.field {
				t.Fatalf("create user = %d %s, want 400 field %s", res.Code, res.Body.String(), tc.field)
			}
		})
	}
}

func TestVerifyAdminCookieWriteSkipsSafeMethods(t *testing.T) {
	for _, method := range []string{http.MethodGet, http.MethodHead, http.MethodOptions} {
		t.Run(method, func(t *testing.T) {
			c, _ := gin.CreateTestContext(httptest.NewRecorder())
			c.Request = httptest.NewRequestWithContext(t.Context(), method, dbTestOrigin+adminSessionPath, http.NoBody)
			if failure := verifyAdminCookieWrite(c); failure != nil {
				t.Fatalf("safe %s request required CSRF: %+v", method, failure)
			}
		})
	}
}

func TestDBAdminAuth_RehashDoesNotOverwriteChangedPassword(t *testing.T) {
	h := newDBAdminHarness(t)
	replacement, err := auth.HashPassword("Quartz-Meadow8-Signal!", h.state.password.Params, h.state.password.Pepper)
	if err != nil {
		t.Fatalf("hash replacement password: %v", err)
	}
	if _, err := h.pool.Exec(t.Context(), `UPDATE users SET password_hash = $2 WHERE id = $1::uuid`, h.superuser.ID, replacement); err != nil {
		t.Fatalf("replace password hash: %v", err)
	}

	adminRehashPassword(t.Context(), h.state, h.superuser.ID, dbSuperuserPassword, h.superuser.PasswordHash)
	var got string
	if err := h.pool.QueryRow(t.Context(), `SELECT password_hash FROM users WHERE id = $1::uuid`, h.superuser.ID).Scan(&got); err != nil {
		t.Fatalf("read password hash: %v", err)
	}
	if got != replacement {
		t.Fatal("login rehash overwrote a concurrently changed password")
	}
}

func TestDBAdminAuth_LoginRehashesPreviousPepperAndParameters(t *testing.T) {
	for _, tc := range []struct {
		name          string
		currentPepper string
		oldPepper     string
	}{
		{name: "rotated pepper", currentPepper: "new-deployment-pepper", oldPepper: "old-deployment-pepper"},
		{name: "previously unpeppered", currentPepper: "new-deployment-pepper", oldPepper: ""},
		{name: "legacy trimmed whitespace", currentPepper: "  deployment pepper  ", oldPepper: "deployment pepper"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			t.Setenv(pepperEnv, tc.currentPepper)
			t.Setenv(previousPepperEnv, tc.oldPepper)
			h := newDBAdminHarness(t)

			stale, err := auth.HashPassword(dbSuperuserPassword, auth.Params{
				Memory: 8192, Iterations: 1, Parallelism: 1, SaltLength: 16, KeyLength: 32,
			}, []byte(tc.oldPepper))
			if err != nil {
				t.Fatalf("hash stale password: %v", err)
			}
			if _, err := h.pool.Exec(t.Context(), `UPDATE users SET password_hash = $2 WHERE id = $1::uuid`, h.superuser.ID, stale); err != nil {
				t.Fatalf("store stale password hash: %v", err)
			}

			res := makeRequest(t, h.engine, http.MethodPost, adminLoginPath, gin.H{
				"username": dbSuperuserUsername,
				"password": dbSuperuserPassword,
			}, nil)
			if res.Code != http.StatusOK {
				t.Fatalf("login with previous pepper = %d, want 200 (body %s)", res.Code, res.Body.String())
			}

			var upgraded string
			if err := h.pool.QueryRow(t.Context(), `SELECT password_hash FROM users WHERE id = $1::uuid`, h.superuser.ID).Scan(&upgraded); err != nil {
				t.Fatalf("read upgraded password hash: %v", err)
			}
			ok, needsRehash, err := auth.VerifyPassword(dbSuperuserPassword, upgraded, h.state.login.Params, []byte(tc.currentPepper))
			if err != nil || !ok || needsRehash {
				t.Fatalf("upgraded hash = ok %v rehash %v err %v", ok, needsRehash, err)
			}
			oldOK, _, err := auth.VerifyPassword(dbSuperuserPassword, upgraded, h.state.login.Params, []byte(tc.oldPepper))
			if err != nil {
				t.Fatalf("verify upgraded hash with old pepper: %v", err)
			}
			if oldOK {
				t.Fatal("upgraded hash still uses the previous pepper")
			}
		})
	}
}

func TestDBAdminAuth_SelfPasswordChangeUnlocksCachedGatewayToken(t *testing.T) {
	for _, tc := range []struct {
		name         string
		useUsersPath bool
	}{
		{name: "auth password endpoint", useUsersPath: false},
		{name: "users self password endpoint", useUsersPath: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			h := newDBAdminHarness(t)
			gatewayTokenCache.PurgeAll()
			t.Cleanup(gatewayTokenCache.PurgeAll)

			res := makeRequest(t, h.engine, http.MethodPost, "/admin/api/users", gin.H{
				"username": "gwuser",
				"role":     string(auth.RoleUser),
				"password": dbUserPassword,
			}, bearer(h.token))
			if res.Code != http.StatusCreated {
				t.Fatalf("create user = %d, want 201 (body %s)", res.Code, res.Body.String())
			}
			userID, _ := decodeBody(t, res)["id"].(string)
			if userID == "" {
				t.Fatal("missing created user id")
			}

			gwRaw, _, err := auth.CreateAPIToken(t.Context(), h.pool, auth.CreateAPITokenInput{
				UserID: userID, Kind: auth.TokenKindGateway, Name: "gw",
				Expiry: auth.TokenExpiry{NoExpiry: true}, Now: time.Now(),
			})
			if err != nil {
				t.Fatalf("create gateway token: %v", err)
			}

			gwEngine := gin.New()
			gwEngine.Use(gatewayRequestContext(), gatewayAuth("", h.state))
			gwEngine.POST("/v1/chat/completions", func(c *gin.Context) { c.Status(http.StatusOK) })

			// First gateway request is rejected and caches MustChangePassword=true.
			res = makeRequest(t, gwEngine, http.MethodPost, "/v1/chat/completions", gin.H{}, bearer(gwRaw))
			if res.Code != http.StatusForbidden || decodeBody(t, res)["code"] != "password_change_required" {
				t.Fatalf("gateway before password change = %d %s, want 403 password_change_required", res.Code, res.Body.String())
			}

			session, csrf := h.login(t, "gwuser", dbUserPassword)
			newPassword := "Nimbus-Falcon4-Ember!"
			if tc.useUsersPath {
				res = makeRequest(t, h.engine, http.MethodPost, "/admin/api/users/"+userID+"/password", gin.H{
					"current_password": dbUserPassword,
					"password":         newPassword,
				}, cookieAuth(session, csrf))
			} else {
				res = makeRequest(t, h.engine, http.MethodPost, adminPasswordPath, gin.H{
					"current_password": dbUserPassword,
					"new_password":     newPassword,
				}, cookieAuth(session, csrf))
			}
			if res.Code != http.StatusNoContent {
				t.Fatalf("self password change = %d, want 204 (body %s)", res.Code, res.Body.String())
			}

			// The already-valid gateway token must be accepted immediately without waiting for cache TTL.
			res = makeRequest(t, gwEngine, http.MethodPost, "/v1/chat/completions", gin.H{}, bearer(gwRaw))
			if res.Code != http.StatusOK {
				t.Fatalf("gateway after password change = %d %s, want 200", res.Code, res.Body.String())
			}
		})
	}
}

func TestDBAdminAuth_SelfPasswordCanonicalUUIDVariants(t *testing.T) {
	h := newDBAdminHarness(t)
	for _, tc := range []struct {
		name string
		id   string
	}{
		{name: "uppercase", id: strings.ToUpper(h.superuser.ID)},
		{name: "dashless", id: strings.ReplaceAll(h.superuser.ID, "-", "")},
	} {
		t.Run(tc.name, func(t *testing.T) {
			res := makeRequest(t, h.engine, http.MethodPost, "/admin/api/users/"+tc.id+"/password", gin.H{
				"password": "Valid-New-Password9!",
			}, bearer(h.token))
			if res.Code != http.StatusBadRequest {
				t.Fatalf("POST without current_password = %d %s, want 400", res.Code, res.Body.String())
			}
			if decodeBody(t, res)["field"] != "current_password" {
				t.Fatalf("expected current_password field error, got %s", res.Body.String())
			}
		})
	}
}
