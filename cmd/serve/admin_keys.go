package main

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/minhhhduc/gnvipi/internal/auth"
	gatewayprovider "github.com/minhhhduc/gnvipi/internal/gateway/provider"
	"github.com/minhhhduc/gnvipi/internal/providerstore"
)

const (
	keyNameMaxLength = 100
)

func registerAdminKeyRoutes(engine *gin.Engine, state *authState) {
	engine.GET("/admin/api/providers/:id/keys", handleAdminKeyList(state))
	engine.POST("/admin/api/providers/:id/keys", handleAdminKeyCreate(state))
	engine.GET("/admin/api/providers/:id/keys/:keyID", handleAdminKeyGet(state))
	engine.PUT("/admin/api/providers/:id/keys/:keyID", handleAdminKeyUpdate(state))
	engine.DELETE("/admin/api/providers/:id/keys/:keyID", handleAdminKeyDelete(state))
	engine.POST("/admin/api/providers/:id/keys/:keyID/test", handleAdminKeyTest(state))
	engine.PUT("/admin/api/providers/:id/keys/:keyID/owner", handleAdminKeyShare(state))
	engine.POST("/admin/api/providers/:id/keys/:keyID/reveal/request", handleAdminKeyRevealRequest(state))
	engine.POST("/admin/api/providers/:id/keys/:keyID/reveal", handleAdminKeyReveal(state))
	engine.GET("/admin/api/providers/:id/keys/:keyID/models", handleAdminKeyModelList(state))
	engine.PUT("/admin/api/providers/:id/keys/:keyID/models", handleAdminKeyModelReplace(state))
	// Model-centric management: one row per model, with the key it uses.
	engine.GET("/admin/api/providers/:id/models", handleAdminProviderModelList(state))
	engine.POST("/admin/api/providers/:id/models", handleAdminProviderModelCreate(state))
	engine.PUT("/admin/api/providers/:id/models", handleAdminProviderModelUpsert(state))
	engine.DELETE("/admin/api/providers/:id/models", handleAdminProviderModelDelete(state))
}

// keyReach is how far one caller reaches into one key. Ownership is absolute:
// a key is reachable only by its owner, and a shared key has no owner and is
// reachable only by a superuser. No role reaches another account's key.
type keyReach uint8

const (
	keyReachNone keyReach = iota
	keyReachFull
)

func keyReachFor(identity *adminIdentity, key *providerstore.KeyRow) keyReach {
	if identity == nil {
		return keyReachNone
	}
	if key.OwnerID != "" {
		if sameUserID(key.OwnerID, identity.UserID) {
			return keyReachFull
		}
		return keyReachNone
	}
	if identity.Role.AtLeast(auth.RoleSuperuser) {
		return keyReachFull
	}
	return keyReachNone
}

// keyWriteRequest is the create and update body. Every mutation field is a
// pointer so an omitted field means "unchanged" and an explicit empty secret
// keeps the stored one.
type keyWriteRequest struct {
	Name           *string         `json:"name"`
	Enabled        *bool           `json:"enabled"`
	AuthScheme     *string         `json:"auth_scheme"`
	AuthHeaderName *string         `json:"auth_header_name"`
	Secret         *string         `json:"secret"`
	KeyEnv         *string         `json:"key_env"`
	KeyRef         *string         `json:"key_ref"`
	ClearSecret    bool            `json:"clear_secret"`
	OwnerID        json.RawMessage `json:"owner_id"`
}

var errInvalidOwnerID = errors.New("owner_id must be a user id or null")

// ownerScope distinguishes an absent owner_id from an explicit null (a shared
// key) and from a named user.
func (r *keyWriteRequest) ownerScope() (present, shared bool, id string, err error) {
	raw := strings.TrimSpace(string(r.OwnerID))
	if raw == "" {
		return false, false, "", nil
	}
	if raw == "null" {
		return true, true, "", nil
	}
	if err := json.Unmarshal(r.OwnerID, &id); err != nil || strings.TrimSpace(id) == "" {
		return true, false, "", errInvalidOwnerID
	}
	var parsed pgtype.UUID
	if err := parsed.Scan(id); err != nil || !parsed.Valid {
		return true, false, "", errInvalidOwnerID
	}
	return true, false, id, nil
}

func (r *keyWriteRequest) secretValue() []byte {
	if r.Secret == nil || *r.Secret == "" {
		return nil
	}
	return []byte(*r.Secret)
}

func (r *keyWriteRequest) carriesCredential() bool {
	return len(r.secretValue()) > 0 ||
		(r.KeyEnv != nil && *r.KeyEnv != "") ||
		(r.KeyRef != nil && *r.KeyRef != "")
}

// noneSchemeRejectsCredential keeps a caller from handing over a secret that a
// "none" key would silently drop.
func noneSchemeRejectsCredential(scheme string, r *keyWriteRequest) bool {
	if scheme != providerstore.SchemeNone {
		return false
	}
	return r.carriesCredential() || (r.AuthHeaderName != nil && strings.TrimSpace(*r.AuthHeaderName) != "")
}

// keyRefUnsupported rejects a new key_ref value. A reference names an entry in
// the imported secrets.json, which a database-backed gateway materializes into
// stored ciphertext at startup and never reads again; accepting a fresh
// reference would create a key no request can route. An echo of the stored
// reference is not a write and stays legal.
func keyRefUnsupported(body *keyWriteRequest, current string) bool {
	if body.KeyRef == nil {
		return false
	}
	ref := strings.TrimSpace(*body.KeyRef)
	return ref != "" && ref != current
}

// patchScheme is the scheme the row will carry after the patch: an explicit
// auth_scheme wins, otherwise the stored one applies.
func patchScheme(current string, patch providerstore.KeyPatch) string {
	if patch.AuthScheme != nil {
		return strings.TrimSpace(*patch.AuthScheme)
	}
	return current
}

// keyPatch builds the providerstore patch. key_ref never appears in one: the
// handlers reject a reference before reaching this point, because a
// database-backed gateway resolves references only while materializing the
// imported secrets file at startup.
func (r *keyWriteRequest) keyPatch() providerstore.KeyPatch {
	scheme := r.AuthScheme
	if scheme != nil {
		trimmed := strings.TrimSpace(*scheme)
		scheme = &trimmed
	}
	return providerstore.KeyPatch{
		Enabled:        r.Enabled,
		AuthScheme:     scheme,
		AuthHeaderName: r.AuthHeaderName,
		Secret:         r.secretValue(),
		KeyEnv:         r.KeyEnv,
		KeyRef:         r.KeyRef,
		ClearSecret:    r.ClearSecret,
	}
}

