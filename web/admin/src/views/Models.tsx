import { useEffect, useState } from "preact/hooks";
import { api } from "../lib/api";
import { isSuperuserLevelRole, type AdminUser } from "../lib/auth";
import type { ModelInfo, ModelsResponse, NvidiaRescanResult, Provider, ProviderKey, TestResult } from "../lib/types";
import { buildUpstreamModel } from "../lib/helpers";
import { dateLabel, message } from "../lib/admin";
import {
  canDeleteKey,
  canEditKey,
  canManageProviders,
  canTestKey,
  canToggleKey,
  copyBaseUrl,
  keyCreatePayload,
  keyCredentialLabel,
  keyOwnerLabel,
  keyReach,
  keyUpdatePayload,
  managedModelDeletePayload,
  managedModelPayload,
  parseKeyList,
  parseManagedModels,
  type ManagedModel,
  type ManagedModelInput,
} from "../lib/keys";
import {
  BaseUrlLine,
  Card,
  CardHead,
  Dialog,
  Empty,
  IconDots,
  PageHeader,
  Switch,
  useUi,
} from "../components/ui";
import { useGateway } from "../lib/context";
import { HealthPill } from "../components/Shell";
import { ModelApiGuide } from "../components/ApiGuide";
import { formatProviderTestResult, ProviderEditor, ProviderTestResultBadge } from "../components/ProviderEditor";

type KeyDialogState =
  | { kind: "create" }
  | { kind: "edit"; key: ProviderKey }
  | { kind: "delete"; key: ProviderKey }
  | null;

/** Superuser/admin-only trigger for a live Playground catalog rescan. */
export function NvidiaRescanButton({ role, busy, onClick }: { role: string; busy: boolean; onClick: () => void }) {
  if (!canManageProviders(role)) return null;
  return (
    <button class="btn" disabled={busy} onClick={onClick}>
      {busy ? "Rescanning…" : "Rescan NVIDIA models"}
    </button>
  );
}

export function rescanSummary(result: NvidiaRescanResult): string {
  return `${result.added} added, ${result.updated} updated, ${result.removed} removed`;
}

