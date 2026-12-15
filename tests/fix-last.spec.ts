import { test, expect, type Page } from "@playwright/test";

type Call = { cmd: string; args: unknown };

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
      transformCallback: () => 1,
      unregisterCallback: () => {},
      convertFileSrc: (p: string) => p,
      invoke: async (cmd: string, args: unknown) => {
        calls.push({ cmd, args });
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
      args: { id: 7, text: "Tell SirSay about it." },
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

  test("says so when nothing has been dictated yet", async ({ page }) => {
    await mockBackend(page, null);
    await page.goto("/src/fix/index.html");

    await expect(
      page.getByText("Nothing has been dictated yet."),
    ).toBeVisible();
    await expect(page.getByRole("textbox")).toHaveCount(0);
  });
});