// adminKeyRefUnsupported reports the one unsupported credential source in
// database mode: a reference into the imported secrets file.
func adminKeyRefUnsupported(c *gin.Context) {
	adminFieldError(c, http.StatusUnprocessableEntity, "key_ref",
		"key_ref is not supported with a database-backed gateway; store the secret value instead")
}

func adminKeyCredentialError(c *gin.Context, err error) {
	switch {
	case errors.Is(err, providerstore.ErrInvalidCredentialSource),
		errors.Is(err, providerstore.ErrClearSecretNotAllowed):
		adminFieldError(c, http.StatusUnprocessableEntity, "credential", strings.TrimPrefix(err.Error(), "providerstore: "))
	case errors.Is(err, providerstore.ErrMissingMasterKey):
		adminAPIError(c, http.StatusInternalServerError, "master_key_missing", "provider key encryption is not configured")
	default:
		adminAPIError(c, http.StatusInternalServerError, "internal_error", "provider key credential write failed")
	}
}

func adminKeyStoreError(c *gin.Context, err error) {
	var pgErr *pgconn.PgError
	switch {
	case errors.Is(err, providerstore.ErrDuplicateKeyAlias):
		adminFieldError(c, http.StatusConflict, "alias", "this alias is already used on this key")
	case errors.Is(err, providerstore.ErrDuplicateSharedAlias):
		adminFieldError(c, http.StatusConflict, "alias", "this alias is already used by another shared key of this provider")
	case errors.Is(err, providerstore.ErrKeyNotFound), errors.Is(err, providerstore.ErrProviderNotFound):
		adminNotFoundResponse(c)
	case errors.As(err, &pgErr) && pgErr.Code == "23503":
		adminFieldError(c, http.StatusUnprocessableEntity, "owner_id", "owner does not exist")
	default:
		adminAPIError(c, http.StatusInternalServerError, "internal_error", "provider key write failed")
	}
}

func decodeKeyRequest(c *gin.Context, dst any) bool {
	decoder := json.NewDecoder(io.LimitReader(c.Request.Body, 1<<20))
	if err := decoder.Decode(dst); err != nil {
		adminAPIError(c, http.StatusBadRequest, "invalid_request", "request body must be a JSON object")
		return false
	}
	return true
}

// keyJSON is the only key representation an API returns: metadata plus secret
// presence, never ciphertext or plaintext.
func keyJSON(record *providerstore.KeyRecord) gin.H {
	var ownerID any
	if record.OwnerID != "" {
		ownerID = record.OwnerID
	}
	return gin.H{
		"id":               record.ID,
		"provider_id":      record.ProviderID,
		"owner_id":         ownerID,
		"name":             record.Name,
		"enabled":          record.Enabled,
		"auth_scheme":      record.AuthScheme,
		"auth_header_name": record.AuthHeaderName,
		"has_secret":       record.HasSecret(),
		"secret_last4":     record.SecretLast4,
		"has_key_env":      record.KeyEnv != "",
		"has_key_ref":      record.KeyRef != "",
		"key_env":          record.KeyEnv,
		"key_ref":          record.KeyRef,
		"created_at":       record.CreatedAt,
		"updated_at":       record.UpdatedAt,
	}
}

func keyListJSON(records []providerstore.KeyRecord) gin.H {
	keys := make([]gin.H, 0, len(records))
	for i := range records {
		keys = append(keys, keyJSON(&records[i]))
	}
	return gin.H{"keys": keys}
}

// loadKey resolves the :id/:keyID path pair and enforces row-level reach. A
// caller with no reach gets the same 404 a missing key gets, so key ids cannot
// be probed across subjects.
func loadKey(c *gin.Context, q providerstore.Querier, identity *adminIdentity, forUpdate bool) (providerstore.KeyRecord, keyReach, bool) {
	providerID := strings.TrimSpace(c.Param("id"))
	keyID := strings.TrimSpace(c.Param("keyID"))
	record, err := providerstore.GetProviderKey(c.Request.Context(), q, providerID, keyID, forUpdate)
	if err != nil {
		if errors.Is(err, providerstore.ErrKeyNotFound) || isInvalidUUID(err) {
			adminNotFoundResponse(c)
			return providerstore.KeyRecord{}, keyReachNone, false
		}
		adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider key failed")
		return providerstore.KeyRecord{}, keyReachNone, false
	}
	reach := keyReachFor(identity, &record.KeyRow)
	if reach == keyReachNone {
		adminNotFoundResponse(c)
		return providerstore.KeyRecord{}, keyReachNone, false
	}
	return record, reach, true
}

func handleAdminKeyList(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		identity := adminIdentityOf(c)
		providerID := strings.TrimSpace(c.Param("id"))
		ctx := c.Request.Context()
		if exists, err := providerstore.ProviderExists(ctx, state.pool, providerID); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider failed")
			return
		} else if !exists {
			adminNotFoundResponse(c)
			return
		}
		ownerScope := ""
		if identity != nil && identity.Role == auth.RoleUser {
			ownerScope = identity.UserID
		}
		records, err := providerstore.ListProviderKeys(ctx, state.pool, providerID, ownerScope)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "list provider keys failed")
			return
		}
		visible := make([]providerstore.KeyRecord, 0, len(records))
		for i := range records {
			if keyReachFor(identity, &records[i].KeyRow) != keyReachNone {
				visible = append(visible, records[i])
			}
		}
		c.JSON(http.StatusOK, keyListJSON(visible))
	}
}

func handleAdminKeyGet(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		record, _, ok := loadKey(c, state.pool, adminIdentityOf(c), false)
		if !ok {
			return
		}
		c.JSON(http.StatusOK, keyJSON(&record))
	}
}

