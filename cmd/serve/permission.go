package main

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"log"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/minhhhduc/gnvipi/internal/auth"
	"github.com/minhhhduc/gnvipi/internal/mailer"
	"github.com/minhhhduc/gnvipi/internal/providerstore"
)

// Admin API paths that stay reachable while must_change_password is set.
const (
	adminLoginPath    = "/admin/api/auth/login"
	adminLogoutPath   = "/admin/api/auth/logout"
	adminSessionPath  = "/admin/api/auth/session"
	adminPasswordPath = "/admin/api/auth/password"
)

const (
	pepperEnv            = "GNVIPI_PASSWORD_PEPPER"
	argon2MemoryEnv      = "GNVIPI_PASSWORD_ARGON2_MEMORY_KIB"
	previousPepperEnv    = "GNVIPI_PASSWORD_PEPPER_PREVIOUS"
	argon2IterationsEnv  = "GNVIPI_PASSWORD_ARGON2_ITERATIONS"
	argon2ParallelismEnv = "GNVIPI_PASSWORD_ARGON2_PARALLELISM"
)

// authState is the database-backed identity configuration shared by every
// /admin/api handler. A nil *authState means file-backed mode: the admin token
// gate applies and no database-backed admin route is registered.
type authState struct {
	pool      *pgxpool.Pool
	sessions  auth.SessionConfig
	login     auth.LoginConfig
	password  auth.BootstrapConfig
	clientIPs clientIPResolver
	// keyring encrypts and decrypts provider key secrets. It is nil only in
	// file-backed mode, where the key routes are never registered.
	keyring *providerstore.Keyring
	// mailer sends OTP verification emails when revealing encrypted provider keys.
	mailer    mailer.Sender
	revealOTP *keyRevealOTPStore
	// loopbackBind records whether the admin listener is bound to a loopback
	// address. Plaintext cookies are only accepted on such a bind, matching the
	// file-token policy in adminAccess.
	loopbackBind bool
	// bootstrapToken is GNVIPI_ADMIN_TOKEN. It authenticates only while users
	// is empty, and only to create the first superuser; afterwards it is ignored.
	bootstrapToken string
	// bootstrapHash is sha256(bootstrapToken), precomputed at startup.
	bootstrapHash [32]byte
	// bootstrapWarned is a pointer so authState stays copyable.
	bootstrapWarned *sync.Once
	// usersExist caches the empty-install check: users only grows, so once it
	// is true the count query is skipped for the rest of the process. The
	// pointer keeps authState copyable, like bootstrapWarned.
	usersExist *atomic.Bool
}

// setBootstrapToken records the one-time GNVIPI_ADMIN_TOKEN and precomputes its
// hash so bootstrap checks do not re-hash a constant on every request.
func (s *authState) setBootstrapToken(token string) {
	s.bootstrapToken = token
	s.bootstrapHash = sha256.Sum256([]byte(token))
}

// superuserExists reports whether any account exists. The answer is cached because
// users only ever grows from zero; the first committed superuser pins it true.
func (s *authState) superuserExists(ctx context.Context) (bool, error) {
	if s.usersExist != nil && s.usersExist.Load() {
		return true, nil
	}
	users, err := auth.CountUsers(ctx, s.pool)
	if err != nil {
		return false, err
	}
	if users > 0 && s.usersExist != nil {
		s.usersExist.Store(true)
	}
	return users > 0, nil
}

