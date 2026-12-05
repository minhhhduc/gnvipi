import { h } from "preact";
import render from "preact-render-to-string";
import { describe, expect, it, vi } from "vitest";
import { Shell } from "./Shell";

vi.mock("../lib/context", () => ({
  totals: () => ({ requests: 0, errors: 0 }),
  useGateway: () => ({ navigate: vi.fn() }),
}));

type TestRole = "root" | "superuser" | "admin" | "user";

function renderMarkup(role: TestRole): string {
  const user = {
    id: `${role}-id`,
    username: `${role}-name`,
    display_name: "",
    email: "",
    role,
    status: "active" as const,
    must_change_password: false,
  };
  return render(h(Shell, { page: "stats", user, onLogout: () => {}, children: null }));
}

function renderShell(role: TestRole): string {
  return renderMarkup(role).replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();
}

describe("Shell role navigation", () => {
  it.each(["superuser", "admin"] as const)("shows operator screens to %s", (role) => {
    const text = renderShell(role);
    expect(text).toContain("Dashboard");
    expect(text).toContain("Usage log");
    expect(text).toContain("Models");
    expect(text).toContain("API");
    expect(text).toContain("Docs");
    expect(text).toContain("Config");
    expect(text).toContain("Chrome");
  });

  it("shows Models to users and hides the other operator-only screens", () => {
    const text = renderShell("user");
    expect(text).toContain("Dashboard");
    expect(text).toContain("Models");
    expect(text).toContain("Docs");
    expect(text).toContain("Usage log");
    expect(text).not.toContain("Config");
    expect(text).not.toContain("Chrome");
  });

  it("shows the superuser-only Audit screen to superuser-level roles only", () => {
    expect(renderShell("root")).toContain("Audit");
    expect(renderShell("superuser")).toContain("Audit");
    expect(renderShell("admin")).not.toContain("Audit");
    expect(renderShell("user")).not.toContain("Audit");
  });

  it("shows the signed-in identity and logout control", () => {
    const text = renderShell("admin");
    expect(text).toContain("admin-name");
    expect(text).toContain("admin");
    expect(text).toContain("Sign out");
  });
});

it("stacks navigation links instead of letting them flow inline", () => {
  const anchors = renderMarkup("superuser").match(/<a [^>]*class="[^"]*"/g) ?? [];
  const links = anchors.filter((anchor) => anchor.includes("whitespace-nowrap"));
  expect(links.length).toBeGreaterThan(5);
  for (const link of links) {
    expect(link).toContain("block ");
  }
});

it("keeps the navigation drawer off-canvas until the hamburger is pressed", () => {
  const html = renderMarkup("superuser");
  expect(html).toContain('aria-label="Open menu"');
  expect(html).toContain('aria-expanded="false"');
  expect(html).toContain('id="console-drawer"');
  expect(html).toContain("-translate-x-full");
  expect(html).toContain('aria-label="Close menu"');
});

it("keeps the logs together at the end of the nav", () => {
  const nav = renderShell("superuser");
  const order = ["Dashboard", "Playground", "Models", "API Keys", "Usage log", "Config", "Chrome", "Users", "Audit", "Docs"];
  const positions = order.map((label) => nav.indexOf(label));
  expect(positions.every((position) => position >= 0)).toBe(true);
  expect([...positions].sort((a, b) => a - b)).toEqual(positions);
});