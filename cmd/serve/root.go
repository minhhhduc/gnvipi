package main

import (
	"context"
	"crypto/rand"
	"encoding/base64"
	"errors"
	"fmt"
	"log"
	"os"
	"strings"

	"github.com/minhhhduc/gnvipi/internal/auth"
)

const (
	// rootPasswordEnv overrides the seeded root password. A password set here is
	// taken as final: the account is not forced to change it.
	rootPasswordEnv = "GNVIPI_ROOT_PASSWORD"
	// rootEmailEnv optionally sets the built-in root account email on first seed
	// (or backfills it when the root account has no email yet).
	rootEmailEnv = "GNVIPI_ROOT_EMAIL"
)

// ensureRootAccount seeds the built-in root account so every database-mode
// install keeps an identity that user management cannot delete, rename, demote
// or disable. An account that already exists is left alone apart from a role
// promotion, so a password the operator set survives restarts.
func ensureRootAccount(ctx context.Context, state *authState) error {
	password := os.Getenv(rootPasswordEnv)
	if strings.TrimSpace(password) == "" {
		if _, err := auth.GetUserByUsername(ctx, state.pool, auth.RootUsername); err != nil {
			if errors.Is(err, auth.ErrUserNotFound) {
				return fmt.Errorf("%s must be set before the first database-mode start", rootPasswordEnv)
			}
			return fmt.Errorf("root account: %w", err)
		}
		// The account already exists, so EnsureRoot never uses this value; it
		// only satisfies the non-empty seeding contract.
		var placeholder [32]byte
		if _, err := rand.Read(placeholder[:]); err != nil {
			return fmt.Errorf("root account: generate placeholder credential: %w", err)
		}
		password = base64.RawURLEncoding.EncodeToString(placeholder[:])
	}
	user, created, err := auth.EnsureRoot(ctx, state.pool, auth.RootInput{
		Username: auth.RootUsername,
		Email:    os.Getenv(rootEmailEnv),
		Password: password,
	}, state.password)
	if err != nil {
		return fmt.Errorf("root account: %w", err)
	}
	if created {
		log.Printf("auth: seeded built-in root account %q", user.Username)
	}
	return nil
}