func loadPasswordHashConfig(lookup func(string) (string, bool)) (auth.BootstrapConfig, error) {
	params := auth.DefaultParams()
	memory, set, err := passwordHashUintEnv(lookup, argon2MemoryEnv, 32)
	if err != nil {
		return auth.BootstrapConfig{}, err
	}
	if set {
		params.Memory = uint32(memory)
	}
	iterations, set, err := passwordHashUintEnv(lookup, argon2IterationsEnv, 32)
	if err != nil {
		return auth.BootstrapConfig{}, err
	}
	if set {
		params.Iterations = uint32(iterations)
	}
	parallelism, set, err := passwordHashUintEnv(lookup, argon2ParallelismEnv, 8)
	if err != nil {
		return auth.BootstrapConfig{}, err
	}
	if set {
		params.Parallelism = uint8(parallelism)
	}
	if err := params.Validate(); err != nil {
		return auth.BootstrapConfig{}, err
	}
	if err := auth.PrepareDummyVerification(params); err != nil {
		return auth.BootstrapConfig{}, fmt.Errorf("prepare dummy password hash: %w", err)
	}
	pepper, _ := lookup(pepperEnv)
	previousPepper, previousPepperSet := lookup(previousPepperEnv)
	return auth.BootstrapConfig{
		Params:            params,
		Pepper:            []byte(pepper),
		PreviousPepper:    []byte(previousPepper),
		PreviousPepperSet: previousPepperSet,
	}, nil
}

func passwordHashUintEnv(lookup func(string) (string, bool), name string, bits int) (value uint64, set bool, err error) {
	raw, ok := lookup(name)
	raw = strings.TrimSpace(raw)
	if !ok || raw == "" {
		return 0, false, nil
	}
	value, err = strconv.ParseUint(raw, 10, bits)
	if err != nil || value == 0 {
		return 0, false, fmt.Errorf("%s must be a positive integer", name)
	}
	return value, true, nil
}

func newAuthState(pool *pgxpool.Pool, password *auth.BootstrapConfig) *authState {
	return &authState{
		pool:     pool,
		sessions: auth.DefaultSessionConfig(),
		login: auth.LoginConfig{
			Params:            password.Params,
			Pepper:            password.Pepper,
			PreviousPepper:    password.PreviousPepper,
			PreviousPepperSet: password.PreviousPepperSet,
			Lockout:           auth.DefaultLockoutConfig(),
		},
		password: *password,
		// A pointer keeps authState copyable for per-request policy variants.
		bootstrapWarned: &sync.Once{},
		usersExist:      &atomic.Bool{},
		revealOTP:       newKeyRevealOTPStore(),
	}
}

// ownership says how far an allowed role may reach: any subject, or only the
// authenticated identity itself.
type ownership uint8

const (
	ownAny ownership = iota
	ownSelf
)

type permissionSet map[auth.Role]ownership

func allowed(roles ...auth.Role) permissionSet {
	set := make(permissionSet, len(roles))
	for _, role := range roles {
		set[role] = ownAny
	}
	return set
}

// selfOrSuperuser lets a role reach itself and a superuser reach everyone.
func selfOrSuperuser(roles ...auth.Role) permissionSet {
	set := make(permissionSet, len(roles)+1)
	set[auth.RoleSuperuser] = ownAny
	for _, role := range roles {
		set[role] = ownSelf
	}
	return set
}

// adminPermission is one declared route. The table below is the single source
// of truth for /admin/api authorization; a route without an entry fails closed.
type adminPermission struct {
	roles permissionSet
	// anonymous routes authenticate nobody (sign-in) and never run the CSRF,
	// role or scope checks that assume an identity.
	anonymous bool
	// subjectParam marks routes whose :id path parameter is a user id, so a
	// self-only role is confined to its own id and cross-user ids become 404.
	subjectParam bool
}

// tokenScope is the admin-token scope a route needs: read for safe methods,
// write for everything else.
func (p adminPermission) tokenScope(method string) auth.Scope {
	if method == http.MethodGet || method == http.MethodHead {
		return auth.ScopeRead
	}
	return auth.ScopeWrite
}

