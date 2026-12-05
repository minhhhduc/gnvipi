import type { AdminUser } from "../lib/auth";
import type { Page } from "../lib/context";
import { pageAllowed } from "../lib/router";
import { ADMIN_NAV, CONSOLE_NAV, NavGroup, NavLink } from "./nav";

/** Desktop navigation rail. */
export function Sidebar({ page, user }: { page: Page; user: AdminUser }) {
  const adminItems = ADMIN_NAV.filter((item) => pageAllowed(item.page, user.role));
  return (
    <aside class="sticky top-14 hidden h-[calc(100vh-3.5rem)] w-[14rem] shrink-0 flex-col gap-1 overflow-y-auto border-r border-line bg-panel p-3 md:flex">
      <NavGroup label="Console" />
      {CONSOLE_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => (
        <NavLink key={item.page} item={item} current={page} />
      ))}
      {adminItems.length > 0 && (
        <div class="px-2 pb-1 pt-3 text-[0.625rem] font-semibold uppercase tracking-[0.08em] text-dim2">Admin</div>
      )}
      {adminItems.map((item) => (
        <NavLink key={item.page} item={item} current={page} />
      ))}
    </aside>
  );
}