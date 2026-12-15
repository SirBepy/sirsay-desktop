import React, { useEffect, useState } from "react";
import { Pencil, Plus, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";
import { commands, type GlossaryEntry } from "@/bindings";
import { useSettings } from "@/hooks/useSettings";
import { isComposingKeyEvent } from "@/lib/utils/keyboard";
import { notify } from "@/stores/noticeStore";
import { Button } from "../../ui/Button";
import { Input } from "../../ui/Input";
import { formatHeard, parseHeard } from "./entryForm";

interface EntryFormProps {
  /** The entry being edited; absent when adding. */
  entry?: GlossaryEntry;
  onDone: () => void;
}

const EntryForm: React.FC<EntryFormProps> = ({ entry, onDone }) => {
  const { t } = useTranslation();
  const { refreshSettings } = useSettings();
  const [write, setWrite] = useState(entry?.write ?? "");
  const [heard, setHeard] = useState(formatHeard(entry?.heard ?? []));
  const [saving, setSaving] = useState(false);
  const canSave = write.trim().length > 0 && !saving;

  const save = async () => {
    if (!canSave) return;
    setSaving(true);
    try {
      const result = await commands.saveGlossaryEntry(entry?.write ?? null, {
        write: write.trim(),
        heard: parseHeard(heard),
        // A hand-edited entry is the user's own, whatever it started as.
        source: "manual",
      });
      await refreshSettings();
      if (result.status === "ok") {
        onDone();
        return;
      }
      const known = ["empty", "too_long", "duplicate"];
      notify({
        title: t(
          known.includes(result.error)
            ? `settings.glossary.errors.${result.error}`
            : "settings.glossary.errors.saveFailed",
          { word: write.trim() },
        ),
      });
    } catch (error) {
      console.error("Failed to save glossary entry:", error);
      notify({ title: t("settings.glossary.errors.saveFailed") });
    } finally {
      setSaving(false);
    }
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (isComposingKeyEvent(e.nativeEvent)) return;
    if (e.key === "Enter") {
      e.preventDefault();
      void save();
    } else if (e.key === "Escape") {
      onDone();
    }
  };

  return (
    <div className="flex flex-col gap-3 px-4 py-3">
      <label className="flex flex-col gap-1 text-xs font-medium text-ink-3">
        {t("settings.glossary.writeLabel")}
        <Input
          autoFocus
          type="text"
          value={write}
          onChange={(e) => setWrite(e.target.value)}
          onKeyDown={onKeyDown}
          placeholder={t("settings.glossary.writePlaceholder")}
          maxLength={80}
        />
      </label>
      <label className="flex flex-col gap-1 text-xs font-medium text-ink-3">
        {t("settings.glossary.heardLabel")}
        <Input
          type="text"
          value={heard}
          onChange={(e) => setHeard(e.target.value)}
          onKeyDown={onKeyDown}
          placeholder={t("settings.glossary.heardPlaceholder")}
        />
      </label>
      <div className="flex justify-end gap-2">
        <Button variant="secondary" size="sm" onClick={onDone}>
          {t("settings.glossary.cancel")}
        </Button>
        <Button size="sm" onClick={save} disabled={!canSave}>
          {t("settings.glossary.save")}
        </Button>
      </div>
    </div>
  );
};

const EntryRow: React.FC<{
  entry: GlossaryEntry;
  onEdit: () => void;
}> = ({ entry, onEdit }) => {
  const { t } = useTranslation();
  const { refreshSettings } = useSettings();
  const heard = entry.heard ?? [];

  const remove = async () => {
    const result = await commands.deleteGlossaryEntry(entry.write);
    await refreshSettings();
    if (result.status !== "ok") {
      notify({ title: t("settings.glossary.errors.saveFailed") });
    }
  };

  return (
    <div className="flex items-start justify-between gap-3 px-4 py-3">
      <div className="min-w-0 flex flex-col gap-1">
        <div className="flex items-center gap-2 min-w-0">
          <span className="text-sm font-semibold break-words">
            {entry.write}
          </span>
          {entry.source === "learned" && (
            <span className="shrink-0 rounded-full bg-wash border border-line px-2 py-0.5 text-xs font-medium text-ink-2">
              {t("settings.glossary.learned")}
            </span>
          )}
        </div>
        <p className="text-sm text-ink-3 break-words">
          {heard.length > 0
            ? t("settings.glossary.heardAs", { heard: formatHeard(heard) })
            : t("settings.glossary.matchedBySound")}
        </p>
      </div>
      <div className="flex items-center shrink-0">
        <button
          type="button"
          onClick={onEdit}
          title={t("settings.glossary.edit", { word: entry.write })}
          aria-label={t("settings.glossary.edit", { word: entry.write })}
          className="p-1.5 rounded-md text-ink-3 hover:text-logo-primary transition-colors cursor-pointer"
        >
          <Pencil width={16} height={16} />
        </button>
        <button
          type="button"
          onClick={remove}
          title={t("settings.glossary.delete", { word: entry.write })}
          aria-label={t("settings.glossary.delete", { word: entry.write })}
          className="p-1.5 rounded-md text-ink-3 hover:text-logo-primary transition-colors cursor-pointer"
        >
          <Trash2 width={16} height={16} />
        </button>
      </div>
    </div>
  );
};

export const GlossarySettings: React.FC = () => {
  const { t } = useTranslation();
  const { settings, refreshSettings } = useSettings();
  const [adding, setAdding] = useState(false);
  // The spelling of the entry being edited.
  const [editing, setEditing] = useState<string | null>(null);

  // Words are also learned in History, which this page does not hear about.
  useEffect(() => {
    void refreshSettings();
  }, [refreshSettings]);

  // Newest first, so what was just learned is at the top.
  const entries = [...(settings?.glossary?.entries ?? [])].reverse();

  return (
    <div className="max-w-3xl w-full mx-auto space-y-6">
      <div className="space-y-2">
        <div className="px-4 flex items-center justify-between gap-3">
          <h2 className="text-xs font-medium text-ink-3 uppercase tracking-wide">
            {t("settings.glossary.title")}
          </h2>
          <Button
            variant="secondary"
            size="sm"
            className="flex items-center gap-2"
            onClick={() => {
              setEditing(null);
              setAdding(true);
            }}
            disabled={adding}
          >
            <Plus className="w-4 h-4" />
            <span>{t("settings.glossary.add")}</span>
          </Button>
        </div>
        <p className="px-4 text-sm text-ink-2">
          {t("settings.glossary.description")}
        </p>
        <div className="bg-background border border-line rounded-lg overflow-visible divide-y divide-line">
          {adding && <EntryForm onDone={() => setAdding(false)} />}
          {entries.length === 0 && !adding && (
            <div className="px-4 py-3 text-center text-ink-2">
              {t("settings.glossary.empty")}
            </div>
          )}
          {entries.map((entry) =>
            editing === entry.write ? (
              <EntryForm
                key={entry.write}
                entry={entry}
                onDone={() => setEditing(null)}
              />
            ) : (
              <EntryRow
                key={entry.write}
                entry={entry}
                onEdit={() => {
                  setAdding(false);
                  setEditing(entry.write);
                }}
              />
            ),
          )}
        </div>
      </div>
    </div>
  );
};
