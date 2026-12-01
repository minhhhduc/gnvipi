package providerstore

import (
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"net/http"
	"strings"

	"github.com/minhhhduc/gnvipi/internal/gateway/ir"
	"github.com/minhhhduc/gnvipi/internal/gateway/provider"
)

// Route is one key-aware routing decision. Provider is a defensive copy with
// the selected key's auth materialized.
type Route struct {
	Provider         *provider.Provider
	UpstreamModel    string
	UpstreamProtocol ir.Protocol
	Alias            string
	KeyID            string
	ProviderID       string
	OwnerID          string
	FallbackStatuses []int
	Candidates       []Route
	Fallbacks        []Route
}

// Router resolves aliases against a Store's published snapshot. It never
// routes across users: personal candidates are selected only for their owner,
// while shared candidates serve every account.
type Router struct {
	store *Store
	audit AuditFunc
	views *viewCache
}

// RouterOptions configures routing. Audit overrides the Store callback.
type RouterOptions struct {
	Audit AuditFunc
}

// NewRouter constructs a key-aware router over a snapshot store.
func NewRouter(store *Store) *Router {
	router := &Router{
		store: store,
		views: newViewCache(accountViewCapacity, nil),
	}
	if store != nil {
		router.audit = store.audit
	}
	return router
}

// NewRouterWithOptions constructs a router with an explicit audit callback.
func NewRouterWithOptions(store *Store, opts RouterOptions) *Router {
	router := NewRouter(store)
	if opts.Audit != nil {
		router.audit = opts.Audit
	}
	return router
}

func (r *Router) auditUnavailable(userID, model string, chain []selected) {
	if r.audit == nil {
		return
	}
	event := AuditEvent{Code: AuditCredentialUnavailable, UserID: userID, Model: model}
	for _, selection := range chain {
		event.ProviderIDs = append(event.ProviderIDs, selection.candidate.providerID)
		event.KeyIDs = append(event.KeyIDs, selection.candidate.keyID)
	}
	r.audit(event)
}

type selected struct {
	candidate *candidate
	upstream  string
	alias     string
}

// Resolve returns the first usable candidate plus its fallback chain.
func (r *Router) Resolve(ctx context.Context, userID, clientModel string, protocol ir.Protocol) (Route, error) {
	routes, err := r.ResolveCandidates(ctx, userID, clientModel, protocol)
	if err != nil {
		return Route{}, err
	}
	primary := routes[0]
	primary.Candidates = routes
	primary.Fallbacks = routes[1:]
	return primary, nil
}

// ResolveCandidates returns the ordered, credential-filtered candidate list.
// Credential-unresolvable candidates are skipped; when none remain the result
// is ErrCredentialUnavailable (503). Unknown aliases are ErrModelNotFound
// (404) and aliases known but unusable by this user are ErrKeyRequired (403).
// splitModelName returns the provider filter and the alias to match. A name is
// namespaced only when its first path segment names a configured provider.
func (s *Snapshot) splitModelName(model string) (providerID, alias string) {
	prefix, rest, ok := strings.Cut(model, "/")
	if !ok || rest == "" {
		return "", model
	}
	if _, exists := s.providers[prefix]; !exists {
		return "", model
	}
	return prefix, rest
}

