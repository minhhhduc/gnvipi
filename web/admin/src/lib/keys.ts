import { isSuperuserLevelRole, type AdminUser } from "./auth";
import type { KeyModel, ProviderKey } from "./types";

export type KeyReach = "full" | "none";

export const AUTH_SCHEMES = ["bearer", "header", "basic", "none"] as const;

function optionalString(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function optionalNumber(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function stringList(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
}

function numberList(value: unknown): number[] {
  return Array.isArray(value) ? value.filter((item): item is number => typeof item === "number" && Number.isFinite(item)) : [];
}

function requiredString(value: unknown, field: string): string {
  if (typeof value !== "string" || !value) throw new Error(`Invalid keys response: ${field}`);
  return value;
}

/**
 * Only the fields the screens render cross into the UI. Writes are separate, so
 * plaintext from the OTP reveal flow cannot survive this key-list parser.
 */
function keyRecord(value: unknown): ProviderKey {
  if (!value || typeof value !== "object") throw new Error("Invalid keys response: key");
  const raw = value as Record<string, unknown>;
  return {
    id: requiredString(raw.id, "id"),
    provider_id: requiredString(raw.provider_id, "provider_id"),
    owner_id: typeof raw.owner_id === "string" && raw.owner_id ? raw.owner_id : null,
    name: requiredString(raw.name, "name"),
    enabled: raw.enabled === true,
    auth_scheme: optionalString(raw.auth_scheme) || "none",
    auth_header_name: optionalString(raw.auth_header_name),
    has_secret: raw.has_secret === true,
    secret_last4: typeof raw.secret_last4 === "string" && raw.secret_last4 ? raw.secret_last4 : null,
    has_key_env: raw.has_key_env === true,
    has_key_ref: raw.has_key_ref === true,
    key_env: optionalString(raw.key_env),
    key_ref: optionalString(raw.key_ref),
    created_at: typeof raw.created_at === "string" ? raw.created_at : null,
    updated_at: typeof raw.updated_at === "string" ? raw.updated_at : null,
  };
}

export function parseKeyList(value: unknown): ProviderKey[] {
  if (!value || typeof value !== "object") throw new Error("Invalid keys response");
  const body = value as Record<string, unknown>;
  if (!Array.isArray(body.keys)) throw new Error("Invalid keys response");
  return body.keys.map(keyRecord);
}

/** One model row plus the key that serves it. */
export interface ManagedModel extends KeyModel {
  key_id: string;
  key_name: string;
  key_auth_scheme: string;
  key_last4: string | null;
  key_owner_id: string | null;
}

export function parseManagedModels(value: unknown): ManagedModel[] {
  if (!value || typeof value !== "object") throw new Error("Invalid models response");
  const body = value as Record<string, unknown>;
  if (!Array.isArray(body.models)) throw new Error("Invalid models response");
  return body.models.map((item) => {
    if (!item || typeof item !== "object") throw new Error("Invalid models response");
    const raw = item as Record<string, unknown>;
    return {
      alias: requiredString(raw.alias, "alias"),
      upstream_model: optionalString(raw.upstream_model),
      hidden: raw.hidden === true,
      fallbacks: stringList(raw.fallbacks),
      fallback_statuses: numberList(raw.fallback_statuses),
      allow_shadow: raw.allow_shadow === true,
      legacy_position: optionalNumber(raw.legacy_position),
      key_id: requiredString(raw.key_id, "key_id"),
      key_name: optionalString(raw.key_name),
      key_auth_scheme: optionalString(raw.key_auth_scheme),
      key_last4: typeof raw.key_last4 === "string" && raw.key_last4 ? raw.key_last4 : null,
      key_owner_id: typeof raw.key_owner_id === "string" && raw.key_owner_id ? raw.key_owner_id : null,
    };
  });
}

/** What the UI may say about a key's credential: presence and last four only. */
export function keyCredentialLabel(key: ProviderKey): string {
  if (key.has_secret) return key.secret_last4 ? `•••• ${key.secret_last4}` : "Key set";
  return "No key";
}

export function keyOwnerLabel(user: AdminUser, key: ProviderKey): string {
  if (!key.owner_id) return "shared";
  return key.owner_id === user.id ? "you" : key.owner_id;
}

/**
 * Per-row reach, mirroring the server: a key belongs to its owner. A shared key
 * has no owner and only a superuser manages it. No account reaches another
 * account's key, root included.
 */
export function keyReach(user: AdminUser, key: ProviderKey): KeyReach {
  if (key.owner_id && key.owner_id === user.id) return "full";
  if (!key.owner_id && isSuperuserLevelRole(user.role)) return "full";
  return "none";
}

export function canManageProviders(role: string): boolean {
  return isSuperuserLevelRole(role) || role === "admin";
}

export function canEditKey(reach: KeyReach): boolean {
  return reach === "full";
}

export function canTestKey(reach: KeyReach): boolean {
  return reach === "full";
}

export function canDeleteKey(reach: KeyReach): boolean {
  return reach === "full";
}

export function canToggleKey(reach: KeyReach): boolean {
  return reach === "full";
}

export function keyNameError(name: string): string | null {
  const runes = [...name.trim()].length;
  if (!runes) return "Key name is required";
  if (runes > 100) return "Key name must be at most 100 characters";
  return null;
}

export interface KeyFormInput {
  name: string;
  enabled: boolean;
  authScheme: string;
  authHeaderName?: string;
  secret?: string;
  keyEnv?: string;
  keyRef?: string;
  /** Legacy payload support; the server rejects new key_ref writes for every role. */
  allowKeyRef?: boolean;
}

function keyPayload(input: KeyFormInput): Record<string, unknown> {
  const trimmed = input.name.trim();
  const error = keyNameError(trimmed);
  if (error) throw new Error(error);
  const payload: Record<string, unknown> = {
    name: trimmed,
    enabled: input.enabled,
    auth_scheme: input.authScheme,
  };
  if (input.authScheme === "none") return payload;
  if (input.authScheme === "header") {
    const header = (input.authHeaderName ?? "").trim();
    if (!header) throw new Error("Header name is required for header auth");
    payload.auth_header_name = header;
  }
  const keyEnv = input.keyEnv?.trim() ?? "";
  const keyRef = input.allowKeyRef ? input.keyRef?.trim() ?? "" : "";
  if (keyEnv && keyRef) throw new Error("Use either key_env or key_ref, not both");
  if (input.secret) payload.secret = input.secret;
  if (keyEnv) payload.key_env = keyEnv;
  if (keyRef) payload.key_ref = keyRef;
  return payload;
}

/** Create body. A shared key (`owner_id: null`) is superuser-only on the server. */
export function keyCreatePayload(input: KeyFormInput, options: { shared?: boolean } = {}): Record<string, unknown> {
  const payload = keyPayload(input);
  if (options.shared) payload.owner_id = null;
  return payload;
}

/** Update body: ownership is immutable and a blank secret keeps the stored one. */
export function keyUpdatePayload(input: KeyFormInput): Record<string, unknown> {
  return keyPayload(input);
}

export interface ModelFields {
  alias: string;
  upstreamModel: string;
  hidden?: boolean;
  fallbacks?: string[];
  fallbackStatuses?: number[];
  allowShadow?: boolean;
  legacyPosition?: number;
}

export interface CreateModelInput extends ModelFields {
  keyName?: string;
  authKey?: string;
  apiKey?: string;
  shared?: boolean;
}

function modelBody(input: ModelFields): Record<string, unknown> {
  const alias = input.alias.trim();
  if (!alias) throw new Error("Model is required");
  const upstream = input.upstreamModel.trim();
  return {
    alias,
    upstream_model: alias.endsWith("/*") ? upstream : upstream || alias,
    hidden: !!input.hidden,
    fallbacks: input.fallbacks ?? [],
    fallback_statuses: input.fallbackStatuses ?? [],
    allow_shadow: !!input.allowShadow,
    legacy_position: input.legacyPosition ?? 0,
  };
}

/** Create one model together with its first key. */
export function createModelPayload(input: CreateModelInput): Record<string, unknown> {
  const payload = modelBody(input);
  const auth = input.authKey?.trim() ?? "";
  const api = input.apiKey?.trim() ?? "";
  const scheme = auth ? "bearer" : api ? "header" : "none";
  payload.auth_scheme = scheme;
  if (auth || api) {
    payload.secret = auth && api
      ? JSON.stringify({ auth_key: auth, api_key: api, api_key_header: "x-api-key" })
      : auth || api;
  }
  if (scheme === "header") payload.auth_header_name = "x-api-key";
  const keyName = input.keyName?.trim();
  if (keyName) payload.key_name = keyName;
  if (input.shared) payload.shared = true;
  return payload;
}

/** Update every key row of one model. */
export function updateModelPayload(input: ModelFields & { fromAlias?: string; keyOwnerID?: string | null }): Record<string, unknown> {
  return {
    ...modelBody(input),
    ...(input.fromAlias ? { from_alias: input.fromAlias } : {}),
    key_owner_id: input.keyOwnerID ?? "",
  };
}

/** Delete a model across all of its keys. */
export function deleteModelPayload(alias: string, keyOwnerID: string | null): Record<string, unknown> {
  return { alias: alias.trim(), key_owner_id: keyOwnerID ?? "" };
}

/** Detach one key from one model. */
export function managedModelDeletePayload(keyId: string, alias: string): Record<string, unknown> {
  return { key_id: keyId, alias: alias.trim() };
}

export async function copyBaseUrl(value: string, write?: (text: string) => Promise<void>): Promise<boolean> {
  if (!value) return false;
  try {
    await (write ?? ((text: string) => navigator.clipboard.writeText(text)))(value);
    return true;
  } catch {
    return false;
  }
}
