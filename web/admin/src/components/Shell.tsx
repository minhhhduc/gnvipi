import type { ComponentChildren } from "preact";
import type { AdminUser } from "../lib/auth";
import { useGateway, type Page } from "../lib/context";
import { HealthPill } from "./HealthPill";
import { MobileMenu } from "./MobileMenu";
import { ADMIN_NAV, CONSOLE_NAV, DOCS_NAV, NavLink } from "./nav";
import { Sidebar } from "./Sidebar";
import { ThemeSwitch } from "./ThemeSwitch";

export { HealthPill } from "./HealthPill";

/** Application frame: header, navigation and the page body. */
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
  const currentLabel =
    [...CONSOLE_NAV, ...ADMIN_NAV, DOCS_NAV].find((item) => item.page === page)?.label ?? "Console";

  return (
    <div class="min-h-screen">
      <header class="sticky top-0 z-30 border-b border-line bg-panel">
        <div class="flex h-14 items-center gap-2 px-4 md:px-6">
          <a
            class="flex shrink-0 items-center gap-2 no-underline"
            href="/"
            onClick={(event) => {
              event.preventDefault();
              navigate("stats");
            }}
          >
            <span class="grid size-[1.625rem] place-items-center rounded-lg bg-accent text-[0.6875rem] font-extrabold text-white">GN</span>
            <b class="hidden text-sm tracking-[-0.02em] sm:block">gnvipi</b>
          </a>
          <div class="hidden min-w-0 flex-1 items-center gap-1.5 px-2 text-xs text-dim2 md:flex">
            <span>Console</span>
            <span>/</span>
            <b class="truncate font-semibold text-fg">{currentLabel}</b>
          </div>
          <MobileMenu page={page} user={user} />
          <div class="ml-auto flex shrink-0 items-center gap-2">
            <span class="hidden md:block">
              <HealthPill />
            </span>
            <span class="hidden sm:block">
              <NavLink item={DOCS_NAV} current={page} />
            </span>
            <span class="hidden max-w-[12em] truncate text-xs text-dim md:block" title={displayName}>
              {displayName}
            </span>
            <span class="chip hidden capitalize sm:inline-flex">{user.role}</span>
            <span class="hidden sm:block">
              <ThemeSwitch />
            </span>
            {onLogout && (
              <button type="button" class="btn btn-sm" onClick={onLogout}>
                Sign out
              </button>
            )}
          </div>
        </div>
      </header>
      <div class="flex">
        <Sidebar page={page} user={user} />
        <div class="min-w-0 flex-1">
          <main class="mx-auto w-full max-w-[77.5rem] px-4 pb-16 pt-4 md:px-6 md:pt-6">{children}</main>
        </div>
      </div>
    </div>
  );
}