func (r *Router) ResolveCandidates(ctx context.Context, userID, clientModel string, protocol ir.Protocol) ([]Route, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if strings.TrimSpace(clientModel) == "" {
		return nil, fmt.Errorf("%w: model must not be empty", ErrModelNotFound)
	}
	snapshot := r.store.Current()
	if snapshot == nil {
		return nil, ErrNoSnapshot
	}
	view := r.accountView(snapshot, userID)
	_, alias := snapshot.splitModelName(clientModel)
	_, servingKey, visible := view.lookup(alias, snapshot.isProtected)
	primary, err := selectPrimary(snapshot, userID, clientModel)
	if err != nil {
		if errors.Is(err, ErrModelNotFound) {
			// The view is the account's visibility record. A typo was never in
			// it and stays a plain 404; an alias it served (or served in the
			// previous version) is lazily evicted and answers with one typed
			// 404 whose message never says whether it exists for someone else.
			if visible {
				view.evict(servingKey)
				return nil, ErrModelNotAvailable
			}
			if retiredKey, ok := view.retiredKey(alias); ok {
				view.evict(retiredKey)
				return nil, ErrModelNotAvailable
			}
		}
		return nil, err
	}
	chain := append([]selected(nil), primary...)
	visited := map[string]bool{clientModel: true}
	for _, selection := range primary {
		appendFallbacks(snapshot, userID, selection.candidate.fallbacks, &chain, visited)
	}

	var routes []Route
	var credentialErr error
	for _, selection := range chain {
		route, err := r.materialize(ctx, selection)
		if err != nil {
			if isCredentialError(err) {
				credentialErr = err
			}
			continue
		}
		routes = append(routes, route)
	}
	if len(routes) == 0 {
		r.auditUnavailable(userID, clientModel, chain)
		if credentialErr != nil {
			return nil, fmt.Errorf("%w: %w", ErrCredentialUnavailable, credentialErr)
		}
		return nil, ErrCredentialUnavailable
	}
	return routes, nil
}

func appendFallbacks(snapshot *Snapshot, userID string, aliases []string, chain *[]selected, visited map[string]bool) {
	const maxCandidates = 8
	for _, raw := range aliases {
		if len(*chain) >= maxCandidates {
			return
		}
		alias := strings.TrimSpace(raw)
		if alias == "" || visited[alias] {
			continue
		}
		visited[alias] = true
		selections, err := selectExactOnly(snapshot, userID, alias, true)
		if err != nil {
			continue
		}
		for _, selection := range selections {
			if len(*chain) >= maxCandidates {
				return
			}
			*chain = append(*chain, selection)
			appendFallbacks(snapshot, userID, selection.candidate.fallbacks, chain, visited)
		}
	}
}

// selectPrimary implements the normative precedence: personal exact, personal
// wildcard (longest prefix), shared exact, shared wildcard. exactOnly
// is used for fallback aliases, which never match wildcards. A tier can yield
// several candidates; all of them are tried before the next tier or fallback.
func selectPrimary(snapshot *Snapshot, userID, model string) ([]selected, error) {
	return selectExactOnly(snapshot, userID, model, false)
}

func selectExactOnly(snapshot *Snapshot, userID, rawModel string, exactOnly bool) ([]selected, error) {
	providerFilter, model := snapshot.splitModelName(rawModel)
	if state, ok := snapshot.modelState[model]; ok && (state.Hidden || state.Deleted) {
		return nil, ErrModelHidden
	}
	if entry, ok := snapshot.sharedIDs[rawModel]; ok {
		if selections, err := selectSharedID(snapshot, userID, rawModel, entry); err != nil {
			return nil, err
		} else if len(selections) > 0 {
			return selections, nil
		}
	}
	if list := snapshot.personalEx[userID][model]; len(list) > 0 {
		if selections, err := pickExact(snapshot, list, model, snapshot.isProtected, providerFilter); err != nil {
			return nil, err
		} else if len(selections) > 0 {
			return selections, nil
		}
	}
	if !exactOnly {
		if selections, err := pickWildcard(snapshot, snapshot.personalWc[userID], model, snapshot.isProtected, providerFilter); err != nil {
			return nil, err
		} else if len(selections) > 0 {
			return selections, nil
		}
	}
	if list := snapshot.sharedEx[model]; len(list) > 0 {
		if selections, err := pickExact(snapshot, list, model, snapshot.isProtected, providerFilter); err != nil {
			return nil, err
		} else if len(selections) > 0 {
			return selections, nil
		}
	}
	if !exactOnly {
		if selections, err := pickWildcard(snapshot, snapshot.sharedWc, model, snapshot.isProtected, providerFilter); err != nil {
			return nil, err
		} else if len(selections) > 0 {
			return selections, nil
		}
	}
	if snapshot.aliasKnown(model, providerFilter) {
		providerID, hidden := snapshot.knownProvider(model, providerFilter)
		switch {
		case providerID != "":
			return nil, fmt.Errorf("%w: provider %q requires a key for alias %q; add an enabled provider key",
				ErrKeyRequired, providerID, model)
		case hidden:
			return nil, ErrModelHidden
		default:
			// Known but not usable: for example a protected model that may not
			// be shadowed. Never advise adding a key that cannot fix it.
			return nil, ErrModelNotFound
		}
	}
	return nil, ErrModelNotFound
}