func handleAdminKeyCreate(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		identity := adminIdentityOf(c)
		ctx := c.Request.Context()
		providerID := strings.TrimSpace(c.Param("id"))
		var body keyWriteRequest
		if !decodeKeyRequest(c, &body) {
			return
		}
		if exists, err := providerstore.ProviderExists(ctx, state.pool, providerID); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider failed")
			return
		} else if !exists {
			adminNotFoundResponse(c)
			return
		}
		name := ""
		if body.Name != nil {
			name = strings.TrimSpace(*body.Name)
		}
		if name == "" || len(name) > keyNameMaxLength {
			adminFieldError(c, http.StatusBadRequest, "name", "name must be 1-100 characters")
			return
		}
		ownerID, ok := createKeyOwner(c, identity, &body)
		if !ok {
			return
		}
		scheme := providerstore.SchemeNone
		switch {
		case body.AuthScheme != nil:
			scheme = strings.TrimSpace(*body.AuthScheme)
		case body.AuthHeaderName != nil && strings.TrimSpace(*body.AuthHeaderName) != "":
			adminFieldError(c, http.StatusBadRequest, "auth_scheme", "auth_scheme is required with auth_header_name")
			return
		case body.carriesCredential():
			// A credential without a scheme is the common bearer case.
			scheme = providerstore.SchemeBearer
		}
		if noneSchemeRejectsCredential(scheme, &body) {
			adminFieldError(c, http.StatusUnprocessableEntity, "credential", "auth_scheme none does not accept a credential")
			return
		}
		if keyRefUnsupported(&body, "") {
			adminKeyRefUnsupported(c)
			return
		}
		enabled := true
		if body.Enabled != nil {
			enabled = *body.Enabled
		}
		keyID, err := providerstore.NewKeyID(ctx, state.pool)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "allocate provider key id failed")
			return
		}
		patch := body.keyPatch()
		patch.Enabled, patch.AuthScheme = &enabled, &scheme
		row, err := providerstore.ApplyKeyPatch(providerstore.KeyRow{
			ID:         keyID,
			ProviderID: providerID,
			OwnerID:    ownerID,
			Name:       name,
			Enabled:    enabled,
			AuthScheme: scheme,
		}, patch, state.keyring)
		if err != nil {
			adminKeyCredentialError(c, err)
			return
		}

		tx, err := state.pool.Begin(ctx)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin key transaction failed")
			return
		}
		defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
		record, err := providerstore.InsertProviderKey(ctx, tx, row)
		if err != nil {
			adminKeyStoreError(c, err)
			return
		}
		details := map[string]any{
			"name":        record.Name,
			"auth_scheme": record.AuthScheme,
			"enabled":     record.Enabled,
			"has_secret":  record.HasSecret(),
			"has_key_env": record.KeyEnv != "",
			"has_key_ref": record.KeyRef != "",
		}
		if err := writeKeyAudit(ctx, tx, identity, "key.create", record.ID, record.OwnerID, record.ID, record.ProviderID, c.ClientIP(), details); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
			return
		}
		if err := tx.Commit(ctx); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit key transaction failed")
			return
		}
		c.JSON(http.StatusCreated, keyJSON(&record))
	}
}

// createKeyOwner resolves owner_id without widening a user's reach: a key is
// always created for the caller, and only a superuser creates shared keys. A
// key cannot be created on another account's behalf.
func createKeyOwner(c *gin.Context, identity *adminIdentity, body *keyWriteRequest) (string, bool) {
	present, shared, id, err := body.ownerScope()
	if err != nil {
		adminFieldError(c, http.StatusBadRequest, "owner_id", err.Error())
		return "", false
	}
	if !present {
		return identity.UserID, true
	}
	if shared {
		if !identity.Role.AtLeast(auth.RoleSuperuser) {
			adminAPIError(c, http.StatusForbidden, "forbidden", "only a superuser may create shared keys")
			return "", false
		}
		return "", true
	}
	if !sameUserID(id, identity.UserID) {
		adminAPIError(c, http.StatusForbidden, "forbidden", "a key may only be created for yourself")
		return "", false
	}
	return id, true
}

// sameUserID compares two UUID spellings. Postgres and pgtype both accept
// upper-case and dashless forms, so a raw string compare would reject a caller
// passing their own id in a different (but equivalent) notation.
func sameUserID(a, b string) bool {
	var left, right pgtype.UUID
	if left.Scan(a) != nil || right.Scan(b) != nil {
		return a == b
	}
	return left.Bytes == right.Bytes
}

func handleAdminKeyUpdate(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		identity := adminIdentityOf(c)
		ctx := c.Request.Context()
		var body keyWriteRequest
		if !decodeKeyRequest(c, &body) {
			return
		}
		if len(body.OwnerID) > 0 {
			adminFieldError(c, http.StatusBadRequest, "owner_id", "ownership cannot be changed")
			return
		}
		tx, err := state.pool.Begin(ctx)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin key transaction failed")
			return
		}
		defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
		record, _, ok := loadKey(c, tx, identity, true)
		if !ok {
			return
		}
		patch := body.keyPatch()
		if noneSchemeRejectsCredential(patchScheme(record.AuthScheme, patch), &body) {
			adminFieldError(c, http.StatusUnprocessableEntity, "credential", "auth_scheme none does not accept a credential")
			return
		}
		if keyRefUnsupported(&body, record.KeyRef) {
			adminKeyRefUnsupported(c)
			return
		}
		next, err := providerstore.ApplyKeyPatch(record.KeyRow, patch, state.keyring)
		if err != nil {
			adminKeyCredentialError(c, err)
			return
		}
		if body.Name != nil {
			name := strings.TrimSpace(*body.Name)
			if name == "" || len(name) > keyNameMaxLength {
				adminFieldError(c, http.StatusBadRequest, "name", "name must be 1-100 characters")
				return
			}
			next.Name = name
		}
		updated, err := providerstore.UpdateProviderKey(ctx, tx, next)
		if err != nil {
			adminKeyStoreError(c, err)
			return
		}
		details := map[string]any{
			"name":        updated.Name,
			"auth_scheme": updated.AuthScheme,
			"enabled":     updated.Enabled,
			"has_secret":  updated.HasSecret(),
			"has_key_env": updated.KeyEnv != "",
			"has_key_ref": updated.KeyRef != "",
		}
		if err := writeKeyAudit(ctx, tx, identity, "key.update", updated.ID, updated.OwnerID, updated.ID, updated.ProviderID, c.ClientIP(), details); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
			return
		}
		if err := tx.Commit(ctx); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit key transaction failed")
			return
		}
		c.JSON(http.StatusOK, keyJSON(&updated))
	}
}

func handleAdminKeyDelete(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		identity := adminIdentityOf(c)
		ctx := c.Request.Context()
		tx, err := state.pool.Begin(ctx)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin key transaction failed")
			return
		}
		defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
		record, _, ok := loadKey(c, tx, identity, true)
		if !ok {
			return
		}

		details := map[string]any{
			"name":        record.Name,
			"auth_scheme": record.AuthScheme,
		}
		if err := writeKeyAudit(ctx, tx, identity, "key.delete", record.ID, record.OwnerID, record.ID, record.ProviderID, c.ClientIP(), details); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
			return
		}
		if err := providerstore.DeleteProviderKey(ctx, tx, record.ProviderID, record.ID); err != nil {
			adminKeyStoreError(c, err)
			return
		}
		if err := tx.Commit(ctx); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit key transaction failed")
			return
		}
		c.Status(http.StatusNoContent)
	}
}

