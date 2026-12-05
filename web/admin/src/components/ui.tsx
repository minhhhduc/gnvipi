import { createContext } from "preact";
import { useContext, useEffect } from "preact/hooks";
import type { ComponentChildren } from "preact";

export interface UiApi {
  toast: (message: string, kind?: "ok" | "bad") => void;
  setBanner: (message: string | null, retry?: () => void, owner?: string) => void;
}

export const UiContext = createContext<UiApi>({
  toast: () => {},
  setBanner: () => {},
});

export function useUi(): UiApi {
  return useContext(UiContext);
}

export const ThemeContext = createContext<{ theme: "light" | "dark"; toggle: () => void }>({
  theme: "light",
  toggle: () => {},
});

export function IconChevronUp() {
  return (
    <svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
      <path d="M4 10l4-4 4 4" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

export function IconChevronDown() {
  return (
    <svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
      <path d="M4 6l4 4 4-4" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

export function IconX() {
  return (
    <svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
      <path d="M4 4l8 8M12 4l-8 8" stroke-linecap="round" />
    </svg>
  );
}

export function IconPlus() {
  return (
    <svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
      <path d="M8 3v10M3 8h10" stroke-linecap="round" />
    </svg>
  );
}

export function IconDots() {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" fill="currentColor" aria-hidden="true">
      <circle cx="3" cy="8" r="1.4" />
      <circle cx="8" cy="8" r="1.4" />
      <circle cx="13" cy="8" r="1.4" />
    </svg>
  );
}

export function IconWarn() {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
      <path d="M8 2l6 11H2z" stroke-linejoin="round" />
      <path d="M8 6v3.2M8 11.4v.2" stroke-linecap="round" />
    </svg>
  );
}


export function IconPencil() {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
      <path d="M3 11.5V13h1.5L12 5.5 10.5 4 3 11.5z" stroke-linejoin="round" />
      <path d="M9.5 5L11 6.5" stroke-linecap="round" />
    </svg>
  );
}

export function IconPlay() {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" fill="currentColor" aria-hidden="true">
      <path d="M5 3.5v9l7-4.5z" />
    </svg>
  );
}

export function IconTrash() {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
      <path d="M3 4.5h10M6.5 4.5V3h3v1.5M5 4.5l.6 8h4.8l.6-8" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

export function IconEye() {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
      <path d="M1.5 8S4 4 8 4s6.5 4 6.5 4-2.5 4-6.5 4-6.5-4-6.5-4z" stroke-linejoin="round" />
      <circle cx="8" cy="8" r="1.6" />
    </svg>
  );
}

export function Switch({
  checked,
  onChange,
  label,
  disabled,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  label: string;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      class="switch"
      disabled={disabled}
      onClick={() => onChange(!checked)}
    />
  );
}

export function PageHeader({
  title,
  sub,
  children,
}: {
  title: string;
  sub: string;
  children?: ComponentChildren;
}) {
  const { theme, toggle } = useContext(ThemeContext);
  return (
    <div class="mb-4 flex flex-wrap items-start gap-x-4 gap-y-2">
      <div class="min-w-[11rem] flex-1">
        <h1 class="text-[1.25rem] font-bold leading-tight tracking-[-0.03em] sm:truncate sm:text-[1.4375rem]">{title}</h1>
        <div class="mt-0.5 text-[0.8125rem] text-dim">{sub}</div>
      </div>
      <div class="flex flex-wrap items-center gap-2.5 md:ml-auto md:justify-end">
        {children}
        <span class="flex items-center gap-1.5 text-xs text-dim">
          {theme === "dark" ? "Dark" : "Light"}
          <button
            type="button"
            class="switch"
            role="switch"
            aria-checked={theme === "dark"}
            aria-label="Toggle dark theme"
            title="Toggle dark theme"
            onClick={toggle}
          />
        </span>
      </div>
    </div>
  );
}

export function Card({ children, class: cls = "" }: { children: ComponentChildren; class?: string }) {
  return <div class={`card ${cls}`}>{children}</div>;
}

