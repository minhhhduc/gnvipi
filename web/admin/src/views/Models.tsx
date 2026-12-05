import { useEffect, useState } from "preact/hooks";
import { api } from "../lib/api";
import { isSuperuserLevelRole, type AdminUser } from "../lib/auth";
import type { ModelInfo, ModelsResponse, NvidiaRescanResult, Provider, ProviderKey, TestResult } from "../lib/types";
import { message } from "../lib/admin";
import {
  canManageProviders,
  copyBaseUrl,
  keyCreatePayload,
  keyCredentialLabel,
  keyOwnerLabel,
  canToggleKey,
  keyReach,
  keyUpdatePayload,
  createModelPayload,
  deleteModelPayload,
  managedModelDeletePayload,
  parseKeyList,
  parseManagedModels,
  updateModelPayload,
  type CreateModelInput,
  type ManagedModel,
  type ModelFields,
} from "../lib/keys";
import {
  BaseUrlLine,
  Card,
  CardHead,
  Dialog,
  Empty,
  IconDots,
  IconEye,
  IconPencil,
  IconPlay,
  IconTrash,
  PageHeader,
  Switch,
  useUi,
} from "../components/ui";
import { useGateway } from "../lib/context";
import { ModelApiGuide } from "../components/ApiGuide";
import { formatProviderTestResult, ProviderEditor, ProviderTestResultBadge } from "../components/ProviderEditor";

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
        {nvidiaModels.length > 0 && !nvidiaModels.some((model) => model.routable) && (
          <div class="mb-3 rounded-lg border border-line bg-panel2 px-3 py-2 text-xs text-dim" role="status">
            The catalog lists these models, but no provider key serves them yet — add a provider on{" "}
            <button type="button" class="text-accent underline-offset-2 hover:underline" onClick={() => setNvidiaOpen(false)}>
              All providers
            </button>{" "}
            to make them callable.
          </div>
        )}
        <Card>
          <CardHead
            title="Models"
            sub={`${nvidiaModels.length} in catalog · ${nvidiaModels.filter((model) => model.routable).length} callable`}
          />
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
                      <button type="button" class="mono text-left text-[0.75rem] hover:text-accent" aria-label={`Call ${model.id}`} onClick={() => setCallModel(model.id)}>
                        {model.id}
                      </button>
                    </td>
                    <td class="muted">{model.publisher || "—"}</td>
                    <td class="muted">
                      {model.hidden ? "hidden" : model.routable ? "available" : "catalog only"}
                    </td>
                    <td class="whitespace-nowrap text-right">
                      <button
                        class="btn btn-sm"
                        disabled={!model.routable}
                        title={model.routable ? undefined : "No provider serves this model yet"}
                        onClick={() => setCallModel(model.id)}
                      >
                        Call
                      </button>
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
              <b class="text-[0.8125rem]">NVIDIA Playground</b>
              <span class="chip">captcha</span>
            </div>
            <div class="mt-1.5 text-[0.6875rem] text-dim">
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
                <b class="text-[0.8125rem]">{provider.name}</b>
                <span class="chip">{provider.protocol}</span>
                {operator && (
                  <button
                    class="menu ml-auto grid size-[1.625rem] place-items-center rounded-[0.4375rem] border border-line bg-panel text-dim"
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
                <span class="text-[0.6875rem] text-dim">{(provider.models || []).length} models</span>
                {operator && <Switch checked={!!provider.enabled} onChange={(v) => void toggleProvider(provider, v)} label={`Enable ${provider.id}`} />}
                {tests[provider.id] && <ProviderTestResultBadge result={tests[provider.id]} className="ml-auto max-w-full justify-end" />}
              </div>
              {operator && menu === provider.id && (
                <div class="absolute right-2 top-10 z-10 w-max min-w-[10em] max-w-[16em] rounded-lg border border-line2 bg-panel p-1 shadow-lg">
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

interface ModelGroup {
  alias: string;
  upstreamModel: string;
  hidden: boolean;
  keyOwnerID: string | null;
  rows: ManagedModel[];
}

function groupModels(models: ManagedModel[]): ModelGroup[] {
  const groups = new Map<string, ModelGroup>();
  for (const row of models) {
    const key = `${row.key_owner_id ?? ""}|${row.alias}`;
    const group = groups.get(key);
    if (group) {
      group.rows.push(row);
    } else {
      groups.set(key, {
        alias: row.alias,
        upstreamModel: row.upstream_model,
        hidden: row.hidden,
        keyOwnerID: row.key_owner_id,
        rows: [row],
      });
    }
  }
  return [...groups.values()];
}

function matchesKeyRow(row: ManagedModel, keys: ProviderKey[], query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const key = keys.find((item) => item.id === row.key_id);
  return [row.alias, row.key_name, row.upstream_model, key?.name, key?.secret_last4, key?.owner_id ? "you" : "shared"]
    .some((value) => (value ?? "").toLowerCase().includes(q));
}

function matchesModelGroup(group: ModelGroup, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  return [group.alias, group.upstreamModel, ...group.rows.map((row) => row.key_name)]
    .some((value) => (value ?? "").toLowerCase().includes(q));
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
  const [keyDialog, setKeyDialog] = useState<ProviderKey | null>(null);
  const [modelDialog, setModelDialog] = useState<{ kind: "add" } | { kind: "edit"; group: ModelGroup } | null>(null);
  const [addKeyGroup, setAddKeyGroup] = useState<ModelGroup | null>(null);
  const [deleteGroup, setDeleteGroup] = useState<ModelGroup | null>(null);
  const [busy, setBusy] = useState(false);
  const [tests, setTests] = useState<Record<string, TestResult>>({});
  const [modelFilter, setModelFilter] = useState("");
  const [keyFilters, setKeyFilters] = useState<Record<string, string>>({});
  const [openKeys, setOpenKeys] = useState<Record<string, boolean>>({});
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

  const groups = groupModels(models);
  const visibleGroups = groups.filter((group) => matchesModelGroup(group, modelFilter));
  const keyFor = (row: ManagedModel) => keys.find((key) => key.id === row.key_id) ?? null;

  const createModel = async (input: CreateModelInput) => {
    try {
      await api(modelsBase, { method: "POST", body: createModelPayload(input) });
      toast(`Added model ${input.alias.trim()}`);
      await load();
    } catch (err) {
      toast(`Model create failed: ${message(err)}`, "bad");
    }
  };

  const updateModel = async (group: ModelGroup, input: ModelFields) => {
    try {
      await api(modelsBase, {
        method: "PUT",
        body: updateModelPayload({ ...input, fromAlias: group.alias, keyOwnerID: group.keyOwnerID }),
      });
      toast(`Saved ${input.alias.trim()}`);
      await load();
    } catch (err) {
      toast(`Model save failed: ${message(err)}`, "bad");
    }
  };

  const addKey = async (group: ModelGroup, input: CreateModelInput) => {
    try {
      await api(modelsBase, {
        method: "POST",
        body: createModelPayload({
          ...input,
          alias: group.alias,
          upstreamModel: group.upstreamModel,
          hidden: group.hidden,
          shared: group.keyOwnerID === null,
        }),
      });
      toast(`Added key to ${group.alias}`);
      await load();
    } catch (err) {
      toast(`Key add failed: ${message(err)}`, "bad");
    }
  };

  const removeKey = async (row: ManagedModel) => {
    try {
      await api(modelsBase, { method: "DELETE", body: managedModelDeletePayload(row.key_id, row.alias) });
      toast(`Removed key from ${row.alias}`);
      await load();
    } catch (err) {
      toast(`Remove key failed: ${message(err)}`, "bad");
    }
  };

  const removeModel = async () => {
    if (!deleteGroup) return;
    setBusy(true);
    try {
      await api(modelsBase, { method: "DELETE", body: deleteModelPayload(deleteGroup.alias, deleteGroup.keyOwnerID) });
      toast(`Removed model ${deleteGroup.alias}`);
      setDeleteGroup(null);
      await load();
    } catch (err) {
      toast(`Remove model failed: ${message(err)}`, "bad");
    } finally {
      setBusy(false);
    }
  };

  const setKeyEnabled = async (key: ProviderKey, enabled: boolean) => {
    if (!canToggleKey(keyReach(user, key))) return;
    try {
      await api(keyPath(key), { method: "PUT", body: { enabled } });
      toast(`${enabled ? "Enabled" : "Disabled"} ${key.name}`);
      await load();
    } catch (err) {
      toast(`Update failed: ${message(err)}`, "bad");
    }
  };

  const setKeyShared = async (key: ProviderKey, shared: boolean) => {
    try {
      await api(`${keyPath(key)}/owner`, { method: "PUT", body: { shared } });
      toast(`${shared ? "Shared" : "Unshared"} ${key.name}`);
      await load();
    } catch (err) {
      toast(`Share failed: ${message(err)}`, "bad");
    }
  };

  const setModelHidden = async (group: ModelGroup, hidden: boolean) => {
    const first = group.rows[0];
    try {
      await api(modelsBase, {
        method: "PUT",
        body: updateModelPayload({
          alias: group.alias,
          fromAlias: group.alias,
          keyOwnerID: group.keyOwnerID,
          upstreamModel: group.upstreamModel,
          hidden,
          fallbacks: first.fallbacks,
          fallbackStatuses: first.fallback_statuses,
          allowShadow: first.allow_shadow,
          legacyPosition: first.legacy_position,
        }),
      });
      toast(`${hidden ? "Hid" : "Showed"} ${group.alias}`);
      await load();
    } catch (err) {
      toast(`Visibility change failed: ${message(err)}`, "bad");
    }
  };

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

  return (
    <>
      <PageHeader title={provider.name} sub={provider.id}>

        <button class="btn" onClick={onBack}>All providers</button>
      </PageHeader>
      {provider.base_url && (
        <div class="mb-3">
          <BaseUrlLine url={provider.base_url} onCopy={onCopyBaseUrl} />
        </div>
      )}

      <Card>
        <CardHead title="Models" sub={`${groups.length} models · ${models.length} keys`}>
          <button class="btn btn-primary btn-sm" onClick={() => setModelDialog({ kind: "add" })}>New model</button>
        </CardHead>
        <div class="border-b border-line px-[0.9375rem] py-2">
          <input
            class="input h-8 w-full sm:max-w-[20em]"
            placeholder="Filter"
            aria-label="Filter models or keys"
            value={modelFilter}
            onInput={(e) => setModelFilter((e.currentTarget as HTMLInputElement).value)}
          />
        </div>
        {loading && groups.length === 0 ? (
          <Empty title="Loading…" body="Reading provider models." />
        ) : visibleGroups.length === 0 ? (
          <Empty
            title={groups.length === 0 ? "No models" : "No matches"}
            body={groups.length === 0 ? "Add a model to start." : "Clear the filter."}
          />
        ) : (
          <div class="divide-y divide-line">
            {visibleGroups.map((group) => {
              const groupKey = `${group.keyOwnerID ?? ""}|${group.alias}`;
              const filter = keyFilters[groupKey] ?? "";
              const rows = group.rows.filter((row) => matchesKeyRow(row, keys, filter));
              const open = openKeys[groupKey] ?? group.rows.length <= 3;
              return (
                <div class="px-[0.9375rem] py-3" key={groupKey}>
                  <div class="flex flex-wrap items-center gap-2">
                    <div class="min-w-0 flex-1">
                      <div class="mono truncate text-[0.8125rem] font-semibold" title={group.alias}>{group.alias}</div>
                      <div class="text-[0.6875rem] text-dim">
                        {group.upstreamModel || "—"} · {group.rows.length} {group.rows.length === 1 ? "key" : "keys"}
                        {group.keyOwnerID === null ? " · shared" : ""}
                      </div>
                    </div>
                    <Switch checked={group.hidden} onChange={(v) => void setModelHidden(group, v)} label={`Hide ${group.alias}`} />
                    <button class="btn btn-sm" onClick={() => setOpenKeys((prev) => ({ ...prev, [groupKey]: !open }))}>
                      {open ? "Hide keys" : `Keys (${group.rows.length})`}
                    </button>
                    <button class="btn btn-sm" title="Edit model" aria-label={`Edit model ${group.alias}`} onClick={() => setModelDialog({ kind: "edit", group })}><IconPencil /></button>
                    <button class="btn btn-sm" title="Call model" aria-label={`Call ${group.alias}`} onClick={() => onCall(group.alias)}><IconPlay /></button>
                    <button class="btn btn-sm btn-danger" title="Remove model" aria-label={`Remove model ${group.alias}`} onClick={() => setDeleteGroup(group)}><IconTrash /></button>
                  </div>
                  {open && (
                    <div class="mt-2 rounded-lg border border-line">
                      {group.rows.length > 5 && (
                        <div class="border-b border-line p-2">
                          <input
                            class="input h-7 w-full"
                            placeholder={`Filter ${group.rows.length} keys`}
                            aria-label={`Filter keys for ${group.alias}`}
                            value={filter}
                            onInput={(e) => setKeyFilters((prev) => ({ ...prev, [groupKey]: (e.currentTarget as HTMLInputElement).value }))}
                          />
                        </div>
                      )}
                      <div class="scroll-area max-h-[12em] divide-y divide-line overflow-y-auto">
                        {rows.map((row) => {
                          const key = keyFor(row);
                          const reach = key ? keyReach(user, key) : "none";
                          return (
                            <div class="flex flex-wrap items-center gap-2 px-2.5 py-1.5" key={row.key_id}>
                              <span class="mono max-w-[18em] truncate text-[0.75rem]" title={key?.name ?? row.key_name}>{key?.name ?? row.key_name}</span>
                              <span class="text-[0.6875rem] text-dim">
                                {key ? keyCredentialLabel(key) : "No key"}
                                {key && !key.enabled ? " · disabled" : ""}
                                {key ? ` · ${keyOwnerLabel(user, key)}` : ""}
                              </span>
                              {key && tests[key.id] && <ProviderTestResultBadge result={tests[key.id]} />}
                              {key && (
                                <Switch
                                  checked={key.enabled}
                                  disabled={reach !== "full"}
                                  onChange={(v) => void setKeyEnabled(key, v)}
                                  label={`Enable ${key.name}`}
                                />
                              )}
                              {key && isSuperuserLevelRole(user.role) && (
                                <Switch
                                  checked={key.owner_id === null}
                                  onChange={(v) => void setKeyShared(key, v)}
                                  label={`Share ${key.name}`}
                                />
                              )}
                              <span class="ml-auto flex flex-wrap justify-end gap-1.5">
                                {key && reach === "full" && (
                                  <button class="btn btn-sm" title="Edit key" aria-label={`Edit key ${key.name}`} onClick={() => setKeyDialog(key)}><IconPencil /></button>
                                )}
                                {key && reach === "full" && key.has_secret && (
                                  <button class="btn btn-sm" title="Show key" aria-label={`Show key ${key.name}`} onClick={() => void requestReveal(key)}><IconEye /></button>
                                )}
                                {key && reach === "full" && key.auth_scheme !== "none" && (
                                  <button class="btn btn-sm" title="Test key" aria-label={`Test key ${key.name}`} onClick={() => void runTest(key)}><IconPlay /></button>
                                )}
                                <button class="btn btn-sm btn-danger" title="Remove key" aria-label={`Remove key ${key?.name ?? row.key_name}`} onClick={() => void removeKey(row)}><IconTrash /></button>
                              </span>
                            </div>
                          );
                        })}
                        {rows.length === 0 && <div class="p-2 text-[0.6875rem] text-dim">No keys match.</div>}
                      </div>
                      <div class="border-t border-line p-2">
                        <button class="btn btn-sm" onClick={() => setAddKeyGroup(group)}>Add key</button>
                      </div>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </Card>

      {modelDialog?.kind === "add" && (
        <ModelEditorDialog
          target={null}
          user={user}
          onClose={() => setModelDialog(null)}
          onCreate={(input) => { setModelDialog(null); void createModel(input); }}
          onEdit={() => undefined}
        />
      )}
      {modelDialog?.kind === "edit" && (
        <ModelEditorDialog
          target={modelDialog.group}
          user={user}
          onClose={() => setModelDialog(null)}
          onCreate={() => undefined}
          onEdit={(input) => { setModelDialog(null); void updateModel(modelDialog.group, input); }}
        />
      )}
      {addKeyGroup && (
        <ModelKeyDialog
          model={addKeyGroup}
          onClose={() => setAddKeyGroup(null)}
          onSave={(input) => { const group = addKeyGroup; setAddKeyGroup(null); void addKey(group, input); }}
        />
      )}
      {deleteGroup && (
        <Dialog
          title={`Remove model “${deleteGroup.alias}”?`}
          confirmLabel="Remove model"
          danger
          busy={busy}
          onCancel={() => setDeleteGroup(null)}
          onConfirm={() => void removeModel()}
        >
          This removes the model and its {deleteGroup.rows.length} {deleteGroup.rows.length === 1 ? "key" : "keys"} from this provider.
        </Dialog>
      )}
      {keyDialog && (
        <KeyEditorDialog
          provider={provider}
          target={keyDialog}
          user={user}
          onClose={() => setKeyDialog(null)}
          onSaved={() => { setKeyDialog(null); toast("Key updated"); void load(); }}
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
              <span class="mt-0.5 block text-[0.6875rem] font-normal text-dim">Shared keys serve every account, but still need a credential to reach the provider.</span>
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
        <span class="block text-[0.6875rem] font-normal text-dim">
          Fill either or both. Sent as Authorization: Bearer (auth key) and x-api-key (api key). Editing with both blank keeps the stored credential. Write-only: only the last four characters are shown later.
        </span>
        {error && <div role="alert" class="rounded-lg border border-bad bg-bad-soft px-3 py-2 text-xs text-bad">{error}</div>}
      </div>
    </Dialog>
  );
}

/** One model under a provider: its name, upstream target, and its key list. */
function ModelEditorDialog({
  target,
  user,
  onClose,
  onCreate,
  onEdit,
}: {
  target: ModelGroup | null;
  user: AdminUser;
  onClose: () => void;
  onCreate: (input: CreateModelInput) => void;
  onEdit: (input: ModelFields) => void;
}) {
  const [alias, setAlias] = useState(target?.alias ?? "");
  const [upstream, setUpstream] = useState(target?.upstreamModel ?? "");
  const [hidden, setHidden] = useState(target?.hidden ?? false);
  const [keyName, setKeyName] = useState("");
  const [authKey, setAuthKey] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [shared, setShared] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const canShare = target === null && isSuperuserLevelRole(user.role);

  const submit = () => {
    const model = alias.trim();
    if (!model) {
      setError("Model is required");
      return;
    }
    if (target) {
      onEdit({
        alias: model,
        upstreamModel: upstream,
        hidden,
        fallbacks: target.rows[0].fallbacks,
        fallbackStatuses: target.rows[0].fallback_statuses,
        allowShadow: target.rows[0].allow_shadow,
        legacyPosition: target.rows[0].legacy_position,
      });
      return;
    }
    onCreate({ alias: model, upstreamModel: upstream, hidden, keyName, authKey, apiKey, shared });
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
        <label class="flex items-center gap-2 text-xs font-semibold">
          <Switch checked={hidden} onChange={setHidden} label="Hide model" />
          Hidden
        </label>
        {!target && (
          <>
            <label class="block text-xs font-semibold">
              Key name
              <input class="input mt-1" value={keyName}
                placeholder="defaults to the model name"
                onInput={(e) => setKeyName((e.currentTarget as HTMLInputElement).value)} />
            </label>
            <label class="block text-xs font-semibold">
              Auth key
              <input class="input mt-1" type="password" autoComplete="off" value={authKey}
                placeholder="sent as Authorization: Bearer"
                onInput={(e) => setAuthKey((e.currentTarget as HTMLInputElement).value)} />
            </label>
            <label class="block text-xs font-semibold">
              API key
              <input class="input mt-1" type="password" autoComplete="off" value={apiKey}
                placeholder="sent as x-api-key"
                onInput={(e) => setApiKey((e.currentTarget as HTMLInputElement).value)} />
            </label>
            <span class="block text-[0.6875rem] font-normal text-dim">
              The first key is created with the model. Add more keys from the model row. Leave both blank for a provider that needs no credential.
            </span>
            {canShare && (
              <label class="flex items-center gap-2 text-xs font-semibold">
                <input type="checkbox" checked={shared} onChange={(e) => setShared(e.currentTarget.checked)} />
                <span>
                  Shared model (no owner)
                  <span class="mt-0.5 block text-[0.6875rem] font-normal text-dim">The model and its keys serve every account.</span>
                </span>
              </label>
            )}
          </>
        )}
        {error && <div role="alert" class="rounded-lg border border-bad bg-bad-soft px-3 py-2 text-xs text-bad">{error}</div>}
      </div>
    </Dialog>
  );
}

/** Adds one key to an existing model. */
function ModelKeyDialog({
  model,
  onClose,
  onSave,
}: {
  model: ModelGroup;
  onClose: () => void;
  onSave: (input: CreateModelInput) => void;
}) {
  const [keyName, setKeyName] = useState("");
  const [authKey, setAuthKey] = useState("");
  const [apiKey, setApiKey] = useState("");

  return (
    <Dialog
      title={`Add key · ${model.alias}`}
      confirmLabel="Add key"
      onConfirm={() => onSave({ alias: model.alias, upstreamModel: model.upstreamModel, keyName, authKey, apiKey })}
      onCancel={onClose}
    >
      <div class="space-y-3">
        <label class="block text-xs font-semibold">
          Key name
          <input class="input mt-1" value={keyName} autoFocus
            placeholder="defaults to the model name"
            onInput={(e) => setKeyName((e.currentTarget as HTMLInputElement).value)} />
        </label>
        <label class="block text-xs font-semibold">
          Auth key
          <input class="input mt-1" type="password" autoComplete="off" value={authKey}
            placeholder="sent as Authorization: Bearer"
            onInput={(e) => setAuthKey((e.currentTarget as HTMLInputElement).value)} />
        </label>
        <label class="block text-xs font-semibold">
          API key
          <input class="input mt-1" type="password" autoComplete="off" value={apiKey}
            placeholder="sent as x-api-key"
            onInput={(e) => setApiKey((e.currentTarget as HTMLInputElement).value)} />
        </label>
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
        <div class="px-[0.9375rem] py-3.5">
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