// handleAdminKeyTest probes the upstream with the key's own credential. The
// answer never carries the secret: only a status, the upstream status code and
// a redacted diagnostic.
func handleAdminKeyTest(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		ctx := c.Request.Context()
		record, _, ok := loadKey(c, state.pool, adminIdentityOf(c), false)
		if !ok {
			return
		}

		if record.AuthScheme == providerstore.SchemeNone {
			adminFieldError(c, http.StatusUnprocessableEntity, "credential", "a key without a credential cannot be tested")
			return
		}
		credential, err := providerstore.ResolveKeyCredential(ctx, record.KeyRow, state.keyring, nil)
		if err != nil {
			// A missing or rotated master key is a server-side failure, not a
			// problem with the caller's key.
			if errors.Is(err, providerstore.ErrMissingMasterKey) {
				adminAPIError(c, http.StatusInternalServerError, "credential_unavailable", "stored key material cannot be decrypted")
				return
			}
			adminFieldError(c, http.StatusUnprocessableEntity, "credential", strings.TrimPrefix(err.Error(), "providerstore: "))
			return
		}
		providerRow, err := providerstore.GetProviderRow(ctx, state.pool, record.ProviderID)
		if err != nil {
			if errors.Is(err, providerstore.ErrProviderNotFound) {
				adminNotFoundResponse(c)
				return
			}
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider failed")
			return
		}
		definition, err := providerstore.BuildProviderDefinition(providerRow)
		if err != nil {
			adminFieldError(c, http.StatusUnprocessableEntity, "provider", "provider configuration is invalid")
			return
		}
		c.JSON(http.StatusOK, probeKeyCredential(ctx, &definition, &record.KeyRow, credential))
	}
}

func handleAdminKeyRevealRequest(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		ctx := c.Request.Context()
		identity := adminIdentityOf(c)
		record, _, ok := loadKey(c, state.pool, identity, false)
		if !ok {
			return
		}

		if !record.HasSecret() {
			adminFieldError(c, http.StatusUnprocessableEntity, "credential", "only encrypted secrets can be revealed")
			return
		}
		if state.mailer == nil || !state.mailer.Enabled() {
			adminAPIError(c, http.StatusServiceUnavailable, "smtp_unavailable", "SMTP is not configured on this server")
			return
		}
		if state.revealOTP == nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "OTP store unavailable")
			return
		}
		recipientID := record.OwnerID
		if recipientID == "" {
			recipientID = identity.UserID
		}
		recipient, err := auth.GetUserByID(ctx, state.pool, recipientID)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "lookup key owner failed")
			return
		}
		if strings.TrimSpace(recipient.Email) == "" {
			adminFieldError(c, http.StatusBadRequest, "email", "key owner has no email configured")
			return
		}
		code, err := state.revealOTP.Issue(identity.UserID, record.ID, time.Now())
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "generate OTP failed")
			return
		}
		subject := fmt.Sprintf("Verification code to reveal key %q", record.Name)
		body := fmt.Sprintf("Your one-time verification code to reveal provider key %q is: %s\n\nThis code expires in 5 minutes.", record.Name, code)
		if err := state.mailer.Send(ctx, recipient.Email, subject, body); err != nil {
			adminAPIError(c, http.StatusBadGateway, "email_failed", "could not send verification email")
			return
		}
		if auditErr := writeKeyAudit(ctx, state.pool, identity, "key.reveal_otp_sent", record.ID, record.OwnerID, record.ID, record.ProviderID, c.ClientIP(), map[string]any{
			"name": record.Name,
		}); auditErr != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
			return
		}
		c.JSON(http.StatusOK, gin.H{
			"sent":               true,
			"to":                 maskEmail(recipient.Email),
			"expires_in_seconds": int(revealOTPTTL.Seconds()),
		})
	}
}

func handleAdminKeyReveal(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		ctx := c.Request.Context()
		identity := adminIdentityOf(c)
		record, _, ok := loadKey(c, state.pool, identity, false)
		if !ok {
			return
		}

		if !record.HasSecret() {
			adminFieldError(c, http.StatusUnprocessableEntity, "credential", "only encrypted secrets can be revealed")
			return
		}
		var req struct {
			OTP string `json:"otp"`
		}
		if err := c.ShouldBindJSON(&req); err != nil {
			adminAPIError(c, http.StatusBadRequest, "invalid_body", "expected a JSON object with otp")
			return
		}
		if state.revealOTP == nil || !state.revealOTP.Verify(identity.UserID, record.ID, req.OTP, time.Now()) {
			adminAPIError(c, http.StatusForbidden, "invalid_otp", "invalid or expired verification code")
			return
		}
		plaintext, err := state.keyring.Decrypt(record.SecretEnc, record.SecretNonce, record.ID, record.OwnerID, record.AuthScheme, record.SecretKVer)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "credential_unavailable", "stored key material cannot be decrypted")
			return
		}
		if auditErr := writeKeyAudit(ctx, state.pool, identity, "key.reveal", record.ID, record.OwnerID, record.ID, record.ProviderID, c.ClientIP(), map[string]any{
			"name": record.Name,
		}); auditErr != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
			return
		}
		c.JSON(http.StatusOK, gin.H{"secret": string(plaintext)})
	}
}

// probeKeyCredential sends the resolved credential upstream. Every scheme goes
// through the provider connection tester so URL policy, proxying, timeouts and
// redaction stay identical to the provider-level test; basic auth travels as
// an Authorization header because the tester only speaks bearer and api-key.
func probeKeyCredential(ctx context.Context, definition *gatewayprovider.Provider, key *providerstore.KeyRow, credential providerstore.ResolvedCredential) ConnectionTestResult {
	switch key.AuthScheme {
	case providerstore.SchemeBearer:
		definition.Auth = gatewayprovider.Auth{Scheme: gatewayprovider.AuthBearer, Key: credential.Raw}
	case providerstore.SchemeHeader:
		definition.Auth = gatewayprovider.Auth{
			Scheme:     gatewayprovider.AuthAPIKey,
			Key:        credential.Raw,
			HeaderName: key.AuthHeaderName,
		}
	case providerstore.SchemeBasic:
		token := base64.StdEncoding.EncodeToString([]byte(credential.Basic.Username + ":" + credential.Basic.Password))
		definition.Auth = gatewayprovider.Auth{
			Scheme:     gatewayprovider.AuthAPIKey,
			Key:        "Basic " + token,
			HeaderName: "Authorization",
		}
	default:
		return ConnectionTestResult{OK: false, Status: "error", Message: "unsupported auth scheme"}
	}
	if credential.APIKey != "" {
		if definition.Headers == nil {
			definition.Headers = map[string]string{}
		}
		definition.Headers[credential.APIKeyHeader] = credential.APIKey
	}
	return testProviderConnection(ctx, definition)
}