// selectSharedID resolves a shared mapping's public id. The selection keeps the
// id as the alias, so nothing downstream echoes the alias the operator owns,
// and the protected-model rule runs against the alias the id stands for.
//
// A personal mapping for the same alias outranks the shared one exactly as it
// does for the alias itself, and AvailableModels stops advertising the id at the
// same moment, so the id stops resolving too.
func selectSharedID(snapshot *Snapshot, userID, id string, entry *sharedID) ([]selected, error) {
	if len(snapshot.personalEx[userID][entry.alias]) > 0 {
		return nil, nil
	}
	if state, ok := snapshot.modelState[entry.alias]; ok && (state.Hidden || state.Deleted) {
		return nil, ErrModelHidden
	}
	selections, err := pickExact(snapshot, entry.list, entry.alias, snapshot.isProtected, "")
	if err != nil {
		return nil, err
	}
	for i := range selections {
		selections[i].alias = id
	}
	return selections, nil
}

func pickExact(snapshot *Snapshot, list []*candidate, model string, isProtected func(string) bool, providerID string) ([]selected, error) {
	var out []selected
	hidden := false
	for _, c := range list {
		if providerID != "" && c.providerID != providerID {
			continue
		}
		if isProtected != nil && isProtected(model) && !c.allowShadow {
			continue
		}
		if c.hidden || snapshot.candidateBlocked(c) {
			hidden = true
			continue
		}
		out = append(out, selected{candidate: c, upstream: c.upstreamModel, alias: model})
	}
	if len(out) > 0 {
		return out, nil
	}
	if hidden {
		return nil, ErrModelHidden
	}
	return nil, nil
}

func pickWildcard(snapshot *Snapshot, list []*candidate, model string, isProtected func(string) bool, providerID string) ([]selected, error) {
	var out []selected
	bestPrefix := -1
	hidden := false
	for _, c := range list {
		if providerID != "" && c.providerID != providerID {
			continue
		}
		prefix := strings.TrimSuffix(c.alias, "*")
		if !strings.HasPrefix(model, prefix) || len(model) <= len(prefix) {
			continue
		}
		if isProtected != nil && isProtected(model) && !c.allowShadow {
			continue
		}
		if c.hidden || snapshot.candidateBlocked(c) {
			hidden = true
			continue
		}
		if bestPrefix < 0 {
			bestPrefix = len(prefix)
		}
		if len(prefix) != bestPrefix {
			continue
		}
		out = append(out, selected{
			candidate: c,
			upstream:  wildcardUpstream(c, model[len(prefix):]),
			alias:     model,
		})
	}
	if len(out) > 0 {
		return out, nil
	}
	if hidden {
		return nil, ErrModelHidden
	}
	return nil, nil
}

func wildcardUpstream(c *candidate, suffix string) string {
	return wildcardUpstreamValue(c.upstreamModel, suffix)
}

