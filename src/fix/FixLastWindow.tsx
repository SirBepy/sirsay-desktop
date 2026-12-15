import React, { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { CircleCheck } from "lucide-react";
import { commands, type LastDictation, type LearnedWord } from "@/bindings";
import { Button } from "@/components/ui/Button";
import { Textarea } from "@/components/ui/Textarea";
import { isComposingKeyEvent } from "@/lib/utils/keyboard";

// How long the "learned" summary stays before the window closes by itself.
const SUMMARY_MS = 8000;

// The backend hides a window that is closed instead of destroying it, so the
// next open arrives as a "fix-last-refresh" event, not a fresh page.
const closeWindow = () => void getCurrentWindow().close();

/**
 * The small always-on-top window for correcting the newest dictation. Saving
 * goes through the backend's History-edit learning, so what it learns and the
 * Undo are the same as correcting an entry in History.
 */
const FixLastWindow: React.FC = () => {
  const { t } = useTranslation();
  const [last, setLast] = useState<LastDictation | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [draft, setDraft] = useState("");
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);
  const [learned, setLearned] = useState<LearnedWord[] | null>(null);
  // Read inside the refresh listener, which is set up once.
  const dirtyRef = useRef(false);
  dirtyRef.current = last !== null && draft !== last.text;
  // A shortcut press must not replace the learned summary, which holds Undo.
  const summaryRef = useRef(false);
  summaryRef.current = learned !== null;

  // `reopened`: the window was hidden, so whatever it held is abandoned. A
  // press of the shortcut while it is still showing must not throw away words
  // being typed.
  const load = useCallback(async (reopened: boolean) => {
    const result = await commands.getLastDictation();
    const keep = dirtyRef.current || summaryRef.current;
    if (result.status === "ok" && (reopened || !keep)) {
      setLast(result.data);
      setDraft(result.data?.text ?? "");
      setLearned(null);
      setFailed(false);
    }
    // After the text is set, so the textarea mounts with it and takes focus.
    setLoaded(true);
  }, []);

  useEffect(() => {
    void load(true);
    const unlisten = listen<boolean>(
      "fix-last-refresh",
      (event) => void load(event.payload),
    );
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [load]);

  useEffect(() => {
    if (!learned) return;
    const id = setTimeout(closeWindow, SUMMARY_MS);
    return () => clearTimeout(id);
  }, [learned]);

  const canSave = last !== null && draft.trim().length > 0 && !saving;

  const save = async () => {
    if (!last || !canSave) return;
    if (draft === last.text) {
      closeWindow();
      return;
    }
    setSaving(true);
    setFailed(false);
    try {
      const result = await commands.fixLastDictation(last.id, last.text, draft);
      if (result.status !== "ok") {
        throw new Error(String(result.error));
      }
      if (result.data.learned.length === 0) {
        closeWindow();
        return;
      }
      // The saved text is now the newest dictation's text, so it is no longer
      // an unsaved draft.
      setLast({ ...last, text: draft });
      setLearned(result.data.learned);
    } catch (error) {
      console.error("Failed to save the fix:", error);
      setFailed(true);
    } finally {
      setSaving(false);
    }
  };

  const undo = async () => {
    if (!learned) return;
    try {
      await commands.undoLearnedWords(learned);
    } finally {
      closeWindow();
    }
  };

  if (learned) {
    const single = learned.length === 1 ? learned[0] : null;
    return (
      <div className="flex h-screen items-center justify-between gap-3 bg-background p-3 text-text">
        <div className="flex max-h-full min-w-0 items-start gap-2.5 overflow-y-auto">
          <CircleCheck
            size={18}
            className="mt-0.5 shrink-0 text-ink-2"
            aria-hidden
          />
          <div className="flex min-w-0 flex-col gap-1 break-words">
            <p className="text-sm font-medium">
              {single
                ? t("settings.history.learnedOne", {
                    heard: single.heard,
                    write: single.write,
                  })
                : t("settings.history.learnedMany", { count: learned.length })}
            </p>
            {!single && (
              <p className="text-xs text-ink-3">
                {learned.map((l) => `${l.heard} → ${l.write}`).join(", ")}
              </p>
            )}
          </div>
        </div>
        <div className="flex shrink-0 gap-2">
          <Button variant="secondary" size="sm" onClick={undo}>
            {t("settings.history.undoLearned")}
          </Button>
          <Button size="sm" onClick={closeWindow}>
            {t("settings.fixLast.done")}
          </Button>
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-screen flex-col gap-2 bg-background p-3 text-text">
      {!loaded ? null : last === null ? (
        <p className="text-sm text-ink-3">{t("settings.fixLast.empty")}</p>
      ) : (
        <Textarea
          autoFocus
          // Ready to type at the end of the text, not with it all selected.
          onFocus={(e) =>
            e.currentTarget.setSelectionRange(
              e.currentTarget.value.length,
              e.currentTarget.value.length,
            )
          }
          variant="compact"
          className="min-h-0 w-full flex-1 font-normal"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (isComposingKeyEvent(e.nativeEvent)) return;
            if (e.key === "Escape") {
              closeWindow();
            } else if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
              e.preventDefault();
              void save();
            }
          }}
          aria-label={t("settings.fixLast.title")}
        />
      )}
      {failed && (
        <p className="text-xs text-error">{t("settings.history.editError")}</p>
      )}
      <div className="flex items-end justify-between gap-3">
        <p className="min-w-0 text-xs text-ink-3">
          {last !== null && t("settings.history.editHint")}
        </p>
        <div className="flex shrink-0 gap-2">
          <Button variant="secondary" size="sm" onClick={closeWindow}>
            {last === null
              ? t("settings.fixLast.done")
              : t("settings.history.editCancel")}
          </Button>
          {last !== null && (
            <Button size="sm" onClick={save} disabled={!canSave}>
              {t("settings.history.editSave")}
            </Button>
          )}
        </div>
      </div>
    </div>
  );
};

export default FixLastWindow;