func handleAdminKeyModelList(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		record, _, ok := loadKey(c, state.pool, adminIdentityOf(c), false)
		if !ok {
			return
		}
		models, err := providerstore.ListKeyModels(c.Request.Context(), state.pool, record.ID)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "list key models failed")
			return
		}
		c.JSON(http.StatusOK, gin.H{"models": keyModelsJSON(models)})
	}
}

type keyModelRequest struct {
	Alias            string   `json:"alias"`
	UpstreamModel    string   `json:"upstream_model"`
	Hidden           bool     `json:"hidden"`
	Fallbacks        []string `json:"fallbacks"`
	FallbackStatuses []int    `json:"fallback_statuses"`
	AllowShadow      bool     `json:"allow_shadow"`
	LegacyPosition   int      `json:"legacy_position"`
}

type keyModelsRequest struct {
	Models []keyModelRequest `json:"models"`
}

func keyModelsJSON(models []providerstore.KeyModel) []gin.H {
	out := make([]gin.H, 0, len(models))
	for _, model := range models {
		fallbacks := model.Fallbacks
		if fallbacks == nil {
			fallbacks = []string{}
		}
		statuses := model.FallbackStatuses
		if statuses == nil {
			statuses = []int{}
		}
		out = append(out, gin.H{
			"alias":             model.Alias,
			"upstream_model":    model.UpstreamModel,
			"hidden":            model.Hidden,
			"fallbacks":         fallbacks,
			"fallback_statuses": statuses,
			"allow_shadow":      model.AllowShadow,
			"legacy_position":   model.LegacyPosition,
		})
	}
	return out
}

// validate only shapes the request (trim, column lengths and the one
// cross-row rule the canonical validator cannot see). Every semantic rule
// lives in providerstore.ValidateKeyModelRow, which ReplaceKeyModels runs
// before writing.
func (r keyModelsRequest) validate() (models []providerstore.KeyModel, field, problem string) {
	models = make([]providerstore.KeyModel, 0, len(r.Models))
	seen := make(map[string]bool, len(r.Models))
	for _, model := range r.Models {
		alias := strings.TrimSpace(model.Alias)
		if alias == "" || len(alias) > 200 {
			return nil, "alias", "alias must be 1-200 characters"
		}
		if seen[alias] {
			return nil, "alias", "this alias is used twice in the request"
		}
		seen[alias] = true
		upstream := strings.TrimSpace(model.UpstreamModel)
		if len(upstream) > 200 {
			return nil, "upstream_model", "upstream_model must be at most 200 characters"
		}
		models = append(models, providerstore.KeyModel{
			Alias:            alias,
			UpstreamModel:    upstream,
			Hidden:           model.Hidden,
			Fallbacks:        model.Fallbacks,
			FallbackStatuses: model.FallbackStatuses,
			AllowShadow:      model.AllowShadow,
			LegacyPosition:   model.LegacyPosition,
		})
	}
	return models, "", ""
}

func handleAdminKeyModelReplace(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		ctx := c.Request.Context()
		var body keyModelsRequest
		if !decodeKeyRequest(c, &body) {
			return
		}
		models, field, problem := body.validate()
		if field != "" {
			adminFieldError(c, http.StatusBadRequest, field, problem)
			return
		}
		tx, err := state.pool.Begin(ctx)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin key transaction failed")
			return
		}
		defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
		record, _, ok := loadKey(c, tx, adminIdentityOf(c), true)
		if !ok {
			return
		}

		if err := providerstore.ReplaceKeyModels(ctx, tx, record.KeyRow, models); err != nil {
			if errors.Is(err, providerstore.ErrInvalidConfig) {
				adminFieldError(c, http.StatusUnprocessableEntity, "models", strings.TrimPrefix(err.Error(), "providerstore: "))
				return
			}
			adminKeyStoreError(c, err)
			return
		}
		if err := tx.Commit(ctx); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit key transaction failed")
			return
		}
		c.JSON(http.StatusOK, gin.H{"models": keyModelsJSON(models)})
	}
}

// loadReachableKey resolves one key of a provider and requires full reach. A
// key the caller does not own is the same 404 a missing key gets.
func loadReachableKey(c *gin.Context, q providerstore.Querier, identity *adminIdentity, providerID, keyID string, forUpdate bool) (providerstore.KeyRecord, bool) {
	record, err := providerstore.GetProviderKey(c.Request.Context(), q, providerID, keyID, forUpdate)
	if err != nil {
		if errors.Is(err, providerstore.ErrKeyNotFound) || isInvalidUUID(err) {
			adminNotFoundResponse(c)
			return providerstore.KeyRecord{}, false
		}
		adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider key failed")
		return providerstore.KeyRecord{}, false
	}
	if keyReachFor(identity, &record.KeyRow) != keyReachFull {
		adminNotFoundResponse(c)
		return providerstore.KeyRecord{}, false
	}
	return record, true
}

// providerModelJSON is one key model plus the key metadata the console needs to
// show and move it. The credential never leaves the server.
func providerModelJSON(record *providerstore.KeyRecord, model *providerstore.KeyModel) gin.H {
	fallbacks := model.Fallbacks
	if fallbacks == nil {
		fallbacks = []string{}
	}
	statuses := model.FallbackStatuses
	if statuses == nil {
		statuses = []int{}
	}
	var ownerID any
	if record.OwnerID != "" {
		ownerID = record.OwnerID
	}
	var last4 any
	if record.SecretLast4 != "" {
		last4 = record.SecretLast4
	}
	return gin.H{
		"alias":             model.Alias,
		"upstream_model":    model.UpstreamModel,
		"hidden":            model.Hidden,
		"fallbacks":         fallbacks,
		"fallback_statuses": statuses,
		"allow_shadow":      model.AllowShadow,
		"legacy_position":   model.LegacyPosition,
		"key_id":            record.ID,
		"key_name":          record.Name,
		"key_auth_scheme":   record.AuthScheme,
		"key_last4":         last4,
		"key_owner_id":      ownerID,
	}
}