func (s *Snapshot) aliasKnown(model, providerID string) bool {
	if providerID == "" {
		if s.knownEx[model] {
			return true
		}
		for _, prefix := range s.knownWc {
			if strings.HasPrefix(model, prefix) && len(model) > len(prefix) {
				return true
			}
		}
		return false
	}
	for _, list := range s.personalEx {
		for _, c := range list[model] {
			if c.providerID == providerID {
				return true
			}
		}
	}
	for _, c := range s.sharedEx[model] {
		if c.providerID == providerID {
			return true
		}
	}
	for _, list := range s.personalWc {
		for _, c := range list {
			prefix := strings.TrimSuffix(c.alias, "*")
			if c.providerID == providerID && strings.HasPrefix(model, prefix) && len(model) > len(prefix) {
				return true
			}
		}
	}
	for _, c := range s.sharedWc {
		prefix := strings.TrimSuffix(c.alias, "*")
		if c.providerID == providerID && strings.HasPrefix(model, prefix) && len(model) > len(prefix) {
			return true
		}
	}
	return false
}

// knownProvider names the provider behind a known alias so the missing-key
// error can tell the user what to configure. It follows resolution tier order,
// skips hidden mappings and aliases that cannot shadow a protected model, and
// returns only an identifier, never credential material. hidden reports that a
// hidden mapping matched, so an alias known only through hidden rows is a 404.
func (s *Snapshot) knownProvider(model, filter string) (providerID string, hidden bool) {
	var personalExact *candidate
	for _, byAlias := range s.personalEx {
		list, hadHidden := s.eligibleCandidates(byAlias[model], model, filter)
		hidden = hidden || hadHidden
		if c := minCandidate(list); c != nil && (personalExact == nil || candidateLess(c, personalExact)) {
			personalExact = c
		}
	}
	if personalExact != nil {
		return personalExact.providerID, false
	}
	var lists [][]*candidate
	for _, list := range s.personalWc {
		eligible, hadHidden := s.eligibleCandidates(list, model, filter)
		hidden = hidden || hadHidden
		if len(eligible) > 0 {
			lists = append(lists, eligible)
		}
	}
	if c := longestWildcard(lists, model); c != nil {
		return c.providerID, false
	}
	list, hadHidden := s.eligibleCandidates(s.sharedEx[model], model, filter)
	hidden = hidden || hadHidden
	if c := minCandidate(list); c != nil {
		return c.providerID, false
	}
	sharedWildcards, hadHidden := s.eligibleCandidates(s.sharedWc, model, filter)
	hidden = hidden || hadHidden
	if c := longestWildcard([][]*candidate{sharedWildcards}, model); c != nil {
		return c.providerID, false
	}
	return "", hidden
}

// eligibleCandidates drops hidden mappings and aliases that may not shadow a
// protected model from the missing-key decision. The protected rule wins over
// hidden, matching pickExact, so a knowingly blocked shadow is not reported as
// hidden either.
func (s *Snapshot) eligibleCandidates(list []*candidate, model, providerID string) ([]*candidate, bool) {
	var out []*candidate
	hidden := false
	blocked := s.isProtected != nil && s.isProtected(model)
	for _, c := range list {
		if providerID != "" && c.providerID != providerID {
			continue
		}
		if blocked && !c.allowShadow {
			continue
		}
		if c.hidden || s.candidateBlocked(c) {
			hidden = true
			continue
		}
		out = append(out, c)
	}
	return out, hidden
}

func minCandidate(list []*candidate) *candidate {
	var best *candidate
	for _, c := range list {
		if best == nil || candidateLess(c, best) {
			best = c
		}
	}
	return best
}

// longestWildcard returns the candidate with the longest matching prefix,
// breaking ties with the normal candidate order.
func longestWildcard(lists [][]*candidate, model string) *candidate {
	bestLen := -1
	var best *candidate
	for _, list := range lists {
		for _, c := range list {
			prefix := strings.TrimSuffix(c.alias, "*")
			if !strings.HasPrefix(model, prefix) || len(model) <= len(prefix) {
				continue
			}
			if len(prefix) > bestLen || (len(prefix) == bestLen && (best == nil || candidateLess(c, best))) {
				bestLen = len(prefix)
				best = c
			}
		}
	}
	return best
}

