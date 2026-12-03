import type { ComponentChildren } from "preact";
import type { AdminUser } from "../lib/auth";
import { totals, useGateway, type Page } from "../lib/context";
import { pageAllowed, pathForPage } from "../lib/router";

const NAV: { page: Page; label: string }[] = [
  { page: "stats", label: "Dashboard" },
  { page: "playground", label: "Playground" },
  { page: "models", label: "Models" },
  { page: "config", label: "Config" },
  { page: "chromes", label: "Chrome" },
  { page: "tokens", label: "API Keys" },
  { page: "users", label: "Users" },
  // Logs sit together at the end of the rail.
  { page: "usage", label: "Usage log" },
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
  return (
    <div class="flex min-h-screen flex-col md:flex-row">
      <aside class="sticky top-0 z-20 flex w-full flex-none flex-col gap-1 border-b border-line bg-panel px-[14px] py-[10px] md:h-screen md:w-[220px] md:self-start md:overflow-y-auto md:border-b-0 md:border-r md:py-[18px]">
        <div class="mb-2 flex items-center gap-2 px-1.5 md:mb-4 md:pt-0.5">
          <span class="grid size-[30px] place-items-center rounded-[9px] bg-accent text-xs font-extrabold text-white">
            GN
          </span>
          <b class="text-[15px] tracking-[-0.02em]">gnvipi</b>
        </div>
        <nav class="flex flex-row gap-1 overflow-x-auto pb-1 md:flex-col md:gap-[3px] md:overflow-visible md:pb-0">
          {NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => (
            <a
              key={item.page}
              href={pathForPage(item.page)}
              class={`rounded-lg px-2.5 py-2 text-[13px] no-underline ${
                page === item.page
                  ? "bg-accent-soft font-semibold text-accent"
                  : "font-medium text-dim hover:text-fg"
              }`}
              onClick={(e) => {
                e.preventDefault();
                navigate(item.page);
              }}
            >
              {item.label}
            </a>
          ))}
        </nav>
        <div class="mt-2 border-t border-line px-1.5 pt-2 md:mt-auto md:pt-3">
          <div class="mb-2 min-w-0">
            <div class="truncate text-xs font-semibold" title={displayName}>{displayName}</div>
            <div class="mt-0.5 flex items-center gap-1.5 text-[11px] text-dim">
              {user.display_name && <span class="truncate" title={user.username}>@{user.username}</span>}
              <span class="chip capitalize">{user.role}</span>
            </div>
          </div>
          {onLogout && <button type="button" class="btn w-full" onClick={onLogout}>Sign out</button>}
        </div>
      </aside>
      <main class="min-w-0 max-w-[1240px] flex-1 px-4 pt-4 pb-[60px] md:px-[26px] md:pt-[22px]">{children}</main>
    </div>
  );
}