// handleAdminProviderModelList lists every model the caller may manage for one
// provider, each with the key that serves it.
func handleAdminProviderModelList(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		ctx := c.Request.Context()
		identity := adminIdentityOf(c)
		providerID := strings.TrimSpace(c.Param("id"))
		if exists, err := providerstore.ProviderExists(ctx, state.pool, providerID); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider failed")
			return
		} else if !exists {
			adminNotFoundResponse(c)
			return
		}
		records, err := providerstore.ListProviderKeysVisibleTo(ctx, state.pool, providerID, identity.UserID)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider keys failed")
			return
		}
		models := make([]gin.H, 0)
		for i := range records {
			if keyReachFor(identity, &records[i].KeyRow) != keyReachFull {
				continue
			}
			rows, err := providerstore.ListKeyModels(ctx, state.pool, records[i].ID)
			if err != nil {
				adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider models failed")
				return
			}
			for _, model := range rows {
				models = append(models, providerModelJSON(&records[i], &model))
			}
		}
		c.JSON(http.StatusOK, gin.H{"models": models})
	}
}

type providerModelRequest struct {
	KeyID            string   `json:"key_id"`
	FromKeyID        string   `json:"from_key_id"`
	FromAlias        string   `json:"from_alias"`
	Alias            string   `json:"alias"`
	UpstreamModel    string   `json:"upstream_model"`
	Hidden           bool     `json:"hidden"`
	Fallbacks        []string `json:"fallbacks"`
	FallbackStatuses []int    `json:"fallback_statuses"`
	AllowShadow      bool     `json:"allow_shadow"`
	LegacyPosition   int      `json:"legacy_position"`
	AuthScheme       *string  `json:"auth_scheme"`
	AuthHeaderName   *string  `json:"auth_header_name"`
	Secret           *string  `json:"secret"`
	Shared           bool     `json:"shared"`
	KeyName          *string  `json:"key_name"`
	KeyOwnerID       *string  `json:"key_owner_id"`
}

// uniqueKeyName picks a key label inside the owner scope, suffixing a
// collision so two models may share an alias on different keys.
func uniqueKeyName(ctx context.Context, q providerstore.Querier, providerID, ownerID, base string) (string, bool) {
	if len(base) > keyNameMaxLength {
		base = base[:keyNameMaxLength]
	}
	for i := 1; i <= 50; i++ {
		name := base
		if i > 1 {
			suffix := fmt.Sprintf(" (%d)", i)
			keep := len(base)
			if keep > keyNameMaxLength-len(suffix) {
				keep = keyNameMaxLength - len(suffix)
			}
			name = base[:keep] + suffix
		}
		taken, err := providerstore.KeyNameTaken(ctx, q, providerID, ownerID, name)
		if err != nil {
			return "", false
		}
		if !taken {
			return name, true
		}
	}
	return "", false
}

func modelKeyName(ctx context.Context, q providerstore.Querier, providerID, ownerID, alias string) (string, bool) {
	return uniqueKeyName(ctx, q, providerID, ownerID, alias)
}

// handleAdminProviderModelCreate creates one model and the key that serves it,
// so the console manages the hierarchy provider > model > key.
func handleAdminProviderModelCreate(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		ctx := c.Request.Context()
		identity := adminIdentityOf(c)
		providerID := strings.TrimSpace(c.Param("id"))
		var body providerModelRequest
		if !decodeKeyRequest(c, &body) {
			return
		}
		body.Alias = strings.TrimSpace(body.Alias)
		body.UpstreamModel = strings.TrimSpace(body.UpstreamModel)
		if body.Alias == "" {
			adminFieldError(c, http.StatusBadRequest, "alias", "alias is required")
			return
		}
		if exists, err := providerstore.ProviderExists(ctx, state.pool, providerID); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider failed")
			return
		} else if !exists {
			adminNotFoundResponse(c)
			return
		}
		ownerID := identity.UserID
		if body.Shared {
			if !identity.Role.AtLeast(auth.RoleSuperuser) {
				adminAPIError(c, http.StatusForbidden, "forbidden", "only a superuser may create shared models")
				return
			}
			ownerID = ""
		}
		kw := keyWriteRequest{Secret: body.Secret, AuthHeaderName: body.AuthHeaderName}
		scheme := providerstore.SchemeNone
		switch {
		case body.AuthScheme != nil:
			scheme = strings.TrimSpace(*body.AuthScheme)
		case body.AuthHeaderName != nil && strings.TrimSpace(*body.AuthHeaderName) != "":
			adminFieldError(c, http.StatusBadRequest, "auth_scheme", "auth_scheme is required with auth_header_name")
			return
		case kw.carriesCredential():
			scheme = providerstore.SchemeBearer
		}
		if noneSchemeRejectsCredential(scheme, &kw) {
			adminFieldError(c, http.StatusUnprocessableEntity, "credential", "auth_scheme none does not accept a credential")
			return
		}
		name := ""
		if body.KeyName != nil {
			name = strings.TrimSpace(*body.KeyName)
			if name == "" || len(name) > keyNameMaxLength {
				adminFieldError(c, http.StatusBadRequest, "key_name", "key_name must be 1-100 characters")
				return
			}
			if taken, err := providerstore.KeyNameTaken(ctx, state.pool, providerID, ownerID, name); err != nil {
				adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider keys failed")
				return
			} else if taken {
				adminFieldError(c, http.StatusConflict, "key_name", "this key name is already used in this owner scope")
				return
			}
		} else {
			var ok bool
			name, ok = modelKeyName(ctx, state.pool, providerID, ownerID, body.Alias)
			if !ok {
				adminFieldError(c, http.StatusConflict, "alias", "no free key label for this model")
				return
			}
		}
		keyID, err := providerstore.NewKeyID(ctx, state.pool)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "allocate provider key id failed")
			return
		}
		enabled := true
		patch := kw.keyPatch()
		patch.Enabled, patch.AuthScheme = &enabled, &scheme
		row, err := providerstore.ApplyKeyPatch(providerstore.KeyRow{
			ID:         keyID,
			ProviderID: providerID,
			OwnerID:    ownerID,
			Name:       name,
			Enabled:    true,
			AuthScheme: scheme,
		}, patch, state.keyring)
		if err != nil {
			adminKeyCredentialError(c, err)
			return
		}
		tx, err := state.pool.Begin(ctx)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin model transaction failed")
			return
		}
		defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
		record, err := providerstore.InsertProviderKey(ctx, tx, row)
		if err != nil {
			adminKeyStoreError(c, err)
			return
		}
		model := providerstore.KeyModel{
			Alias:            body.Alias,
			UpstreamModel:    body.UpstreamModel,
			Hidden:           body.Hidden,
			Fallbacks:        body.Fallbacks,
			FallbackStatuses: body.FallbackStatuses,
			AllowShadow:      body.AllowShadow,
			LegacyPosition:   body.LegacyPosition,
		}
		if err := providerstore.UpsertKeyModel(ctx, tx, record.KeyRow, "", "", model); err != nil {
			if errors.Is(err, providerstore.ErrInvalidConfig) {
				adminFieldError(c, http.StatusUnprocessableEntity, "models", strings.TrimPrefix(err.Error(), "providerstore: "))
			} else {
				adminKeyStoreError(c, err)
			}
			return
		}
		if err := writeKeyAudit(ctx, tx, adminIdentityOf(c), "key.create", record.ID, record.OwnerID, record.ID, record.ProviderID, c.ClientIP(), keyAuditDetails(&record)); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
			return
		}
		if err := tx.Commit(ctx); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit model transaction failed")
			return
		}
		c.JSON(http.StatusCreated, gin.H{"model": providerModelJSON(&record, &model)})
	}
}

