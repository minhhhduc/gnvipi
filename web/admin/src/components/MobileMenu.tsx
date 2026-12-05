import { useEffect, useState } from "preact/hooks";
import type { AdminUser } from "../lib/auth";
import type { Page } from "../lib/context";
import { pageAllowed } from "../lib/router";
import { HealthPill } from "./HealthPill";
import { ADMIN_NAV, CONSOLE_NAV, DOCS_NAV, NavLink } from "./nav";

/** Hamburger trigger that opens the navigation drawer from the left edge. */
export function MobileMenu({ page, user }: { page: Page; user: AdminUser }) {
  const [open, setOpen] = useState(false);
  const adminItems = ADMIN_NAV.filter((item) => pageAllowed(item.page, user.role));

  useEffect(() => {
    if (!open) {
      return;
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpen(false);
      }
    };
    const previous = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    document.addEventListener("keydown", onKey);
    return () => {
      document.body.style.overflow = previous;
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  return (
    <>
      <button
        type="button"
        class="btn btn-sm px-2 md:hidden"
        aria-label="Open menu"
        aria-expanded={open}
        aria-controls="console-drawer"
        onClick={() => setOpen(true)}
      >
        <svg
          width="16"
          height="16"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.8"
          stroke-linecap="round"
          aria-hidden="true"
        >
          <path d="M2 4h12M2 8h12M2 12h12" />
        </svg>
      </button>
      <div
        class={`fixed inset-0 z-40 bg-black/40 transition-opacity md:hidden ${
          open ? "opacity-100" : "pointer-events-none opacity-0"
        }`}
        aria-hidden="true"
        onClick={() => setOpen(false)}
      />
      <nav
        id="console-drawer"
        aria-label="Console navigation"
        aria-hidden={!open}
        class={`fixed inset-y-0 left-0 z-50 flex w-64 max-w-[85vw] flex-col gap-1 overflow-y-auto border-r border-line bg-panel p-3 shadow-xl transition-transform duration-200 ease-out md:hidden ${
          open ? "translate-x-0" : "-translate-x-full"
        }`}
      >
        <div class="mb-1 flex items-center justify-between px-2">
          <span class="text-[0.6875rem] font-semibold uppercase tracking-[0.08em] text-dim2">Menu</span>
          <button type="button" class="btn btn-sm px-2" aria-label="Close menu" onClick={() => setOpen(false)}>
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.8"
              stroke-linecap="round"
              aria-hidden="true"
            >
              <path d="M4 4l8 8M12 4l-8 8" />
            </svg>
          </button>
        </div>
        <div class="px-2 pb-2">
          <HealthPill />
        </div>
        <div onClick={() => setOpen(false)}>
          <div class="px-2 pb-1 text-[0.625rem] font-semibold uppercase tracking-[0.08em] text-dim2">Console</div>
          {CONSOLE_NAV.filter((item) => pageAllowed(item.page, user.role)).map((item) => (
            <NavLink key={item.page} item={item} current={page} />
          ))}
          {adminItems.length > 0 && (
            <div class="px-2 pb-1 pt-2 text-[0.625rem] font-semibold uppercase tracking-[0.08em] text-dim2">Admin</div>
          )}
          {adminItems.map((item) => (
            <NavLink key={item.page} item={item} current={page} />
          ))}
          <div class="px-2 pb-1 pt-2 text-[0.625rem] font-semibold uppercase tracking-[0.08em] text-dim2">Account</div>
          <NavLink item={DOCS_NAV} current={page} />
        </div>
      </nav>
    </>
  );
}