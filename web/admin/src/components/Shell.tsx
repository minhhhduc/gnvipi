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
  { page: "api", label: "API" },
  { page: "usage", label: "Usage log" },
];

const ADMIN_NAV: { page: Page; label: string }[] = [
  { page: "config", label: "Config" },
  { page: "chromes", label: "Chrome" },
  { page: "tokens", label: "API Keys" },
  { page: "users", label: "Users" },
  { page: "audit", label: "Audit" },
];

const TOP_NAV: { page: Page; label: string }[] = [
  { page: "docs", label: "Docs" },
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
  const { navigate } = useGateway();
  const displayName = user.display_name.trim() || user.username;

  const link = (item: { page: Page; label: string }, primary: boolean) => (
    <a
      key={item.page}
      href={pathForPage(item.page)}
      class={`${primary ? "rounded-lg px-2.5 py-1.5 text-[13px]" : "rounded-md px-2 py-1 text-[11px]"} whitespace-nowrap no-underline ${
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
        <div class="flex h-12 items-center gap-2 px-3 md:px-4">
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
          <nav class="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto px-1">
            {TOP_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => link(item, true))}
          </nav>
          <details class="relative md:hidden">
            <summary class="btn btn-sm list-none" aria-label="Menu">Menu</summary>
            <div class="absolute right-0 top-9 z-40 w-[14rem] rounded-lg border border-line bg-panel p-2 shadow-lg">
              <div class="px-2 pb-1 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Console</div>
              {CONSOLE_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => link(item, false))}
              {ADMIN_NAV.some((item) => pageAllowed(item.page, user.role)) && (
                <div class="px-2 pb-1 pt-2 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Admin</div>
              )}
              {ADMIN_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => link(item, false))}
            </div>
          </details>
          <div class="flex shrink-0 items-center gap-2">
            <span class="hidden max-w-[12em] truncate text-xs text-dim md:block" title={displayName}>{displayName}</span>
            <span class="chip capitalize">{user.role}</span>
            <ThemeSwitch />
            {onLogout && <button type="button" class="btn btn-sm" onClick={onLogout}>Sign out</button>}
          </div>
        </div>
      </header>
      <div class="flex">
        <aside class="sticky top-12 hidden h-[calc(100vh-3rem)] w-[12rem] shrink-0 flex-col gap-1 overflow-y-auto border-r border-line bg-panel px-2 py-3 md:flex">
          <div class="px-2 pb-1 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Console</div>
          {CONSOLE_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => link(item, false))}
          {ADMIN_NAV.some((item) => pageAllowed(item.page, user.role)) && (
            <div class="px-2 pb-1 pt-3 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Admin</div>
          )}
          {ADMIN_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => link(item, false))}
        </aside>
        <div class="min-w-0 flex-1">
          <main class="mx-auto w-full max-w-[1240px] px-4 pt-4 pb-[60px] md:px-[26px] md:pt-[22px]">{children}</main>
        </div>
      </div>
    </div>
  );
}