import { test, expect, type Page } from "@playwright/test";

type Call = { cmd: string; args: unknown };
type Emit = { __emit: (event: string, payload: unknown) => void };

/**
 * Stands in for the Tauri backend, so the fix window runs in a plain browser.
 * Every command the page sends is recorded in `window.__calls`.
 */
const mockBackend = async (
  page: Page,
  last: { id: number; text: string; timestamp: number } | null,
) => {
  await page.addInitScript((lastDictation) => {
    const calls: unknown[] = [];
    const learned = [{ write: "SirSay", heard: "sir say" }];
    const answers: Record<string, unknown> = {
      get_last_dictation: lastDictation,
      fix_last_dictation: { entry: {}, learned },
      get_app_settings: { theme: "system", app_language: "en" },
      "plugin:event|listen": 1,
    };
    const w = window as unknown as Record<string, unknown>;
    w.__calls = calls;
    // Event listeners, so a test can send the backend's refresh event.
    const callbacks: Record<number, (e: unknown) => void> = {};
    const listeners: Record<string, number[]> = {};
    let nextId = 1;
    w.__emit = (event: string, payload: unknown) =>
      (listeners[event] ?? []).forEach((id) =>
        callbacks[id]({ event, id, payload }),
      );
    w.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
    w.__TAURI_OS_PLUGIN_INTERNALS__ = {
      platform: "windows",
      eol: "\r\n",
      family: "windows",
      version: "10",
      arch: "x86_64",
    };
    w.__TAURI_INTERNALS__ = {
      metadata: {
        currentWindow: { label: "fix_last" },
        currentWebview: { windowLabel: "fix_last", label: "fix_last" },
      },
      transformCallback: (cb: (e: unknown) => void) => {
        callbacks[nextId] = cb;
        return nextId++;
      },
      unregisterCallback: () => {},
      convertFileSrc: (p: string) => p,
      invoke: async (cmd: string, args: unknown) => {
        calls.push({ cmd, args });
        if (cmd === "plugin:event|listen") {
          const { event, handler } = args as { event: string; handler: number };
          (listeners[event] ??= []).push(handler);
        }
        return cmd in answers ? answers[cmd] : null;
      },
    };
  }, last);
};

const calls = (page: Page) =>
  page.evaluate(() => (window as unknown as { __calls: Call[] }).__calls);

test.describe("Fix last dictation window", () => {
  test("saves a correction and offers Undo for what was learned", async ({
    page,
  }) => {
    await mockBackend(page, {
      id: 7,
      text: "Tell sir say about it.",
      timestamp: 1,
    });
    await page.goto("/src/fix/index.html");

    const box = page.getByRole("textbox");
    await expect(box).toHaveValue("Tell sir say about it.");
    await box.fill("Tell SirSay about it.");
    await box.press("Control+Enter");

    await expect(page.getByText("Learned: sir say → SirSay")).toBeVisible();
    expect(await calls(page)).toContainEqual({
      cmd: "fix_last_dictation",
      args: {
        id: 7,
        shown: "Tell sir say about it.",
        text: "Tell SirSay about it.",
      },
    });

    await page.getByRole("button", { name: "Undo" }).click();
    await expect
      .poll(async () => (await calls(page)).map((c) => c.cmd))
      .toContain("undo_learned_words");
    expect(await calls(page)).toContainEqual({
      cmd: "undo_learned_words",
      args: { learned: [{ write: "SirSay", heard: "sir say" }] },
    });
  });

  test("closes without saving when nothing changed", async ({ page }) => {
    await mockBackend(page, { id: 7, text: "Hello there.", timestamp: 1 });
    await page.goto("/src/fix/index.html");

    const box = page.getByRole("textbox");
    await expect(box).toHaveValue("Hello there.");
    await box.press("Control+Enter");

    await expect
      .poll(async () => (await calls(page)).map((c) => c.cmd))
      .toContain("plugin:window|close");
    expect((await calls(page)).map((c) => c.cmd)).not.toContain(
      "fix_last_dictation",
    );
  });

  test("a shortcut press keeps a draft, a reopened window drops it", async ({
    page,
  }) => {
    await mockBackend(page, { id: 7, text: "Hello there.", timestamp: 1 });
    await page.goto("/src/fix/index.html");
    const box = page.getByRole("textbox");
    await box.fill("Hello there, friend.");

    // Pressed again while showing: the words being typed stay.
    await page.evaluate(() =>
      (window as unknown as Emit).__emit("fix-last-refresh", false),
    );
    await expect(box).toHaveValue("Hello there, friend.");

    // Pressed after it was closed: it starts over from the newest dictation.
    await page.evaluate(() =>
      (window as unknown as Emit).__emit("fix-last-refresh", true),
    );
    await expect(box).toHaveValue("Hello there.");
  });

  test("a shortcut press keeps the learned summary and its Undo", async ({
    page,
  }) => {
    await mockBackend(page, { id: 7, text: "Tell sir say.", timestamp: 1 });
    await page.goto("/src/fix/index.html");
    const box = page.getByRole("textbox");
    await box.fill("Tell SirSay.");
    await box.press("Control+Enter");
    await expect(page.getByText("Learned: sir say → SirSay")).toBeVisible();

    const loads = async () =>
      (await calls(page)).filter((c) => c.cmd === "get_last_dictation").length;
    const before = await loads();
    await page.evaluate(() =>
      (window as unknown as Emit).__emit("fix-last-refresh", false),
    );
    // The refresh reloaded the newest dictation before it was ignored.
    await expect.poll(loads).toBeGreaterThan(before);
    await expect(page.getByRole("button", { name: "Undo" })).toBeVisible();
    await expect(page.getByRole("textbox")).toHaveCount(0);
  });

  test("says so when nothing has been dictated yet", async ({ page }) => {
    await mockBackend(page, null);
    await page.goto("/src/fix/index.html");

    await expect(
      page.getByText("Nothing has been dictated yet."),
    ).toBeVisible();
    await expect(page.getByRole("textbox")).toHaveCount(0);
  });
});