export function ModelsView({ user }: { user: AdminUser }) {
  const { toast, setBanner } = useUi();
  const { navSeq } = useGateway();
  const operator = canManageProviders(user.role);
  const [providers, setProviders] = useState<Provider[]>([]);
  const [loading, setLoading] = useState(true);
  const [selectedID, setSelectedID] = useState<string | null>(null);
  const [nvidiaOpen, setNvidiaOpen] = useState(false);
  const [nvidiaModels, setNvidiaModels] = useState<ModelInfo[]>([]);
  const [nvidiaLoading, setNvidiaLoading] = useState(false);
  const [callModel, setCallModel] = useState<string | null>(null);

  // Clicking Models in the nav returns to the provider list, even when the
  // view is already on screen with a provider open.
  useEffect(() => {
    setSelectedID(null);
    setNvidiaOpen(false);
  }, [navSeq]);
  const [menu, setMenu] = useState<string | null>(null);
  const [editor, setEditor] = useState<{ open: boolean; provider: Provider | null } | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<Provider | null>(null);
  const [busy, setBusy] = useState(false);
  const [tests, setTests] = useState<Record<string, TestResult>>({});
  const [rescanBusy, setRescanBusy] = useState(false);
  const [rescanResult, setRescanResult] = useState<NvidiaRescanResult | null>(null);
  const [rescanError, setRescanError] = useState<string | null>(null);

  const runRescan = async () => {
    setRescanBusy(true);
    setRescanError(null);
    try {
      const result = await api<NvidiaRescanResult>("/admin/api/nvidia/models/rescan", { method: "POST", body: {} });
      setRescanResult(result);
      await load();
      // The rescan rewrites the catalog, so the models on screen are stale
      // until they are read again.
      if (nvidiaOpen) await loadNvidiaModels();
    } catch (err) {
      setRescanResult(null);
      setRescanError(message(err));
    } finally {
      setRescanBusy(false);
    }
  };

  const load = async () => {
    try {
      const list = await api<Provider[]>("/admin/api/providers");
      setProviders(list);
      setLoading(false);
      setBanner(null, undefined, "models");
    } catch (err) {
      setLoading(false);
      setBanner(`Providers failed to load: ${message(err)}`, () => void load(), "models");
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const selected = selectedID ? providers.find((p) => p.id === selectedID) ?? null : null;

  const copyProviderBaseUrl = async (provider: Provider) => {
    const ok = await copyBaseUrl(provider.base_url);
    toast(ok ? `Copied ${provider.name} base URL` : "Copy failed: clipboard unavailable", ok ? "ok" : "bad");
  };

  const toggleProvider = async (provider: Provider, enabled: boolean) => {
    try {
      await api(`/admin/api/providers/${encodeURIComponent(provider.id)}`, { method: "PUT", body: { ...provider, enabled } });
      setProviders((prev) => prev.map((p) => (p.id === provider.id ? { ...p, enabled } : p)));
      toast(`${enabled ? "Enabled" : "Disabled"} ${provider.id}`);
    } catch (err) {
      toast(`Toggle failed: ${message(err)}`, "bad");
    }
  };

  const runProviderTest = async (provider: Provider) => {
    setMenu(null);
    try {
      const result = await api<TestResult>(`/admin/api/providers/${encodeURIComponent(provider.id)}/test`, { method: "POST", body: {} });
      setTests((prev) => ({ ...prev, [provider.id]: result }));
      setBanner(
        result.ok ? null : `Provider test failed: ${provider.name}: ${formatProviderTestResult(result)}`,
        result.ok ? undefined : () => void runProviderTest(provider),
        "provider-test",
      );
    } catch (err) {
      const result: TestResult = { ok: false, status: "error", error: message(err) };
      setTests((prev) => ({ ...prev, [provider.id]: result }));
      setBanner(`Provider test failed: ${provider.name}: ${formatProviderTestResult(result)}`, () => void runProviderTest(provider), "provider-test");
    }
  };

  const deleteProvider = async () => {
    if (!confirmDelete) return;
    setBusy(true);
    try {
      await api(`/admin/api/providers/${encodeURIComponent(confirmDelete.id)}`, { method: "DELETE" });
      toast(`Deleted provider ${confirmDelete.id}`);
      setConfirmDelete(null);
      setSelectedID(null);
      await load();
    } catch (err) {
      toast(`Delete failed: ${message(err)}`, "bad");
    } finally {
      setBusy(false);
    }
  };

  const loadNvidiaModels = async () => {
    setNvidiaLoading(true);
    try {
      const body = await api<ModelsResponse>("/admin/api/models");
      setNvidiaModels((body.models ?? []).filter((model) => !model.custom));
    } catch (err) {
      toast(`NVIDIA models unavailable: ${message(err)}`, "bad");
    } finally {
      setNvidiaLoading(false);
    }
  };

  const openNvidia = async () => {
    setNvidiaOpen(true);
    await loadNvidiaModels();
  };

  if (callModel) {
    return <ModelCallView model={callModel} onBack={() => setCallModel(null)} />;
  }

  if (nvidiaOpen) {
    return (
      <>
        <PageHeader title="NVIDIA Playground" sub="Shared Chrome captcha pool · no per-user key">
          <HealthPill />
          <NvidiaRescanButton role={user.role} busy={rescanBusy} onClick={() => void runRescan()} />
          <button class="btn" onClick={() => setNvidiaOpen(false)}>All providers</button>
        </PageHeader>
        {operator && (rescanResult || rescanError) && (
          <div
            class={`mb-3 rounded-lg border px-3 py-2 text-xs ${rescanError ? "border-bad bg-bad-soft text-bad" : "border-line text-dim"}`}
            role={rescanError ? "alert" : "status"}
          >
            {rescanError
              ? `Rescan failed: ${rescanError}`
              : `Rescan complete: ${rescanSummary(rescanResult!)} · ${new Date(rescanResult!.scanned_at).toLocaleString()}`}
          </div>
        )}
        <Card>
          <CardHead title="Models" sub={`${nvidiaModels.length} available`} />
          {nvidiaLoading ? (
            <Empty title="Loading…" body="Reading the NVIDIA catalog." />
          ) : nvidiaModels.length === 0 ? (
            <Empty title="No NVIDIA models" body={operator ? "Run a rescan to load the Playground catalog." : "No Playground models are available right now."} />
          ) : (
            <table class="table">
              <thead>
                <tr><th>Model</th><th>Publisher</th><th>Status</th><th /></tr>
              </thead>
              <tbody>
                {nvidiaModels.map((model) => (
                  <tr key={model.id}>
                    <td>
                      <button type="button" class="mono text-left text-[12px] hover:text-accent" aria-label={`Call ${model.id}`} onClick={() => setCallModel(model.id)}>
                        {model.id}
                      </button>
                    </td>
                    <td class="muted">{model.publisher || "—"}</td>
                    <td class="muted">{model.hidden ? "hidden" : "available"}</td>
                    <td class="whitespace-nowrap text-right">
                      <button class="btn btn-sm" onClick={() => setCallModel(model.id)}>Call</button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </Card>
      </>
    );
  }

  if (selected) {
    return (
      <ProviderKeys
        provider={selected}
        user={user}
        onBack={() => setSelectedID(null)}
        onCall={setCallModel}
        onCopyBaseUrl={() => void copyProviderBaseUrl(selected)}
      />
    );
  }

  return (
    <>
      <PageHeader title="Models" sub="Providers, their models and the key each model uses">
        <HealthPill />
        <span class="text-xs text-dim">{providers.length} providers</span>
        <button class="btn" onClick={() => setCallModel("automode")}>Call API</button>
        <NvidiaRescanButton role={user.role} busy={rescanBusy} onClick={() => void runRescan()} />
        {operator && <button class="btn btn-primary" onClick={() => setEditor({ open: true, provider: null })}>Add provider</button>}
      </PageHeader>

      {operator && (rescanResult || rescanError) && (
        <div
          class={`mb-3 rounded-lg border px-3 py-2 text-xs ${rescanError ? "border-bad bg-bad-soft text-bad" : "border-line text-dim"}`}
          role={rescanError ? "alert" : "status"}
        >
          {rescanError
            ? `Rescan failed: ${rescanError}`
            : `Rescan complete: ${rescanSummary(rescanResult!)} · ${new Date(rescanResult!.scanned_at).toLocaleString()}`}
        </div>
      )}

      <div class="mb-2.5 flex items-center justify-between">
        <h2 class="text-sm font-semibold">Upstream providers</h2>
        <span class="text-xs text-dim">Select a provider to manage its keys</span>
      </div>
      {loading ? (
        <Card><Empty title="Loading…" body="Reading providers." /></Card>
      ) : (
        <div class="grid gap-2.5">
          <div class="card relative px-3 py-2.5">
            <div class="flex items-center gap-2">
              <span class="pill pill-ok">● shared</span>
              <b class="text-[13px]">NVIDIA Playground</b>
              <span class="chip">captcha</span>
            </div>
            <div class="mt-1.5 text-[11px] text-dim">
              Built-in models served through the shared Chrome captcha pool; no per-user key.
            </div>
            <div class="mt-2 flex flex-wrap items-center gap-1.5">
              <button class="btn btn-sm" onClick={() => void openNvidia()}>View models</button>
            </div>
          </div>
          {providers.length === 0 && (
            <Card><Empty title="No upstream providers" body={operator ? "Add one to route gateway models to an upstream API." : "No additional providers are available to your account."} /></Card>
          )}
          {providers.map((provider) => (
            <div key={provider.id} class="card relative px-3 py-2.5">
              <div class="flex items-center gap-2">
                <span class={`pill ${provider.enabled ? "pill-ok" : "pill-mute"}`}>● {provider.enabled ? "enabled" : "disabled"}</span>
                <b class="text-[13px]">{provider.name}</b>
                <span class="chip">{provider.protocol}</span>
                {operator && (
                  <button
                    class="menu ml-auto grid size-[26px] place-items-center rounded-[7px] border border-line bg-panel text-dim"
                    aria-label={`Actions for ${provider.id}`}
                    onClick={() => setMenu(menu === provider.id ? null : provider.id)}
                  >
                    <IconDots />
                  </button>
                )}
              </div>
              {provider.base_url && (
                <div class="mt-1.5">
                  <BaseUrlLine url={provider.base_url} onCopy={() => void copyProviderBaseUrl(provider)} />
                </div>
              )}
              <div class="mt-2 flex flex-wrap items-center gap-1.5">
                <button class="btn btn-sm" onClick={() => setSelectedID(provider.id)}>Manage models</button>
                <span class="text-[11px] text-dim">{(provider.models || []).length} models</span>
                {operator && <Switch checked={!!provider.enabled} onChange={(v) => void toggleProvider(provider, v)} label={`Enable ${provider.id}`} />}
                {tests[provider.id] && <ProviderTestResultBadge result={tests[provider.id]} className="ml-auto max-w-full justify-end" />}
              </div>
              {operator && menu === provider.id && (
                <div class="absolute right-2 top-10 z-10 w-[150px] rounded-lg border border-line2 bg-panel p-1 shadow-lg">
                  <MenuRow label="Edit provider" onClick={() => { setMenu(null); setEditor({ open: true, provider }); }} />
                  <MenuRow label="Test connection" onClick={() => void runProviderTest(provider)} />
                  <MenuRow label="Delete provider…" danger onClick={() => { setMenu(null); setConfirmDelete(provider); }} />
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {editor?.open && (
        <ProviderEditor
          provider={editor.provider}
          onClose={() => setEditor(null)}
          onSaved={() => { setEditor(null); void load(); }}
        />
      )}
      {confirmDelete && (
        <Dialog
          title="Delete provider?"
          confirmLabel="Delete provider"
          danger
          busy={busy}
          onCancel={() => setConfirmDelete(null)}
          onConfirm={() => void deleteProvider()}
        >
          This removes <b class="text-fg">{confirmDelete.id}</b> and its {(confirmDelete.models || []).length} model mappings.
        </Dialog>
      )}
    </>
  );
}

function ProviderKeys({
  provider,
  user,
  onBack,
  onCall,
  onCopyBaseUrl,
}: {
  provider: Provider;
  user: AdminUser;
  onBack: () => void;
  onCall: (alias: string) => void;
  onCopyBaseUrl: () => void;
}) {
  const { toast, setBanner } = useUi();
  const base = `/admin/api/providers/${encodeURIComponent(provider.id)}/keys`;
  const modelsBase = `/admin/api/providers/${encodeURIComponent(provider.id)}/models`;
  const keyPath = (key: ProviderKey) => `${base}/${encodeURIComponent(key.id)}`;
  const [keys, setKeys] = useState<ProviderKey[]>([]);
  const [models, setModels] = useState<ManagedModel[]>([]);
  const [loading, setLoading] = useState(true);
  const [dialog, setDialog] = useState<KeyDialogState>(null);
  const [modelDialog, setModelDialog] = useState<{ kind: "add" } | { kind: "edit"; model: ManagedModel } | null>(null);
  const [busy, setBusy] = useState(false);
  const [tests, setTests] = useState<Record<string, TestResult>>({});
  const [reveal, setReveal] = useState<{
    key: ProviderKey;
    to: string;
    otp: string;
    secret: string | null;
    error: string | null;
    busy: boolean;
  } | null>(null);

  const load = async () => {
    setLoading(true);
    try {
      const [keyBody, modelBody] = await Promise.all([api<unknown>(base), api<unknown>(modelsBase)]);
      setKeys(parseKeyList(keyBody));
      setModels(parseManagedModels(modelBody));
      setBanner(null, undefined, `keys:${provider.id}`);
    } catch (err) {
      setBanner(`Provider configuration unavailable: ${message(err)}`, () => void load(), `keys:${provider.id}`);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, [provider.id]);

  const runTest = async (key: ProviderKey) => {
    try {
      const result = await api<TestResult>(`${keyPath(key)}/test`, { method: "POST", body: {} });
      setTests((prev) => ({ ...prev, [key.id]: result }));
      setBanner(
        result.ok ? null : `Key test failed: ${key.name}: ${formatProviderTestResult(result)}`,
        result.ok ? undefined : () => void runTest(key),
        `key-test:${key.id}`,
      );
    } catch (err) {
      const result: TestResult = { ok: false, status: "error", error: message(err) };
      setTests((prev) => ({ ...prev, [key.id]: result }));
      setBanner(`Key test failed: ${key.name}: ${formatProviderTestResult(result)}`, () => void runTest(key), `key-test:${key.id}`);
    }
  };

  /** Only the key's owner may toggle it; no account reaches another's key. */
  const setKeyEnabled = async (key: ProviderKey, enabled: boolean) => {
    if (!canToggleKey(keyReach(user, key))) return;
    try {
      await api(keyPath(key), {
        method: "PUT",
        body: { enabled },
      });
      toast(`${enabled ? "Enabled" : "Disabled"} ${key.name}`);
      await load();
    } catch (err) {
      toast(`Update failed: ${message(err)}`, "bad");
    }
  };

  const saveModel = async (input: ManagedModelInput) => {
    try {
      await api(modelsBase, { method: "PUT", body: managedModelPayload(input) });
      toast(`Saved model ${input.alias.trim()}`);
      await load();
    } catch (err) {
      toast(`Model save failed: ${message(err)}`, "bad");
    }
  };

  /** Changing the key moves the model row; it never disappears between keys. */
  const moveModel = async (model: ManagedModel, keyID: string) => {
    if (keyID === model.key_id) return;
    await saveModel({
      keyId: keyID,
      fromKeyId: model.key_id,
      fromAlias: model.alias,
      alias: model.alias,
      upstreamModel: model.upstream_model,
      hidden: model.hidden,
      fallbacks: model.fallbacks,
      fallbackStatuses: model.fallback_statuses,
      allowShadow: model.allow_shadow,
      legacyPosition: model.legacy_position,
    });
  };

  const removeModel = async (model: ManagedModel) => {
    try {
      await api(modelsBase, { method: "DELETE", body: managedModelDeletePayload(model.key_id, model.alias) });
      toast(`Removed ${model.alias}`);
      await load();
    } catch (err) {
      toast(`Remove failed: ${message(err)}`, "bad");
    }
  };

  const requestReveal = async (key: ProviderKey) => {
    setReveal({ key, to: "", otp: "", secret: null, error: null, busy: true });
    try {
      const res = await api<{ to?: string }>(`${keyPath(key)}/reveal/request`, { method: "POST", body: {} });
      setReveal({ key, to: res.to || "your email", otp: "", secret: null, error: null, busy: false });
    } catch (err) {
      toast(`Reveal failed: ${message(err)}`, "bad");
      setReveal(null);
    }
  };

  const verifyReveal = async () => {
    if (!reveal || reveal.secret !== null) return;
    const otp = reveal.otp.trim();
    if (!otp) {
      setReveal({ ...reveal, error: "Enter the 6-digit verification code" });
      return;
    }
    setReveal({ ...reveal, error: null, busy: true });
    try {
      const res = await api<{ secret: string }>(`${keyPath(reveal.key)}/reveal`, { method: "POST", body: { otp } });
      setReveal({ ...reveal, secret: res.secret, error: null, busy: false });
    } catch (err) {
      setReveal({ ...reveal, error: message(err), busy: false });
    }
  };

  const deleteKey = async () => {
    if (dialog?.kind !== "delete") return;
    setBusy(true);
    try {
      await api(keyPath(dialog.key), { method: "DELETE" });
      toast(`Deleted key ${dialog.key.name}`);
      setDialog(null);
      await load();
    } catch (err) {
      toast(`Delete failed: ${message(err)}`, "bad");
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <PageHeader title={provider.name} sub={`Models and keys · ${provider.id}`}>
        <HealthPill />
        <button class="btn" onClick={onBack}>All providers</button>
      </PageHeader>
      {provider.base_url && (
        <div class="mb-3">
          <BaseUrlLine url={provider.base_url} onCopy={onCopyBaseUrl} />
        </div>
      )}

      <Card>
        <CardHead title="Models" sub={`${models.length} models · ${keys.length} keys`}>
          <button class="btn btn-primary btn-sm" disabled={keys.length === 0} onClick={() => setModelDialog({ kind: "add" })}>New model</button>
        </CardHead>
        {loading && models.length === 0 ? (
          <Empty title="Loading…" body="Reading provider models." />
        ) : models.length === 0 ? (
          <Empty
            title="No models"
            body={keys.length === 0 ? "Create a key first; each model is served by one of your keys." : "Add a model and choose the key that serves it."}
          />
        ) : (
          <table class="table">
            <thead>
              <tr>
                <th>Model</th>
                <th>Upstream</th>
                <th>Key</th>
                <th>Status</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {models.map((model) => (
                <tr key={`${model.key_id}:${model.alias}`}>
                  <td>
                    <div class="mono font-semibold">{model.alias}</div>
                    <div class="text-[11px] text-dim">{model.key_name}</div>
                  </td>
                  <td class="mono muted">{model.upstream_model || "—"}</td>
                  <td>
                    <select
                      class="input h-7"
                      value={model.key_id}
                      aria-label={`Key for ${model.alias}`}
                      onChange={(e) => void moveModel(model, (e.currentTarget as HTMLSelectElement).value)}
                    >
                      {keys
                        .filter((key) => (key.owner_id ?? null) === model.key_owner_id)
                        .map((key) => (
                          <option key={key.id} value={key.id}>{`${key.name} · ${keyCredentialLabel(key)}`}</option>
                        ))}
                    </select>
                  </td>
                  <td class="muted">{model.hidden ? "hidden" : "active"}</td>
                  <td class="whitespace-nowrap text-right">
                    <button class="btn btn-sm" onClick={() => setModelDialog({ kind: "edit", model })}>Edit</button>{" "}
                    <button class="btn btn-sm" onClick={() => onCall(model.alias)}>Call</button>{" "}
                    <button class="btn btn-sm btn-danger" onClick={() => void removeModel(model)}>Remove</button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Card>

      <Card>
        <CardHead title="Keys" sub={`${keys.length} credentials`}>
          <button class="btn btn-sm" onClick={() => setDialog({ kind: "create" })}>New key</button>
        </CardHead>
        {loading && keys.length === 0 ? (
          <Empty title="Loading…" body="Reading provider keys." />
        ) : keys.length === 0 ? (
          <Empty title="No keys" body="Add a key before assigning models to it." />
        ) : (
          <table class="table">
            <thead>
              <tr>
                <th>Key</th>
                <th>Auth</th>
                <th>Credential</th>
                <th>Status</th>
                <th>Created</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {keys.map((key) => {
                const reach = keyReach(user, key);
                const canToggle = canToggleKey(reach);
                return (
                  <tr key={key.id}>
                    <td>
                      <div class="font-semibold">{key.name}</div>
                      <div class="text-[11px] text-dim">
                        {keyOwnerLabel(user, key)} · <span class="mono">{key.id.slice(0, 8)}…</span>
                      </div>
                      {tests[key.id] && <ProviderTestResultBadge result={tests[key.id]} className="mt-1" />}
                    </td>
                    <td class="mono muted">{keyCredentialLabel(key)}</td>
                    <td>
                      <Switch
                        checked={key.enabled}
                        disabled={!canToggle}
                        onChange={(v) => void setKeyEnabled(key, v)}
                        label={`Enable ${key.name}`}
                      />
                    </td>
                    <td class="muted">{dateLabel(key.created_at)}</td>
                    <td class="whitespace-nowrap text-right">
                      {canEditKey(reach) && (
                        <button class="btn btn-sm" onClick={() => setDialog({ kind: "edit", key })}>Edit</button>
                      )}{" "}
                      {canEditKey(reach) && key.has_secret && (
                        <button class="btn btn-sm" onClick={() => void requestReveal(key)}>Show</button>
                      )}{" "}
                      {canTestKey(reach) && key.auth_scheme !== "none" && (
                        <button class="btn btn-sm" onClick={() => void runTest(key)}>Test</button>
                      )}{" "}
                      {canDeleteKey(reach) && (
                        <button class="btn btn-sm btn-danger" onClick={() => setDialog({ kind: "delete", key })}>Delete</button>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </Card>

      {dialog?.kind === "create" && (
        <KeyEditorDialog
          provider={provider}
          target={null}
          user={user}
          onClose={() => setDialog(null)}
          onSaved={() => { setDialog(null); toast("Key created"); void load(); }}
        />
      )}
      {reveal && (
        <Dialog
          title={`Show key · ${reveal.key.name}`}
          confirmLabel={reveal.secret !== null ? "Copy" : "Verify"}
          busy={reveal.busy}
          onCancel={() => setReveal(null)}
          onConfirm={() => {
            if (reveal.secret !== null) {
              void navigator.clipboard.writeText(reveal.secret).then(
                () => toast("Copied"),
                () => toast("Copy failed", "bad"),
              );
            } else {
              void verifyReveal();
            }
          }}
        >
          {reveal.secret !== null ? (
            <div class="space-y-2">
              <div class="text-xs text-dim">Decrypted credential for <b class="text-fg">{reveal.key.name}</b>:</div>
              <pre class="mono overflow-x-auto rounded-lg border border-line bg-panel2 px-3 py-2 text-xs select-all">{reveal.secret}</pre>
            </div>
          ) : (
            <div class="space-y-2">
              <div class="text-xs text-dim">
                {reveal.to ? <>Enter the 6-digit OTP sent to <b class="text-fg">{reveal.to}</b>.</> : "Sending verification code…"}
              </div>
              <input
                class="input mono w-full"
                type="text"
                inputMode="numeric"
                maxLength={6}
                placeholder="123456"
                value={reveal.otp}
                disabled={reveal.busy}
                onInput={(e) => setReveal({ ...reveal, otp: (e.target as HTMLInputElement).value })}
              />
              {reveal.error && <div class="text-xs text-bad">{reveal.error}</div>}
            </div>
          )}
        </Dialog>
      )}
      {dialog?.kind === "edit" && (
        <KeyEditorDialog
          provider={provider}
          target={dialog.key}
          user={user}
          onClose={() => setDialog(null)}
          onSaved={() => { setDialog(null); toast("Key updated"); void load(); }}
        />
      )}
      {dialog?.kind === "delete" && (
        <Dialog
          title={`Delete key “${dialog.key.name}”?`}
          confirmLabel="Delete key"
          danger
          busy={busy}
          onCancel={() => setDialog(null)}
          onConfirm={() => void deleteKey()}
        >
          This removes the key and its model assignments. Requests routed through it will start failing.
        </Dialog>
      )}
      {modelDialog && (
        <ModelEditorDialog
          target={modelDialog.kind === "edit" ? modelDialog.model : null}
          keys={keys}
          onClose={() => setModelDialog(null)}
          onSave={(input) => { setModelDialog(null); void saveModel(input); }}
        />
      )}
    </>
  );
}

function KeyEditorDialog({
  provider,
  target,
  user,
  onClose,
  onSaved,
}: {
  provider: Provider;
  target: ProviderKey | null;
  user: AdminUser;
  onClose: () => void;
  onSaved: () => void;
}) {
  const canShare = target === null && isSuperuserLevelRole(user.role);
  const [name, setName] = useState(target?.name ?? "");
  const [enabled, setEnabled] = useState(target?.enabled ?? true);
  const [authKey, setAuthKey] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [shared, setShared] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const base = `/admin/api/providers/${encodeURIComponent(provider.id)}/keys`;

  const trimmedAuth = authKey.trim();
  const trimmedAPI = apiKey.trim();
  // Auth key -> bearer; API key -> x-api-key header. One credential per key.
  // Sharing only changes ownership: a shared key still needs its own credential
  // to reach the provider.
  const effectiveScheme = trimmedAuth ? "bearer" : trimmedAPI ? "header" : target?.auth_scheme ?? "bearer";
  // Both credentials travel in one encrypted secret; the server sends auth_key
  // as Authorization: Bearer and api_key to the header named here.
  const secretValue = trimmedAuth && trimmedAPI
    ? JSON.stringify({ auth_key: trimmedAuth, api_key: trimmedAPI, api_key_header: "x-api-key" })
    : trimmedAuth || trimmedAPI || undefined;

  const submit = async () => {
    setError(null);
    if (!target && !trimmedAuth && !trimmedAPI) {
      setError("Fill at least one of Auth key or API key");
      return;
    }
    setBusy(true);
    try {
      const input = {
        name,
        enabled,
        authScheme: effectiveScheme,
        // A paired api_key names its own header inside the secret, so the key
        // column stays reserved for header-scheme keys.
        authHeaderName: trimmedAPI && !trimmedAuth ? "x-api-key" : target?.auth_scheme === "header" ? target.auth_header_name : undefined,
        secret: secretValue,
      };
      if (target) {
        await api(`${base}/${encodeURIComponent(target.id)}`, {
          method: "PUT",
          body: keyUpdatePayload(input),
        });
      } else {
        await api(base, { method: "POST", body: keyCreatePayload(input, { shared }) });
      }
      onSaved();
    } catch (err) {
      setError(message(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      title={target ? `Edit key · ${target.name}` : "New key"}
      confirmLabel={target ? "Save" : "Create key"}
      onConfirm={() => void submit()}
      onCancel={onClose}
      busy={busy}
    >
      <div class="space-y-3">
        <label class="block text-xs font-semibold">
          Name
          <input class="input mt-1" value={name} disabled={busy} autoFocus
            onInput={(e) => setName((e.currentTarget as HTMLInputElement).value)} />
        </label>
        <label class="flex items-center gap-2 text-xs font-semibold">
          <Switch checked={enabled} onChange={setEnabled} label="Key enabled" />
          Enabled
        </label>
        {canShare && (
          <label class="flex items-center gap-2 text-xs font-semibold">
            <input type="checkbox" checked={shared} disabled={busy} onChange={(e) => setShared(e.currentTarget.checked)} />
            <span>
              Shared key (no owner)
              <span class="mt-0.5 block text-[11px] font-normal text-dim">Shared keys serve every account, but still need a credential to reach the provider.</span>
            </span>
          </label>
        )}
        <label class="block text-xs font-semibold">
          Auth key
          <input class="input mt-1" type="password" autoComplete="off" value={authKey} disabled={busy}
            placeholder={target?.has_secret ? "leave blank to keep the stored key" : "sent as Authorization: Bearer"}
            onInput={(e) => setAuthKey((e.currentTarget as HTMLInputElement).value)} />
        </label>
        <label class="block text-xs font-semibold">
          API key
          <input class="input mt-1" type="password" autoComplete="off" value={apiKey} disabled={busy}
            placeholder="sent as x-api-key"
            onInput={(e) => setApiKey((e.currentTarget as HTMLInputElement).value)} />
        </label>
        <span class="block text-[11px] font-normal text-dim">
          Fill either or both. Sent as Authorization: Bearer (auth key) and x-api-key (api key). Editing with both blank keeps the stored credential. Write-only: only the last four characters are shown later.
        </span>
        {error && <div role="alert" class="rounded-lg border border-bad bg-bad-soft px-3 py-2 text-xs text-bad">{error}</div>}
      </div>
    </Dialog>
  );
}

/** One model row: its name, upstream target, and the key that serves it. */
function ModelEditorDialog({
  target,
  keys,
  onClose,
  onSave,
}: {
  target: ManagedModel | null;
  keys: ProviderKey[];
  onClose: () => void;
  onSave: (input: ManagedModelInput) => void;
}) {
  const options = target
    ? keys.filter((key) => (key.owner_id ?? null) === target.key_owner_id)
    : keys;
  const [alias, setAlias] = useState(target?.alias ?? "");
  const [upstream, setUpstream] = useState(target?.upstream_model ?? "");
  const [hidden, setHidden] = useState(target?.hidden ?? false);
  const [keyID, setKeyID] = useState(target?.key_id ?? options[0]?.id ?? "");
  const [error, setError] = useState<string | null>(null);

  const submit = () => {
    const model = alias.trim();
    if (!model) {
      setError("Model is required");
      return;
    }
    if (!keyID) {
      setError("Choose a key");
      return;
    }
    onSave({
      keyId: keyID,
      fromKeyId: target?.key_id,
      fromAlias: target?.alias,
      alias: model,
      upstreamModel: buildUpstreamModel(model, upstream),
      hidden,
      fallbacks: target?.fallbacks ?? [],
      fallbackStatuses: target?.fallback_statuses ?? [],
      allowShadow: target?.allow_shadow ?? false,
      legacyPosition: target?.legacy_position ?? 0,
    });
  };

  return (
    <Dialog
      title={target ? `Edit model · ${target.alias}` : "New model"}
      confirmLabel={target ? "Save" : "Add model"}
      onConfirm={submit}
      onCancel={onClose}
    >
      <div class="space-y-3">
        <label class="block text-xs font-semibold">
          Model
          <input class="input mono mt-1" value={alias} autoFocus
            placeholder="vendor/model"
            onInput={(e) => setAlias((e.currentTarget as HTMLInputElement).value)} />
        </label>
        <label class="block text-xs font-semibold">
          Upstream model
          <input class="input mono mt-1" value={upstream}
            placeholder={alias.trim().endsWith("/*") ? "(suffix)" : "defaults to the model name"}
            onInput={(e) => setUpstream((e.currentTarget as HTMLInputElement).value)} />
        </label>
        <label class="block text-xs font-semibold">
          Key
          <select class="input mt-1" value={keyID} onChange={(e) => setKeyID((e.currentTarget as HTMLSelectElement).value)}>
            {options.map((key) => (
              <option key={key.id} value={key.id}>{`${key.name} · ${keyCredentialLabel(key)}`}</option>
            ))}
          </select>
        </label>
        <label class="flex items-center gap-2 text-xs font-semibold">
          <Switch checked={hidden} onChange={setHidden} label="Hide model" />
          Hidden
        </label>
        {error && <div role="alert" class="rounded-lg border border-bad bg-bad-soft px-3 py-2 text-xs text-bad">{error}</div>}
      </div>
    </Dialog>
  );
}

function ModelCallView({ model, onBack }: { model: string; onBack: () => void }) {
  return (
    <>
      <PageHeader title={`Call ${model}`} sub="Sample code and agent setup for this model">
        <button class="btn" onClick={onBack}>Back</button>
      </PageHeader>
      <Card>
        <CardHead title="Sample code" sub="Switch the protocol, then copy any block." />
        <div class="px-[15px] py-3.5">
          <ModelApiGuide model={model} />
        </div>
      </Card>
    </>
  );
}

function MenuRow({ label, onClick, danger }: { label: string; onClick: () => void; danger?: boolean }) {
  return (
    <button class={`block w-full rounded-md px-2.5 py-1.5 text-left text-xs ${danger ? "text-bad" : "text-fg"} hover:bg-panel2`} onClick={onClick}>
      {label}
    </button>
  );
}
