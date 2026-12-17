import React, { useCallback, useEffect, useState } from "react";
import { Pencil, Plus, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";
import { commands, type Snippet } from "@/bindings";
import { isComposingKeyEvent } from "@/lib/utils/keyboard";
import { notify } from "@/stores/noticeStore";
import { Button } from "../../ui/Button";
import { Input } from "../../ui/Input";
import { Textarea } from "../../ui/Textarea";

const KNOWN_ERRORS = [
  "empty",
  "too_long",
  "too_many",
  "invalid",
  "duplicate",
  "not_found",
];

interface SnippetFormProps {
  /** The snippet being edited; absent when adding. */
  snippet?: Snippet;
  onSaved: () => void;
  onCancel: () => void;
}

const SnippetForm: React.FC<SnippetFormProps> = ({
  snippet,
  onSaved,
  onCancel,
}) => {
  const { t } = useTranslation();
  const [trigger, setTrigger] = useState(snippet?.trigger ?? "");
  const [expansion, setExpansion] = useState(snippet?.expansion ?? "");
  const [saving, setSaving] = useState(false);
  const canSave =
    trigger.trim().length > 0 && expansion.trim().length > 0 && !saving;

  const save = async () => {
    if (!canSave) return;
    setSaving(true);
    try {
      const result = await commands.saveSnippet(snippet?.trigger ?? null, {
        trigger: trigger.trim(),
        expansion,
      });
      if (result.status === "ok") {
        onSaved();
        return;
      }
      notify({
        title: KNOWN_ERRORS.includes(result.error)
          ? t(`settings.voice.snippets.errors.${result.error}`, {
              trigger: trigger.trim(),
            })
          : t("settings.voice.snippets.errors.saveFailed"),
      });
    } catch (error) {
      console.error("Failed to save snippet:", error);
      notify({ title: t("settings.voice.snippets.errors.saveFailed") });
    } finally {
      setSaving(false);
    }
  };

  // Enter in the expansion is a new line; Ctrl or Cmd with Enter saves.
  const onKeyDown = (e: React.KeyboardEvent, multiline: boolean) => {
    if (isComposingKeyEvent(e.nativeEvent)) return;
    if (e.key === "Enter" && (!multiline || e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      void save();
    } else if (e.key === "Escape") {
      onCancel();
    }
  };

  return (
    <div className="flex flex-col gap-3 px-4 py-3">
      <label className="flex flex-col gap-1 text-xs font-medium text-ink-3">
        {t("settings.voice.snippets.triggerLabel")}
        <Input
          autoFocus
          type="text"
          value={trigger}
          onChange={(e) => setTrigger(e.target.value)}
          onKeyDown={(e) => onKeyDown(e, false)}
          placeholder={t("settings.voice.snippets.triggerPlaceholder")}
          maxLength={80}
        />
      </label>
      <label className="flex flex-col gap-1 text-xs font-medium text-ink-3">
        {t("settings.voice.snippets.expansionLabel")}
        <Textarea
          variant="compact"
          value={expansion}
          onChange={(e) => setExpansion(e.target.value)}
          onKeyDown={(e) => onKeyDown(e, true)}
          placeholder={t("settings.voice.snippets.expansionPlaceholder")}
          maxLength={5000}
        />
      </label>
      <div className="flex justify-end gap-2">
        <Button variant="secondary" size="sm" onClick={onCancel}>
          {t("settings.voice.snippets.cancel")}
        </Button>
        <Button size="sm" onClick={save} disabled={!canSave}>
          {t("settings.voice.snippets.save")}
        </Button>
      </div>
    </div>
  );
};

const SnippetRow: React.FC<{
  snippet: Snippet;
  onEdit: () => void;
  onDeleted: () => void;
}> = ({ snippet, onEdit, onDeleted }) => {
  const { t } = useTranslation();

  const remove = async () => {
    const result = await commands.deleteSnippet(snippet.trigger);
    if (result.status !== "ok") {
      notify({ title: t("settings.voice.snippets.errors.saveFailed") });
    }
    onDeleted();
  };

  return (
    <div className="flex items-start justify-between gap-3 px-4 py-3">
      <div className="min-w-0 flex flex-col gap-1">
        <span className="text-sm font-semibold break-words">
          {snippet.trigger}
        </span>
        <p className="text-sm text-ink-3 whitespace-pre-wrap break-words line-clamp-4">
          {snippet.expansion}
        </p>
      </div>
      <div className="flex items-center shrink-0">
        <button
          type="button"
          onClick={onEdit}
          title={t("settings.voice.snippets.edit", {
            trigger: snippet.trigger,
          })}
          aria-label={t("settings.voice.snippets.edit", {
            trigger: snippet.trigger,
          })}
          className="p-1.5 rounded-md text-ink-3 hover:text-logo-primary transition-colors cursor-pointer"
        >
          <Pencil width={16} height={16} />
        </button>
        <button
          type="button"
          onClick={remove}
          title={t("settings.voice.snippets.delete", {
            trigger: snippet.trigger,
          })}
          aria-label={t("settings.voice.snippets.delete", {
            trigger: snippet.trigger,
          })}
          className="p-1.5 rounded-md text-ink-3 hover:text-logo-primary transition-colors cursor-pointer"
        >
          <Trash2 width={16} height={16} />
        </button>
      </div>
    </div>
  );
};

export const SnippetsSettings: React.FC = () => {
  const { t } = useTranslation();
  const [snippets, setSnippets] = useState<Snippet[]>([]);
  const [adding, setAdding] = useState(false);
  // The trigger of the snippet being edited.
  const [editing, setEditing] = useState<string | null>(null);

  const load = useCallback(async () => {
    const result = await commands.getSnippets();
    if (result.status === "ok") {
      setSnippets(result.data.entries ?? []);
    } else {
      notify({ title: t("settings.voice.snippets.errors.loadFailed") });
    }
  }, [t]);

  useEffect(() => {
    void load();
  }, [load]);

  // Newest first, so what was just added is at the top.
  const shown = [...snippets].reverse();

  return (
    <div className="space-y-2">
      <div className="px-4 flex items-center justify-between gap-3">
        <h2 className="text-xs font-medium text-ink-3 uppercase tracking-wide">
          {t("settings.voice.snippets.title")}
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
          <span>{t("settings.voice.snippets.add")}</span>
        </Button>
      </div>
      <p className="px-4 text-sm text-ink-2">
        {t("settings.voice.snippets.description")}
      </p>
      <div className="bg-background border border-line rounded-lg overflow-visible divide-y divide-line">
        {adding && (
          <SnippetForm
            onSaved={() => {
              setAdding(false);
              void load();
            }}
            onCancel={() => setAdding(false)}
          />
        )}
        {shown.length === 0 && !adding && (
          <div className="px-4 py-3 text-center text-ink-2">
            {t("settings.voice.snippets.empty")}
          </div>
        )}
        {shown.map((snippet) =>
          editing === snippet.trigger ? (
            <SnippetForm
              key={snippet.trigger}
              snippet={snippet}
              onSaved={() => {
                setEditing(null);
                void load();
              }}
              onCancel={() => setEditing(null)}
            />
          ) : (
            <SnippetRow
              key={snippet.trigger}
              snippet={snippet}
              onEdit={() => {
                setAdding(false);
                setEditing(snippet.trigger);
              }}
              onDeleted={() => void load()}
            />
          ),
        )}
      </div>
    </div>
  );
};