// handleAdminProviderModelUpsert writes one model onto the key named in the
// body. A non-empty from_key_id moves that row, so a model changes key without
// ever disappearing from both.
func handleAdminProviderModelUpsert(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		ctx := c.Request.Context()
		identity := adminIdentityOf(c)
		providerID := strings.TrimSpace(c.Param("id"))
		var body providerModelRequest
		if !decodeKeyRequest(c, &body) {
			return
		}
		body.KeyID = strings.TrimSpace(body.KeyID)
		body.FromKeyID = strings.TrimSpace(body.FromKeyID)
		body.FromAlias = strings.TrimSpace(body.FromAlias)
		body.Alias = strings.TrimSpace(body.Alias)
		body.UpstreamModel = strings.TrimSpace(body.UpstreamModel)
		if body.KeyID == "" {
			if body.Alias == "" {
				adminFieldError(c, http.StatusBadRequest, "alias", "alias is required")
				return
			}
			if body.FromAlias == "" {
				body.FromAlias = body.Alias
			}
			ownerID := identity.UserID
			if body.KeyOwnerID != nil {
				ownerID = strings.TrimSpace(*body.KeyOwnerID)
				if ownerID == "" && !identity.Role.AtLeast(auth.RoleSuperuser) {
					adminAPIError(c, http.StatusForbidden, "forbidden", "only a superuser may manage shared models")
					return
				}
			}
			model := providerstore.KeyModel{
				Alias:            body.Alias,
				UpstreamModel:    body.UpstreamModel,
				Hidden:           body.Hidden,
				Fallbacks:        body.Fallbacks,
				FallbackStatuses: body.FallbackStatuses,
				AllowShadow:      body.AllowShadow,
				LegacyPosition:   body.LegacyPosition,
			}
			tx, err := state.pool.Begin(ctx)
			if err != nil {
				adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin model transaction failed")
				return
			}
			defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
			records, err := providerstore.ListProviderKeysVisibleTo(ctx, tx, providerID, identity.UserID)
			if err != nil {
				adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider keys failed")
				return
			}
			updated := 0
			for i := range records {
				rec := &records[i]
				if rec.OwnerID != ownerID || keyReachFor(identity, &rec.KeyRow) != keyReachFull {
					continue
				}
				existing, err := providerstore.ListKeyModels(ctx, tx, rec.ID)
				if err != nil {
					adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider models failed")
					return
				}
				found := false
				for _, row := range existing {
					if row.Alias == body.FromAlias {
						found = true
						break
					}
				}
				if !found {
					continue
				}
				if err := providerstore.UpsertKeyModel(ctx, tx, rec.KeyRow, rec.ID, body.FromAlias, model); err != nil {
					if errors.Is(err, providerstore.ErrInvalidConfig) {
						adminFieldError(c, http.StatusUnprocessableEntity, "models", strings.TrimPrefix(err.Error(), "providerstore: "))
					} else {
						adminKeyStoreError(c, err)
					}
					return
				}
				updated++
			}
			if updated == 0 {
				adminNotFoundResponse(c)
				return
			}
			if err := tx.Commit(ctx); err != nil {
				adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit model transaction failed")
				return
			}
			c.JSON(http.StatusOK, gin.H{"updated": updated})
			return
		}
		tx, err := state.pool.Begin(ctx)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin model transaction failed")
			return
		}
		defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
		record, ok := loadReachableKey(c, tx, identity, providerID, body.KeyID, false)
		if !ok {
			return
		}
		model := providerstore.KeyModel{
			Alias:            body.Alias,
			UpstreamModel:    body.UpstreamModel,
			Hidden:           body.Hidden,
			Fallbacks:        body.Fallbacks,
			FallbackStatuses: body.FallbackStatuses,
			AllowShadow:      body.AllowShadow,
			LegacyPosition:   body.LegacyPosition,
		}
		if err := providerstore.UpsertKeyModel(ctx, tx, record.KeyRow, body.FromKeyID, body.FromAlias, model); err != nil {
			var pgErr *pgconn.PgError
			switch {
			case errors.Is(err, providerstore.ErrInvalidConfig):
				adminFieldError(c, http.StatusUnprocessableEntity, "models", strings.TrimPrefix(err.Error(), "providerstore: "))
			case errors.Is(err, providerstore.ErrKeyModelNotFound), isInvalidUUID(err):
				adminNotFoundResponse(c)
			case errors.As(err, &pgErr) && pgErr.Code == "23503":
				// The key vanished between the reach check and the write.
				adminNotFoundResponse(c)
			default:
				adminKeyStoreError(c, err)
			}
			return
		}
		if err := tx.Commit(ctx); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit model transaction failed")
			return
		}
		c.JSON(http.StatusOK, gin.H{"model": providerModelJSON(&record, &model)})
	}
}

