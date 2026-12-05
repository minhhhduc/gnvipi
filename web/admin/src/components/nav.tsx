import type { Page } from "../lib/context";
import { useGateway } from "../lib/context";
import { pathForPage } from "../lib/router";

export type NavItem = { page: Page; label: string };

export const CONSOLE_NAV: NavItem[] = [
  { page: "stats", label: "Dashboard" },
  { page: "playground", label: "Playground" },
  { page: "models", label: "Models" },
  { page: "tokens", label: "API Keys" },
  { page: "api", label: "API" },
  { page: "usage", label: "Usage log" },
];

export const ADMIN_NAV: NavItem[] = [
  { page: "config", label: "Config" },
  { page: "chromes", label: "Chrome" },
  { page: "users", label: "Users" },
  { page: "audit", label: "Audit" },
];

export const DOCS_NAV: NavItem = { page: "docs", label: "Docs" };

/** One console destination, styled for the current page. */
export function NavLink({ item, current }: { item: NavItem; current: Page }) {
  const { navigate } = useGateway();
  return (
    <a
      href={pathForPage(item.page)}
      class={`block rounded-md px-3 py-2 text-[0.8125rem] whitespace-nowrap no-underline ${
        current === item.page ? "bg-accent-soft font-semibold text-accent" : "font-medium text-dim hover:text-fg"
      }`}
      onClick={(event) => {
        event.preventDefault();
        navigate(item.page);
      }}
    >
      {item.label}
    </a>
  );
}

/** Section label used by both the sidebar and the mobile menu. */
export function NavGroup({ label }: { label: string }) {
  return <div class="px-2 pb-1 text-[0.625rem] font-semibold uppercase tracking-[0.08em] text-dim2">{label}</div>;
}