export function CardHead({ title, sub, children }: { title: string; sub?: string; children?: ComponentChildren }) {
  return (
    <div class="flex flex-wrap items-center gap-2.5 border-b border-line px-[0.9375rem] py-[0.8125rem]">
      <h2 class="text-sm font-semibold tracking-[-0.01em]">{title}</h2>
      {sub && <span class="text-xs text-dim">{sub}</span>}
      {children && <div class="flex flex-wrap items-center gap-2 sm:ml-auto">{children}</div>}
    </div>
  );
}

/** A long base URL that wraps instead of stretching the layout, plus a copy button. */
export function BaseUrlLine({
  url,
  label = "Base URL",
  onCopy,
}: {
  url: string;
  label?: string;
  onCopy?: () => void;
}) {
  if (!url) return null;
  return (
    <div class="flex min-w-0 items-start gap-2">
      <span class="shrink-0 text-[0.6875rem] text-dim">{label}</span>
      <span class="mono min-w-0 flex-1 break-all text-[0.6875rem] leading-4 text-dim" title={url}>{url}</span>
      {onCopy && (
        <button class="btn btn-sm shrink-0" type="button" title="Copy base URL" aria-label={`Copy ${label.toLowerCase()}`} onClick={onCopy}>
          Copy
        </button>
      )}
    </div>
  );
}

export function Empty({ title, body }: { title: string; body: string }) {
  return (
    <div class="flex flex-col items-center justify-center gap-1 px-4 py-11 text-center text-dim">
      <span class="text-[0.9375rem] font-semibold text-fg">{title}</span>
      <span class="text-xs">{body}</span>
    </div>
  );
}

export function Dialog({
  title,
  children,
  confirmLabel,
  onConfirm,
  onCancel,
  danger,
  busy,
  dismissible = true,
}: {
  title: string;
  children: ComponentChildren;
  confirmLabel: string;
  onConfirm: () => void;
  onCancel: () => void;
  danger?: boolean;
  busy?: boolean;
  /** When false, only the confirm button closes the dialog (no backdrop/Escape). */
  dismissible?: boolean;
}) {
  useEffect(() => {
    if (!dismissible) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onCancel();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [dismissible, onCancel]);

  return (
    <div class="fixed inset-0 z-40 flex items-center justify-center bg-black/45 p-6" onClick={dismissible ? onCancel : undefined}>
      <div
        class="w-[26.25rem] max-w-full rounded-xl border border-line bg-panel shadow-xl"
        role="dialog"
        aria-modal="true"
        aria-label={title}
        onClick={(e) => e.stopPropagation()}
      >
        <div class="border-b border-line px-4 py-3.5 font-bold">{title}</div>
        <div class="px-4 py-3.5 text-[0.8125rem] text-dim">{children}</div>
        <div class="flex justify-end gap-2 border-t border-line px-4 py-2.5">
          {dismissible && (
            <button class="btn" onClick={onCancel} disabled={busy}>
              Cancel
            </button>
          )}
          <button class={`btn ${danger ? "btn-danger" : "btn-primary"}`} onClick={onConfirm} disabled={busy}>
            {busy ? "Working…" : confirmLabel}
          </button>
        </div>
      </div>
    </div>
  );
}

export function Pager({
  from,
  to,
  total,
  note,
  hasPrev,
  hasNext,
  onPrev,
  onNext,
}: {
  from: number;
  to: number;
  total?: number;
  note?: string;
  hasPrev: boolean;
  hasNext: boolean;
  onPrev: () => void;
  onNext: () => void;
}) {
  return (
    <div class="flex items-center gap-2 border-t border-line px-4 py-2.5 text-xs text-dim">
      <span>Showing {from}–{to}{total != null ? ` of ${total}` : ""}{note ? ` · ${note}` : ""}</span>
      <div class="ml-auto flex gap-2">
        <button class="btn btn-sm" disabled={!hasPrev} onClick={onPrev}>Previous</button>
        <button class="btn btn-sm" disabled={!hasNext} onClick={onNext}>Next</button>
      </div>
    </div>
  );
}