// adminRoutePermissions declares every /admin/api route. Keys are
// "<METHOD> <gin route pattern>", exactly what gin reports through FullPath, so
// the trailing ":id"/"*id" forms must match the registration strings.
var adminRoutePermissions = map[string]adminPermission{
	// Sign-in surface. The design spec names these /admin/api/me and
	// /admin/api/me/password; the admin API keeps one auth prefix instead, with
	// the same semantics (self-only identity and password change).
	"POST " + adminLoginPath:    {anonymous: true},
	"POST " + adminLogoutPath:   {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"GET " + adminSessionPath:   {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST " + adminPasswordPath: {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},

	// Users: operators manage accounts, everyone may read themselves.
	"GET /admin/api/users":               {roles: allowed(auth.RoleSuperuser)},
	"POST /admin/api/users":              {roles: allowed(auth.RoleSuperuser)},
	"GET /admin/api/users/:id":           {roles: selfOrSuperuser(auth.RoleAdmin, auth.RoleUser), subjectParam: true},
	"PUT /admin/api/users/:id":           {roles: allowed(auth.RoleSuperuser), subjectParam: true},
	"DELETE /admin/api/users/:id":        {roles: allowed(auth.RoleSuperuser), subjectParam: true},
	"POST /admin/api/users/:id/password": {roles: selfOrSuperuser(auth.RoleAdmin, auth.RoleUser), subjectParam: true},
	"POST /admin/api/users/:id/revoke":   {roles: selfOrSuperuser(auth.RoleAdmin, auth.RoleUser), subjectParam: true},

	// Personal API tokens. Kind limits are enforced by the handlers: a user
	// only ever holds gateway tokens; superusers and admins hold both.
	"GET /admin/api/tokens":                     {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/tokens":                    {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"DELETE /admin/api/tokens/:id":              {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/tokens/:id/reveal/request": {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/tokens/:id/reveal":         {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},

	// Audit trail is superuser-only: it discloses every subject id.
	"GET /admin/api/audit": {roles: allowed(auth.RoleSuperuser)},

	// Console playground. Reads resolve the caller's own models; writes run a
	// test completion as the session identity (a superuser may select an account).
	"GET /admin/api/playground/models": {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/playground/chat":  {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},

	// Legacy configuration surface. Stats attribution per user arrives with the
	// key-aware routing work, so it stays operator-only rather than leaking
	// every caller's usage to a user-role account.
	"GET /admin/api/providers":       {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/providers":      {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"POST /admin/api/providers/test": {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"GET /admin/api/providers/:id":   {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},

	// Provider keys and their model aliases. Role admission is coarse on
	// purpose: the handlers enforce per-row ownership. Personal keys belong only
	// to their owner; shared keys are manageable only by superuser-level roles.
	"GET /admin/api/providers/:id/keys":                        {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/providers/:id/keys":                       {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"GET /admin/api/providers/:id/keys/:keyID":                 {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"PUT /admin/api/providers/:id/keys/:keyID":                 {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"DELETE /admin/api/providers/:id/keys/:keyID":              {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/providers/:id/keys/:keyID/test":           {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"PUT /admin/api/providers/:id/keys/:keyID/owner":           {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/providers/:id/keys/:keyID/reveal/request": {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/providers/:id/keys/:keyID/reveal":         {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"GET /admin/api/providers/:id/keys/:keyID/models":          {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"PUT /admin/api/providers/:id/keys/:keyID/models":          {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"GET /admin/api/providers/:id/models":                      {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/providers/:id/models":                     {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"PUT /admin/api/providers/:id/models":                      {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"DELETE /admin/api/providers/:id/models":                   {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"PUT /admin/api/providers/:id":                             {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"DELETE /admin/api/providers/:id":                          {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"POST /admin/api/providers/:id/test":                       {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"GET /admin/api/stats":                                     {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"GET /admin/api/models":                                    {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"POST /admin/api/models":                                   {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"DELETE /admin/api/models/*id":                             {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"POST /admin/api/models/*id":                               {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"POST /admin/api/nvidia/models/rescan":                     {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"GET /admin/api/config/automode":                           {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/config/automode":                          {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"PUT /admin/api/config/automode":                           {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"GET /admin/api/config/cycle":                              {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"POST /admin/api/config/cycle":                             {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"PUT /admin/api/config/cycle":                              {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin, auth.RoleUser)},
	"GET /admin/api/config/search":                             {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"POST /admin/api/config/search":                            {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"GET /admin/api/chromes":                                   {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
	"POST /admin/api/chromes":                                  {roles: allowed(auth.RoleSuperuser, auth.RoleAdmin)},
}

const adminIdentityKey = "gnvipi.admin.identity"

// adminIdentity is the resolved caller. Session and API-token callers share it;
// viaToken marks the ones exempt from CSRF and subject to token scope.
type adminIdentity struct {
	UserID             string
	Username           string
	Role               auth.Role
	MustChangePassword bool
	ViaToken           bool
	TokenID            string
	Scope              auth.Scope
	SessionToken       string
	// Bootstrap marks the one-time GNVIPI_ADMIN_TOKEN caller. It may only
	// create the first superuser.
	Bootstrap bool
}

// adminAuthFailure is a complete error response. Callers turn it into JSON so
// every rejection on the admin API keeps the {error, code} envelope.
type adminAuthFailure struct {
	status  int
	code    string
	message string
}

func adminAPIPath(path string) bool {
	return path == "/admin/api" || strings.HasPrefix(path, "/admin/api/")
}

// adminAPIAuthorization guards every /admin/api route with the declared
// permission. It is installed on the engine rather than per route so a route
// registered without a declaration is rejected instead of silently inheriting
// the admin-token gate.
func adminAPIAuthorization(state *authState) gin.HandlerFunc {
	if state == nil {
		return func(c *gin.Context) { c.Next() }
	}
	return func(c *gin.Context) {
		if !adminAPIPath(c.Request.URL.Path) {
			c.Next()
			return
		}
		c.Header("Cache-Control", "no-store")

		perm, declared := adminRoutePermissions[c.Request.Method+" "+c.FullPath()]
		if !declared {
			adminUndeclaredRoute(c)
			return
		}

		identity, failure := state.identify(c)
		if failure != nil && !perm.anonymous {
			adminFailureResponse(c, failure)
			return
		}
		if !perm.anonymous {
			if identity == nil {
				adminFailureResponse(c, &adminAuthFailure{
					status:  http.StatusUnauthorized,
					code:    "authentication_required",
					message: "sign in to the admin console",
				})
				return
			}
			if identity.Bootstrap {
				// The bootstrap token can only create the first superuser; every
				// other route stays closed until a real account signs in.
				if c.Request.Method != http.MethodPost || c.FullPath() != "/admin/api/users" {
					adminAPIError(c, http.StatusForbidden, "forbidden", "bootstrap access is limited to creating the first superuser")
					return
				}
				c.Set(adminIdentityKey, identity)
				c.Next()
				return
			}
			if identity.MustChangePassword && !adminPasswordChangeAllowed(c, identity) {
				adminAPIError(c, http.StatusForbidden, "password_change_required", "change the admin password before using the console")
				return
			}
			if !identity.ViaToken {
				if failure := verifyAdminCookieWriteWithProxies(c, state.clientIPs); failure != nil {
					adminFailureResponse(c, failure)
					return
				}
			}
			if identity.ViaToken {
				if err := auth.RequireScope(identity.Scope, perm.tokenScope(c.Request.Method)); err != nil {
					adminAPIError(c, http.StatusForbidden, "insufficient_scope", "this admin token does not permit the action")
					return
				}
			}
			reach, ok := perm.roles[identity.Role]
			// Root is the built-in superuser: it is admitted to every declared
			// route with full reach. CSRF and the password-change gate above
			// still apply, so a seeded root must still change its password.
			if !ok && identity.Role == auth.RoleRoot {
				reach, ok = ownAny, true
			}
			if !ok {
				adminAPIError(c, http.StatusForbidden, "forbidden", "this action is not permitted for your role")
				return
			}
			if reach == ownSelf && perm.subjectParam && !sameUserID(c.Param("id"), identity.UserID) {
				adminNotFoundResponse(c)
				return
			}
		}
		if identity != nil {
			c.Set(adminIdentityKey, identity)
		}
		c.Next()
	}
}

func (s *authState) requestIsHTTPS(r *http.Request) bool {
	return adminTLSRequestWithProxies(r, s.clientIPs)
}

// cookieTransportAllowed mirrors the file-token policy: a browser session is
// issued and accepted over TLS (including behind a trusted HTTPS proxy), or
// over plaintext only on a loopback bind whose request authority is also
// loopback. Bearer tokens are unaffected.
func (s *authState) cookieTransportAllowed(r *http.Request) bool {
	return s.requestIsHTTPS(r) || (s.loopbackBind && adminLoopbackRequest(r))
}

// identify resolves the caller from the session cookie, then from an admin API
// token. A stale or invalid session is not an error on its own: the request is
// still allowed to authenticate with a bearer token.
func (s *authState) identify(c *gin.Context) (*adminIdentity, *adminAuthFailure) {
	ctx := c.Request.Context()
	now := time.Now()

	// An explicit Authorization header selects bearer authentication. Never
	// silently fall back to a cookie when the caller supplied malformed or
	// invalid bearer credentials, and do not make bearer requests satisfy CSRF
	// merely because a browser also attached a session cookie.
	raw, present, wellFormed := bearerCredential(c.Request)
	if present {
		if !wellFormed {
			return nil, &adminAuthFailure{
				status:  http.StatusUnauthorized,
				code:    "authentication_required",
				message: "sign in to the admin console",
			}
		}
		identity, err := auth.ValidateAPIToken(ctx, s.pool, raw, auth.TokenKindAdmin, now)
		if err != nil {
			if errors.Is(err, auth.ErrInvalidToken) {
				if bootstrap, bootstrapErr := s.bootstrapIdentity(ctx, raw); bootstrapErr != nil {
					return nil, &adminAuthFailure{
						status:  http.StatusInternalServerError,
						code:    "token_unavailable",
						message: "could not validate the admin token",
					}
				} else if bootstrap != nil {
					return bootstrap, nil
				}
				return nil, &adminAuthFailure{
					status:  http.StatusUnauthorized,
					code:    "invalid_credentials",
					message: "invalid or expired admin token",
				}
			}
			return nil, &adminAuthFailure{
				status:  http.StatusInternalServerError,
				code:    "token_unavailable",
				message: "could not validate the admin token",
			}
		}
		return &adminIdentity{
			UserID:             identity.UserID,
			Username:           identity.Username,
			Role:               identity.Role,
			MustChangePassword: identity.MustChangePassword,
			ViaToken:           true,
			TokenID:            identity.TokenID,
			Scope:              identity.Scope,
		}, nil
	}

	if cookies := sessionCookieValues(c.Request); len(cookies) > 0 {
		if !s.cookieTransportAllowed(c.Request) {
			return nil, &adminAuthFailure{
				status:  http.StatusForbidden,
				code:    "https_required",
				message: "admin sessions require HTTPS outside loopback",
			}
		}
		var lastErr error
		for _, raw := range cookies {
			session, err := auth.ValidateSession(ctx, s.pool, raw, now, s.sessions)
			if err == nil {
				return &adminIdentity{
					UserID:             session.UserID,
					Username:           session.Username,
					Role:               session.Role,
					MustChangePassword: session.MustChangePassword,
					SessionToken:       raw,
				}, nil
			}
			lastErr = err
		}
		err := lastErr
		switch {
		case errors.Is(err, auth.ErrInvalidSession):
			// Fall through to the generic authentication-required response.
		default:
			return nil, &adminAuthFailure{
				status:  http.StatusInternalServerError,
				code:    "session_unavailable",
				message: "could not validate the admin session",
			}
		}
	}

	return nil, &adminAuthFailure{
		status:  http.StatusUnauthorized,
		code:    "authentication_required",
		message: "sign in to the admin console",
	}
}

// bootstrapIdentity accepts GNVIPI_ADMIN_TOKEN only while no account exists.
// Once the first superuser is committed the token is ignored and a single warning
// explains why, so an operator does not keep retrying it.
func (s *authState) bootstrapIdentity(ctx context.Context, raw string) (*adminIdentity, error) {
	if s.bootstrapToken == "" || !adminTokenMatches(raw, s.bootstrapHash) {
		return nil, nil
	}
	usersExist, err := s.superuserExists(ctx)
	if err != nil {
		return nil, err
	}
	if !usersExist {
		return &adminIdentity{ViaToken: true, Bootstrap: true}, nil
	}
	if s.bootstrapWarned != nil {
		s.bootstrapWarned.Do(func() {
			log.Print("warning: GNVIPI_ADMIN_TOKEN is bootstrap-only; it is ignored because a superuser already exists")
		})
	}
	return nil, nil
}

// verifyAdminCookieWrite enforces the double-submit token and the same-origin
// rule for state-changing requests authenticated by the session cookie.
func verifyAdminCookieWrite(c *gin.Context) *adminAuthFailure {
	return verifyAdminCookieWriteWithProxies(c, clientIPResolver{})
}

func verifyAdminCookieWriteWithProxies(c *gin.Context, trusted clientIPResolver) *adminAuthFailure {
	switch c.Request.Method {
	case http.MethodGet, http.MethodHead, http.MethodOptions:
		return nil
	}
	headers := c.Request.Header.Values(auth.CSRFHeaderName)
	// Browsers keep same-name cookies per Path during a console URL move; the
	// header matches the cookie set for the current page, wherever it arrives.
	matched := false
	if len(headers) == 1 {
		for _, cookie := range c.Request.Cookies() {
			if cookie.Name == auth.CSRFCookieName && auth.ValidDoubleSubmit(cookie.Value, headers[0]) {
				matched = true
				break
			}
		}
	}
	if !matched {
		return &adminAuthFailure{
			status:  http.StatusForbidden,
			code:    "csrf_failed",
			message: "invalid or missing CSRF token",
		}
	}
	origin, ok := adminRequestOriginWithProxies(c.Request, trusted)
	if !ok || !auth.CheckOrigin(c.Request, origin) {
		return &adminAuthFailure{
			status:  http.StatusForbidden,
			code:    "cross_origin",
			message: "cross-origin admin request rejected",
		}
	}
	return nil
}

func adminPasswordChangeAllowed(c *gin.Context, identity *adminIdentity) bool {
	if c.Request.Method == http.MethodGet && c.Request.URL.Path == adminSessionPath {
		return true
	}
	if c.Request.Method != http.MethodPost {
		return false
	}
	if c.Request.URL.Path == adminPasswordPath || c.Request.URL.Path == adminLogoutPath {
		return true
	}
	return c.FullPath() == "/admin/api/users/:id/password" && sameUserID(c.Param("id"), identity.UserID)
}

func bearerCredential(r *http.Request) (raw string, present, wellFormed bool) {
	values := r.Header.Values("Authorization")
	if len(values) == 0 {
		return "", false, false
	}
	if len(values) != 1 {
		return "", true, false
	}
	fields := strings.Fields(values[0])
	if len(fields) != 2 || !strings.EqualFold(fields[0], "Bearer") {
		return "", true, false
	}
	return fields[1], true, true
}

// adminRequestOrigin rebuilds this listener's own origin so the CSRF origin
// check compares the request against the same scheme and host it arrived on.
func adminRequestOrigin(r *http.Request) (string, bool) {
	return adminRequestOriginWithProxies(r, clientIPResolver{})
}

func adminRequestOriginWithProxies(r *http.Request, trusted clientIPResolver) (string, bool) {
	scheme := "http"
	if adminTLSRequestWithProxies(r, trusted) {
		scheme = "https"
	}
	return adminOrigin(scheme + "://" + adminOriginHost(r, trusted))
}

// adminOriginHost is the host this listener treats as its own. A trusted
// proxy that rewrites Host (Cloudflare Containers, some load balancers) sends
// the client-visible host in X-Forwarded-Host. Exactly one non-empty value is
// honoured, and only from a trusted peer, mirroring X-Forwarded-Proto's rule;
// everything else falls back to r.Host so an untrusted caller cannot move the
// origin check to a host it controls.
func adminOriginHost(r *http.Request, trusted clientIPResolver) string {
	peer, ok := parseRequestIP(r.RemoteAddr)
	if !ok || !trusted.isTrusted(peer) {
		return r.Host
	}
	values := r.Header.Values("X-Forwarded-Host")
	if len(values) != 1 {
		return r.Host
	}
	host := strings.TrimSpace(values[0])
	if host == "" {
		return r.Host
	}
	return host
}

func adminIdentityOf(c *gin.Context) *adminIdentity {
	value, ok := c.Get(adminIdentityKey)
	if !ok {
		return nil
	}
	identity, _ := value.(*adminIdentity)
	return identity
}

func adminAPIError(c *gin.Context, status int, code, message string) {
	body := gin.H{"error": message}
	if code != "" {
		body["code"] = code
	}
	c.AbortWithStatusJSON(status, body)
}

func adminFailureResponse(c *gin.Context, failure *adminAuthFailure) {
	adminAPIError(c, failure.status, failure.code, failure.message)
}

// adminNotFoundResponse hides cross-subject access: the caller learns nothing
// about whether the id exists when it may not reach it.
func adminNotFoundResponse(c *gin.Context) {
	adminAPIError(c, http.StatusNotFound, "not_found", "not found")
}

// adminUndeclaredRoute fails closed. Tests see 500 so a forgotten declaration
// is a loud failure; a deployed binary answers 403 rather than exposing a route
// that skipped authorization.
func adminUndeclaredRoute(c *gin.Context) {
	if gin.Mode() == gin.TestMode {
		adminAPIError(c, http.StatusInternalServerError, "undeclared_route", "admin route has no permission declaration")
		return
	}
	adminAPIError(c, http.StatusForbidden, "forbidden", "admin route is not available")
}

// adminFieldError keeps field-level validation in the established envelope.
// errors and field_errors carry the same single entry for callers that read
// the list shape.
func adminFieldError(c *gin.Context, status int, field, problem string) {
	fields := []gin.H{{"field": field, "problem": problem}}
	c.JSON(status, gin.H{
		"error":        problem,
		"field":        field,
		"fields":       map[string]string{field: problem},
		"errors":       fields,
		"field_errors": fields,
	})
}

// adminPage parses limit/offset list paging (default 50, maximum 200). It
// answers the request itself and returns ok=false on invalid input.
func adminPage(c *gin.Context) (limit, offset int, ok bool) {
	limit = 50
	if raw := strings.TrimSpace(c.Query("limit")); raw != "" {
		n, err := strconv.Atoi(raw)
		if err != nil || n < 1 {
			adminFieldError(c, http.StatusBadRequest, "limit", "limit must be a positive integer")
			return 0, 0, false
		}
		if n > 200 {
			n = 200
		}
		limit = n
	}
	if raw := strings.TrimSpace(c.Query("offset")); raw != "" {
		n, err := strconv.Atoi(raw)
		if err != nil || n < 0 {
			adminFieldError(c, http.StatusBadRequest, "offset", "offset must be zero or a positive integer")
			return 0, 0, false
		}
		offset = n
	}
	return limit, offset, true
}

// writeAdminAudit records one mutation. It accepts the pool or the caller's
// transaction so account and token writes stay auditable.
// adminAuditActor names the human behind a request: the token as the actor type
// when the call authenticated with one, the user otherwise.
func adminAuditActor(identity *adminIdentity) auth.AuditEntry {
	entry := auth.AuditEntry{ActorType: "user", ActorID: identity.UserID}
	if identity.ViaToken {
		entry.ActorType, entry.ActorID = "token", identity.TokenID
	}
	return entry
}

func writeAdminAudit(ctx context.Context, q auth.Querier, identity *adminIdentity, action, targetType, targetID, userID string, details map[string]any) error {
	entry := adminAuditActor(identity)
	entry.Action, entry.TargetType, entry.TargetID = action, targetType, targetID
	entry.UserID, entry.Details = userID, details
	return auth.WriteAudit(ctx, q, entry)
}

// writeKeyAudit records a provider-key change with its key and provider IDs.
// It stays local to the key CRUD surface so the shared admin audit helper keeps
// its existing signature.
func writeKeyAudit(ctx context.Context, q auth.Querier, identity *adminIdentity, action, targetID, ownerID, keyID, providerID, ip string, details map[string]any) error {
	entry := adminAuditActor(identity)
	entry.Action, entry.TargetType, entry.TargetID = action, "provider_key", targetID
	entry.UserID, entry.KeyID, entry.ProviderID = ownerID, keyID, providerID
	entry.IP, entry.Details = ip, details
	return auth.WriteAudit(ctx, q, entry)
}
