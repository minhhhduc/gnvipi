import { useContext } from "preact/hooks";
import type { ComponentChildren } from "preact";
import type { AdminUser } from "../lib/auth";
import { totals, useGateway, type Page } from "../lib/context";
import { pageAllowed, pathForPage } from "../lib/router";
import { ThemeContext } from "./ui";

const CONSOLE_NAV: { page: Page; label: string }[] = [
  { page: "stats", label: "Dashboard" },
  { page: "playground", label: "Playground" },
  { page: "models", label: "Models" },
  { page: "tokens", label: "API Keys" },
  { page: "api", label: "API" },
  { page: "usage", label: "Usage log" },
];

const ADMIN_NAV: { page: Page; label: string }[] = [
  { page: "config", label: "Config" },
  { page: "chromes", label: "Chrome" },
  { page: "users", label: "Users" },
  { page: "audit", label: "Audit" },
];

export function HealthPill() {
  const { stats } = useGateway();
  const { requests, errors } = totals(stats);
  let cls = "pill pill-mute";
  let text = "No traffic yet";
  if (requests > 0 && requests < 20) {
    text = `Low traffic · ${requests} requests`;
  } else if (requests >= 20) {
    const rate = errors / requests;
    if (rate === 0) {
      cls = "pill pill-ok";
      text = "Healthy · 100% success";
    } else if (rate < 0.05) {
      cls = "pill pill-warn";
      text = `Degraded · ${(rate * 100).toFixed(1)}% errors`;
    } else {
      cls = "pill pill-bad";
      text = `Failing · ${(rate * 100).toFixed(1)}% errors`;
    }
  }
  return <span class={cls}>{text}</span>;
}

/** Reads the theme context inside a component so Shell stays renderable bare. */
function ThemeSwitch() {
  const { theme, toggle } = useContext(ThemeContext);
  return (
    <button
      type="button"
      class="switch"
      role="switch"
      aria-checked={theme === "dark"}
      aria-label="Toggle dark theme"
      onClick={toggle}
    />
  );
}

let mobileMenuDismissInstalled = false;

/** Close any open mobile menu on outside click or Escape (once per page). */
function installMobileMenuDismiss(): void {
  if (mobileMenuDismissInstalled || typeof document === "undefined") {
    return;
  }
  mobileMenuDismissInstalled = true;
  document.addEventListener("mousedown", (event) => {
    const target = event.target as Node;
    document.querySelectorAll<HTMLDetailsElement>("details[data-mobile-menu]").forEach((menu) => {
      if (menu.open && !menu.contains(target)) {
        menu.open = false;
      }
    });
  });
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") {
      return;
    }
    document.querySelectorAll<HTMLDetailsElement>("details[data-mobile-menu]").forEach((menu) => {
      menu.open = false;
    });
  });
}

export function Shell({
  page,
  user,
  onLogout,
  children,
}: {
  page: Page;
  user: AdminUser;
  onLogout?: () => void;
  children: ComponentChildren;
}) {
  installMobileMenuDismiss();
  const { navigate } = useGateway();
  const displayName = user.display_name.trim() || user.username;
  const currentLabel = [...CONSOLE_NAV, ...ADMIN_NAV, { page: "docs" as Page, label: "Docs" }].find((item) => item.page === page)?.label ?? "Console";
  const link = (item: { page: Page; label: string }) => (
    <a
      key={item.page}
      href={pathForPage(item.page)}
      class={`rounded-md px-3 py-2 text-[13px] whitespace-nowrap no-underline ${
        page === item.page ? "bg-accent-soft font-semibold text-accent" : "font-medium text-dim hover:text-fg"
      }`}
      onClick={(e) => {
        e.preventDefault();
        navigate(item.page);
      }}
    >
      {item.label}
    </a>
  );

  return (
    <div class="min-h-screen">
      <header class="sticky top-0 z-30 border-b border-line bg-panel">
        <div class="flex h-14 items-center gap-2 px-4 md:px-6">
          <a
            class="flex shrink-0 items-center gap-2 no-underline"
            href="/"
            onClick={(e) => {
              e.preventDefault();
              navigate("stats");
            }}
          >
            <span class="grid size-[26px] place-items-center rounded-lg bg-accent text-[11px] font-extrabold text-white">GN</span>
            <b class="hidden text-sm tracking-[-0.02em] sm:block">gnvipi</b>
          </a>
          <div class="hidden min-w-0 flex-1 items-center gap-1.5 px-2 text-xs text-dim2 md:flex">
            <span>Console</span>
            <span>/</span>
            <b class="truncate font-semibold text-fg">{currentLabel}</b>
          </div>
          <details class="relative md:hidden" data-mobile-menu>
            <summary class="btn btn-sm list-none" aria-label="Menu">Menu</summary>
            <div class="absolute right-0 top-9 z-40 w-[min(14rem,calc(100vw-1.5rem))] rounded-lg border border-line bg-panel p-2 shadow-lg">
              <div class="px-2 pb-2 md:hidden"><HealthPill /></div>
              <div onClick={(event) => { const menu = (event.currentTarget as Element).closest("details"); if (menu) (menu as HTMLDetailsElement).open = false; }}>
                <div class="px-2 pb-1 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Console</div>
                {CONSOLE_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => link(item))}
                {ADMIN_NAV.some((item) => pageAllowed(item.page, user.role)) && (
                  <div class="px-2 pb-1 pt-2 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Admin</div>
                )}
                {ADMIN_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => link(item))}
                <div class="px-2 pb-1 pt-2 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Account</div>
                {link({ page: "docs", label: "Docs" })}
              </div>
            </div>
          </details>
          <div class="ml-auto flex shrink-0 items-center gap-2">
            <span class="hidden md:block"><HealthPill /></span>
            <span class="hidden sm:block">{link({ page: "docs", label: "Docs" })}</span>
            <span class="hidden max-w-[12em] truncate text-xs text-dim md:block" title={displayName}>{displayName}</span>
            <span class="chip hidden capitalize sm:inline-flex">{user.role}</span>
            <span class="hidden sm:block"><ThemeSwitch /></span>
            {onLogout && <button type="button" class="btn btn-sm" onClick={onLogout}>Sign out</button>}
          </div>
        </div>
      </header>
      <div class="flex">
        <aside class="sticky top-14 hidden h-[calc(100vh-3.5rem)] w-[14rem] shrink-0 flex-col gap-1 overflow-y-auto border-r border-line bg-panel p-3 md:flex">
          <div class="px-2 pb-1 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Console</div>
          {CONSOLE_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => link(item))}
          {ADMIN_NAV.some((item) => pageAllowed(item.page, user.role)) && (
            <div class="px-2 pb-1 pt-3 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Admin</div>
          )}
          {ADMIN_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => link(item))}
        </aside>
        <div class="min-w-0 flex-1">
          <main class="mx-auto w-full max-w-[1240px] px-4 pb-16 pt-4 md:px-6 md:pt-6">{children}</main>
        </div>
      </div>
    </div>
  );
}