func (r *Router) materialize(ctx context.Context, selection selected) (Route, error) {
	c := selection.candidate
	var credential ResolvedCredential
	switch c.key.AuthScheme {
	case SchemeNone:
	case SchemeBearer, SchemeHeader, SchemeBasic:
		if c.key.HasSecret() {
			if c.credential != nil {
				return Route{}, c.credential
			}
			if !c.hasResolved {
				return Route{}, ErrCredentialUnavailable
			}
			credential = c.resolved
		} else {
			resolved, err := ResolveKeyCredential(ctx, c.key, r.store.Keyring(), r.store.Refs())
			if err != nil {
				return Route{}, err
			}
			credential = resolved
		}
	default:
		return Route{}, fmt.Errorf("%w: key %s has unsupported scheme", ErrInvalidCredentialSource, c.key.ID)
	}

	definition := provider.Clone(c.definition)
	// The paired api_key travels alongside the auth key, in the header the key
	// names in auth_header_name.
	if credential.APIKey != "" {
		if definition.Headers == nil {
			definition.Headers = map[string]string{}
		}
		definition.Headers[credential.APIKeyHeader] = credential.APIKey
	}
	switch c.key.AuthScheme {
	case SchemeNone:
		definition.Auth = provider.Auth{Scheme: provider.AuthNone}
	case SchemeBearer:
		definition.Auth = provider.Auth{Scheme: provider.AuthBearer, Key: credential.Raw}
	case SchemeHeader:
		definition.Auth = provider.Auth{Scheme: provider.AuthAPIKey, Key: credential.Raw}
		if !strings.EqualFold(c.key.AuthHeaderName, "x-api-key") {
			definition.Auth.HeaderName = c.key.AuthHeaderName
		}
	case SchemeBasic:
		token := credential.Basic.Username + ":" + credential.Basic.Password
		definition.Auth = provider.Auth{
			Scheme:     provider.AuthAPIKey,
			Key:        "Basic " + base64.StdEncoding.EncodeToString([]byte(token)),
			HeaderName: "Authorization",
		}
	}
	return Route{
		Provider:         &definition,
		UpstreamModel:    selection.upstream,
		UpstreamProtocol: definition.Protocol,
		Alias:            selection.alias,
		KeyID:            c.key.ID,
		ProviderID:       c.providerID,
		OwnerID:          c.ownerID,
		FallbackStatuses: append([]int(nil), c.fallbackStatuses...),
	}, nil
}

func isCredentialError(err error) bool {
	for _, sentinel := range []error{
		ErrCredentialUnavailable,
		ErrUnsupportedReference,
		ErrMissingMasterKey,
		ErrDecrypt,
		ErrUnknownKeyVersion,
		ErrInvalidCredentialSource,
		ErrInvalidNonce,
		ErrInvalidCiphertext,
	} {
		if errors.Is(err, sentinel) {
			return true
		}
	}
	return false
}

// FallbackTriggered applies fallback_statuses semantics. Empty means the
// default 408, 429 and all 5xx set.
func FallbackTriggered(status int, configured []int) bool {
	if len(configured) > 0 {
		for _, candidate := range configured {
			if candidate == status {
				return true
			}
		}
		return false
	}
	return status == http.StatusRequestTimeout ||
		status == http.StatusTooManyRequests ||
		(status >= 500 && status <= 599)
}

// StatusForError maps routing errors to the HTTP statuses in the design.
func StatusForError(err error) int {
	switch {
	case errors.Is(err, ErrModelNotFound), errors.Is(err, ErrModelHidden):
		return http.StatusNotFound
	case errors.Is(err, ErrKeyRequired):
		return http.StatusForbidden
	case errors.Is(err, ErrCredentialUnavailable),
		errors.Is(err, ErrUnsupportedReference),
		errors.Is(err, ErrNoSnapshot),
		errors.Is(err, ErrMissingMasterKey),
		errors.Is(err, ErrDecrypt),
		errors.Is(err, ErrUnknownKeyVersion):
		return http.StatusServiceUnavailable
	default:
		return http.StatusInternalServerError
	}
}