// handleAdminProviderModelDelete removes one model from the key named in the
// body.
func handleAdminProviderModelDelete(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		ctx := c.Request.Context()
		identity := adminIdentityOf(c)
		providerID := strings.TrimSpace(c.Param("id"))
		var body struct {
			KeyID      string  `json:"key_id"`
			Alias      string  `json:"alias"`
			KeyOwnerID *string `json:"key_owner_id"`
		}
		if !decodeKeyRequest(c, &body) {
			return
		}
		body.KeyID = strings.TrimSpace(body.KeyID)
		body.Alias = strings.TrimSpace(body.Alias)
		if body.Alias == "" {
			adminFieldError(c, http.StatusBadRequest, "alias", "alias is required")
			return
		}
		if body.KeyID == "" {
			ownerID := identity.UserID
			if body.KeyOwnerID != nil {
				ownerID = strings.TrimSpace(*body.KeyOwnerID)
				if ownerID == "" && !identity.Role.AtLeast(auth.RoleSuperuser) {
					adminAPIError(c, http.StatusForbidden, "forbidden", "only a superuser may manage shared models")
					return
				}
			}
			tx, err := state.pool.Begin(ctx)
			if err != nil {
				adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin model transaction failed")
				return
			}
			defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
			records, err := providerstore.ListProviderKeysVisibleTo(ctx, tx, providerID, identity.UserID)
			if err != nil {
				adminAPIError(c, http.StatusInternalServerError, "internal_error", "read provider keys failed")
				return
			}
			removed := 0
			for i := range records {
				rec := &records[i]
				if rec.OwnerID != ownerID || keyReachFor(identity, &rec.KeyRow) != keyReachFull {
					continue
				}
				ok, err := providerstore.DeleteKeyModel(ctx, tx, rec.ID, body.Alias)
				if err != nil {
					adminAPIError(c, http.StatusInternalServerError, "internal_error", "delete model failed")
					return
				}
				if !ok {
					continue
				}
				removed++
				remaining, err := providerstore.CountKeyModels(ctx, tx, rec.ID)
				if err != nil {
					adminAPIError(c, http.StatusInternalServerError, "internal_error", "count model keys failed")
					return
				}
				if remaining == 0 {
					if err := writeKeyAudit(ctx, tx, identity, "key.delete", rec.ID, rec.OwnerID, rec.ID, rec.ProviderID, c.ClientIP(), keyAuditDetails(rec)); err != nil {
						adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
						return
					}
					if err := providerstore.DeleteProviderKey(ctx, tx, providerID, rec.ID); err != nil {
						adminKeyStoreError(c, err)
						return
					}
				}
			}
			if removed == 0 {
				adminNotFoundResponse(c)
				return
			}
			if err := tx.Commit(ctx); err != nil {
				adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit model transaction failed")
				return
			}
			c.JSON(http.StatusOK, gin.H{"removed": removed})
			return
		}
		tx, err := state.pool.Begin(ctx)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin model transaction failed")
			return
		}
		defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
		record, ok := loadReachableKey(c, tx, identity, providerID, body.KeyID, true)
		if !ok {
			return
		}
		removed, err := providerstore.DeleteKeyModel(ctx, tx, record.ID, body.Alias)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "delete model failed")
			return
		}
		if !removed {
			adminNotFoundResponse(c)
			return
		}
		// A model owns its key: remove the key once it serves no other model.
		remaining, err := providerstore.CountKeyModels(ctx, tx, record.ID)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "count model keys failed")
			return
		}
		if remaining == 0 {
			if err := writeKeyAudit(ctx, tx, identity, "key.delete", record.ID, record.OwnerID, record.ID, record.ProviderID, c.ClientIP(), keyAuditDetails(&record)); err != nil {
				adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
				return
			}
			if err := providerstore.DeleteProviderKey(ctx, tx, providerID, record.ID); err != nil {
				adminKeyStoreError(c, err)
				return
			}
		}
		if err := tx.Commit(ctx); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit model transaction failed")
			return
		}
		c.JSON(http.StatusOK, gin.H{"ok": true})
	}
}

// handleAdminKeyShare moves a key between the caller's scope and the shared
// scope. Ownership is part of the secret AAD and the schema forbids scope
// drift, so the key is recreated under the new owner and the original removed.
func handleAdminKeyShare(state *authState) gin.HandlerFunc {
	return func(c *gin.Context) {
		identity := adminIdentityOf(c)
		ctx := c.Request.Context()
		var body struct {
			Shared bool `json:"shared"`
		}
		if !decodeKeyRequest(c, &body) {
			return
		}
		if !identity.Role.AtLeast(auth.RoleSuperuser) {
			adminAPIError(c, http.StatusForbidden, "forbidden", "only a superuser may share or unshare a key")
			return
		}
		tx, err := state.pool.Begin(ctx)
		if err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "begin key transaction failed")
			return
		}
		defer func() { _ = tx.Rollback(context.Background()) }() //nolint:errcheck // best-effort rollback after an aborted write
		record, _, ok := loadKey(c, tx, identity, true)
		if !ok {
			return
		}
		if (record.OwnerID == "") == body.Shared {
			c.JSON(http.StatusOK, keyJSON(&record))
			return
		}
		ownerID := identity.UserID
		if body.Shared {
			ownerID = ""
		}
		name, ok := uniqueKeyName(ctx, tx, record.ProviderID, ownerID, record.Name)
		if !ok {
			adminFieldError(c, http.StatusConflict, "name", "no free key name in the target owner scope")
			return
		}
		next, err := providerstore.CopyKeyToOwner(ctx, tx, record.KeyRow, ownerID, name, state.keyring)
		if err != nil {
			switch {
			case errors.Is(err, providerstore.ErrInvalidCredentialSource),
				errors.Is(err, providerstore.ErrClearSecretNotAllowed):
				adminFieldError(c, http.StatusUnprocessableEntity, "credential", strings.TrimPrefix(err.Error(), "providerstore: "))
			case errors.Is(err, providerstore.ErrMissingMasterKey):
				adminAPIError(c, http.StatusInternalServerError, "master_key_missing", "provider key encryption is not configured")
			default:
				adminKeyStoreError(c, err)
			}
			return
		}
		if err := writeKeyAudit(ctx, tx, identity, "key.delete", record.ID, record.OwnerID, record.ID, record.ProviderID, c.ClientIP(), keyAuditDetails(&record)); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
			return
		}
		action := "key.share"
		if !body.Shared {
			action = "key.unshare"
		}
		if err := writeKeyAudit(ctx, tx, identity, action, next.ID, next.OwnerID, next.ID, next.ProviderID, c.ClientIP(), keyAuditDetails(&next)); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "write key audit failed")
			return
		}
		if err := tx.Commit(ctx); err != nil {
			adminAPIError(c, http.StatusInternalServerError, "internal_error", "commit key transaction failed")
			return
		}
		c.JSON(http.StatusOK, keyJSON(&next))
	}
}
