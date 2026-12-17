import React from "react";
import { useTranslation } from "react-i18next";
import { useSettings } from "@/hooks/useSettings";
import { SettingsGroup } from "../../ui/SettingsGroup";
import { ToggleSwitch } from "../../ui/ToggleSwitch";
import { SnippetsSettings } from "./SnippetsSettings";

export const VoiceCommandsSettings: React.FC = () => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();

  return (
    <div className="max-w-3xl w-full mx-auto space-y-6">
      <SettingsGroup
        title={t("settings.voice.commandsTitle")}
        description={t("settings.voice.commandsDescription")}
      >
        <ToggleSwitch
          checked={getSetting("voice_line_breaks") ?? true}
          onChange={(enabled) => updateSetting("voice_line_breaks", enabled)}
          isUpdating={isUpdating("voice_line_breaks")}
          label={t("settings.voice.lineBreaks.title")}
          description={t("settings.voice.lineBreaks.description")}
          descriptionMode="inline"
          grouped={true}
        />
        <ToggleSwitch
          checked={getSetting("voice_press_enter") ?? true}
          onChange={(enabled) => updateSetting("voice_press_enter", enabled)}
          isUpdating={isUpdating("voice_press_enter")}
          label={t("settings.voice.pressEnter.title")}
          description={t("settings.voice.pressEnter.description")}
          descriptionMode="inline"
          grouped={true}
        />
        <ToggleSwitch
          checked={getSetting("voice_press_send") ?? false}
          onChange={(enabled) => updateSetting("voice_press_send", enabled)}
          isUpdating={isUpdating("voice_press_send")}
          label={t("settings.voice.pressSend.title")}
          description={t("settings.voice.pressSend.description")}
          descriptionMode="inline"
          grouped={true}
        />
      </SettingsGroup>
      <SnippetsSettings />
    </div>
  );
};
