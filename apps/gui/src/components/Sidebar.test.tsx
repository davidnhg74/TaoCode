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
import type { GuiSettings, ModelRow } from "../types";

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

function model(id: string, over: Partial<ModelRow> = {}): ModelRow {
  return {
    id,
    contextLength: 128000,
    maxOutput: 8192,
    inputPerMtok: 0.1,
    cacheReadPerMtok: 0.01,
    outputPerMtok: 0.3,
    supportsTools: true,
    facts: [],
    concerns: [],
    verified: true,
    verifiedNote: null,
    verifiedAge: null,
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
    models: null,
    onPickModel: vi.fn(),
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

describe("model picker", () => {
  it("shows the model as text before the catalogue arrives", () => {
    const { container } = render(<Sidebar {...props()} />);
    expect(container.querySelector("#sidebar-model")).toBeNull();
    expect(screen.getByText("test/model")).toBeTruthy();
  });

  it("offers verified models", () => {
    const { container } = render(
      <Sidebar {...props({ models: [model("test/model"), model("other/model")] })} />,
    );
    const select = container.querySelector<HTMLSelectElement>("#sidebar-model");
    expect(select).not.toBeNull();
    expect(select!.value).toBe("test/model");
    expect(select!.options.length).toBe(2);
  });

  it("offers unchecked models, because nothing is checked on a fresh install", () => {
    // The regression this replaces: gating on `verified` left one entry and no
    // picker, because the verify store does not exist until someone runs a
    // check in Settings.
    const { container } = render(
      <Sidebar
        {...props({
          models: [
            model("test/model", { verified: null }),
            model("second/model", { verified: null }),
            model("third/model", { verified: false }),
          ],
        })}
      />,
    );
    const ids = Array.from(
      container.querySelectorAll<HTMLOptionElement>("#sidebar-model option"),
    ).map((o) => o.value);
    expect(ids).toEqual(["test/model", "second/model", "third/model"]);
  });

  it("says where each model stands on the tool-calling check", () => {
    const { container } = render(
      <Sidebar
        {...props({
          models: [
            model("test/model", { verified: true }),
            model("never/checked", { verified: null }),
            model("check/failed", { verified: false }),
          ],
        })}
      />,
    );
    const text = Array.from(
      container.querySelectorAll<HTMLOptionElement>("#sidebar-model option"),
    ).map((o) => o.textContent ?? "");
    expect(text[0]).toContain("checked");
    expect(text[1]).toContain("unchecked");
    expect(text[2]).toContain("check failed");
  });

  it("drops models that cannot call tools, which the agent requires", () => {
    const { container } = render(
      <Sidebar
        {...props({
          models: [
            model("test/model"),
            model("no/tools", { supportsTools: false }),
            model("has/tools"),
          ],
        })}
      />,
    );
    const ids = Array.from(
      container.querySelectorAll<HTMLOptionElement>("#sidebar-model option"),
    ).map((o) => o.value);
    expect(ids).toEqual(["test/model", "has/tools"]);
  });

  it("keeps the model in use even if it cannot call tools", () => {
    // A picker that drops the running model would misreport what is running.
    const { container } = render(
      <Sidebar
        {...props({
          settings: settings({ model: "no/tools" }),
          models: [model("no/tools", { supportsTools: false }), model("has/tools")],
        })}
      />,
    );
    const ids = Array.from(
      container.querySelectorAll<HTMLOptionElement>("#sidebar-model option"),
    ).map((o) => o.value);
    expect(ids).toContain("no/tools");
  });

  it("stays plain text when the catalogue offers only the model in use", () => {
    const { container } = render(
      <Sidebar {...props({ models: [model("test/model", { verified: null })] })} />,
    );
    expect(container.querySelector("#sidebar-model")).toBeNull();
  });
});

describe("action order", () => {
  it("puts both mode toggles directly above Settings", () => {
    const { container } = render(<Sidebar {...props()} />);
    const labels = Array.from(
      container.querySelectorAll(".sidebar__actions button"),
    ).map((b) => b.textContent?.trim());
    const settingsAt = labels.findIndex((t) => t === "Settings");
    expect(settingsAt).toBeGreaterThan(1);
    expect(labels[settingsAt - 1]?.startsWith("Permission prompts")).toBe(true);
    expect(labels[settingsAt - 2]?.startsWith("Plan mode")).toBe(true);
  });
});
