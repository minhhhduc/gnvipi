import type { AdminUser } from "../lib/auth";
import type { Page } from "../lib/context";
import { pageAllowed } from "../lib/router";
import { HealthPill } from "./HealthPill";
import { ADMIN_NAV, CONSOLE_NAV, DOCS_NAV, NavLink } from "./nav";

let dismissInstalled = false;

/** Closes any open menu on outside click or Escape (installed once). */
function installDismiss(): void {
  if (dismissInstalled || typeof document === "undefined") {
    return;
  }
  dismissInstalled = true;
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

function closeAfterNavigation(event: MouseEvent): void {
  const menu = (event.currentTarget as Element).closest("details");
  if (menu) {
    (menu as HTMLDetailsElement).open = false;
  }
}

/** Navigation for viewports below the sidebar breakpoint. */
export function MobileMenu({ page, user }: { page: Page; user: AdminUser }) {
  installDismiss();
  const adminItems = ADMIN_NAV.filter((item) => pageAllowed(item.page, user.role));
  return (
    <details class="relative md:hidden" data-mobile-menu>
      <summary class="btn btn-sm list-none" aria-label="Menu">
        Menu
      </summary>
      <div class="absolute left-0 top-9 z-40 max-h-[calc(100dvh-4rem)] w-[min(14rem,calc(100vw-1.5rem))] overflow-y-auto rounded-lg border border-line bg-panel p-2 shadow-lg">
        <div class="px-2 pb-2 md:hidden">
          <HealthPill />
        </div>
        <div onClick={closeAfterNavigation}>
          <div class="px-2 pb-1 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Console</div>
          {CONSOLE_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => (
            <NavLink key={item.page} item={item} current={page} />
          ))}
          {adminItems.length > 0 && (
            <div class="px-2 pb-1 pt-2 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Admin</div>
          )}
          {adminItems.map((item) => (
            <NavLink key={item.page} item={item} current={page} />
          ))}
          <div class="px-2 pb-1 pt-2 text-[10px] font-semibold uppercase tracking-[0.08em] text-dim2">Account</div>
          <NavLink item={DOCS_NAV} current={page} />
        </div>
      </div>
    </details>
  );
}