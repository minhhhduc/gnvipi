package providerstore

// PublicModelID returns the caller-facing name of a shared-key mapping:
// shared/{provider}/{alias}. A shared mapping belongs to the operator, so its
// upstream model and credential stay hidden, but the name is readable and
// stable across restarts and instances without a stored column.
func PublicModelID(providerID, alias string) string {
	return "shared/" + providerID + "/" + alias
}
