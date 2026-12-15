// @vitest-environment jsdom

/**
 * Guards the sidebar's window chrome and its mode toggles.
 *
 * These exist because four UI defects shipped past a green CI: a stray
 * `overflow` shorthand that clipped the buttons, a missing drag region, a drag
 * region too small to find, and a permission toggle whose failure was silent.
 * Every one of them was invisible to a type check and a colour-token lint.
 *
 * Scope is deliberately the contract, not the pixels: which elements exist,
 * what order they are in, what they call. Layout still needs a human.
 */

import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { Sidebar } from "./Sidebar";
import type { GuiSettings } from "../types";

// Testing Library registers this itself only when vitest globals are on. These
// tests import explicitly, so without it each render stacks on the last and
// every screen query finds duplicates.
afterEach(cleanup);

function settings(over: Partial<GuiSettings> = {}): GuiSettings {
  return {
    baseUrl: "https://llm.chutes.ai/v1",
    model: "test/model",
    hasKey: true,
    keySource: "environment",
    keyHint: "cpk_0000…0000",
    spendCapUsd: null,
    maxTurns: 20,
    workspace: "/tmp/project",
    instructions: null,
    savedRules: 0,
    bypassPermissions: false,
    planMode: false,
    build: "0.0.0 · test",
    ...over,
  };
}

function props(over: Partial<Parameters<typeof Sidebar>[0]> = {}) {
  return {
    settings: settings(),
    sessionUsd: 0,
    cacheHitRate: null,
    busy: false,
    onPickFolder: vi.fn(),
    onOpenSettings: vi.fn(),
    onNewChat: vi.fn(),
    onOpenHistory: vi.fn(),
    onTogglePlan: vi.fn(),
    onToggleBypass: vi.fn(),
    onSaveTranscript: vi.fn(),
    canSaveTranscript: false,
    ...over,
  };
}

describe("window chrome", () => {
  it("marks the brand as a drag region", () => {
    // The window has no native title bar: `titleBarStyle: Overlay` in
    // tauri.conf.json hides it. Without this attribute the window cannot be
    // moved at all, which is how it shipped.
    const { container } = render(<Sidebar {...props()} />);
    const brand = container.querySelector(".sidebar__brand");
    expect(brand).not.toBeNull();
    expect(brand!.hasAttribute("data-tauri-drag-region")).toBe(true);
  });
});

describe("mode toggles", () => {
  it("puts the permission toggle directly after plan mode", () => {
    const { container } = render(<Sidebar {...props()} />);
    const labels = Array.from(
      container.querySelectorAll(".sidebar__actions button"),
    ).map((b) => b.textContent);

    const plan = labels.findIndex((t) => t?.startsWith("Plan mode"));
    const perms = labels.findIndex((t) => t?.startsWith("Permission prompts"));
    expect(plan).toBeGreaterThanOrEqual(0);
    expect(perms).toBe(plan + 1);
  });

  it("reports prompts as on until the bypass is set", () => {
    render(<Sidebar {...props()} />);
    expect(screen.getByText("Permission prompts: on")).toBeTruthy();
  });

  it("reports prompts as off, in the danger style, once bypassed", () => {
    const { container } = render(
      <Sidebar {...props({ settings: settings({ bypassPermissions: true }) })} />,
    );
    expect(screen.getByText("Permission prompts: off")).toBeTruthy();
    // The danger styling is the only at-a-glance signal that a safeguard is
    // gone, so it is part of the contract rather than decoration.
    expect(container.querySelector(".btn--bypass-on")).not.toBeNull();
  });

  it("asks for the opposite of the current state", () => {
    const onToggleBypass = vi.fn();
    render(<Sidebar {...props({ onToggleBypass })} />);
    screen.getByText("Permission prompts: on").click();
    expect(onToggleBypass).toHaveBeenCalledWith(true);
  });

  it("asks to turn prompts back on when they are off", () => {
    const onToggleBypass = vi.fn();
    render(
      <Sidebar
        {...props({
          settings: settings({ bypassPermissions: true }),
          onToggleBypass,
        })}
      />,
    );
    screen.getByText("Permission prompts: off").click();
    expect(onToggleBypass).toHaveBeenCalledWith(false);
  });

  it("stays clickable during a turn, because the backend reports the refusal", () => {
    // The backend rejects a change mid-turn. Disabling the control here would
    // hide the reason; App.tsx surfaces the error in the transcript instead.
    const { container } = render(<Sidebar {...props({ busy: true })} />);
    const perms = Array.from(
      container.querySelectorAll<HTMLButtonElement>(".sidebar__actions button"),
    ).find((b) => b.textContent?.startsWith("Permission prompts"));
    expect(perms).toBeDefined();
    expect(perms!.disabled).toBe(false);
  });
});
