import React from "react";
import { useTranslation } from "react-i18next";
import { commands } from "@/bindings";
import { Button } from "../../ui/Button";
import { SettingContainer } from "../../ui/SettingContainer";
import { SettingsGroup } from "../../ui/SettingsGroup";
import { ShortcutInput } from "../ShortcutInput";

export const FixLastSettings: React.FC = () => {
  const { t } = useTranslation();

  return (
    <SettingsGroup title={t("settings.fixLast.title")}>
      <ShortcutInput shortcutId="fix_last" grouped={true} />
      <SettingContainer
        title={t("settings.fixLast.open.title")}
        description={t("settings.fixLast.open.description")}
        grouped={true}
      >
        <Button
          variant="secondary"
          size="md"
          onClick={() => void commands.openFixLastWindow()}
        >
          {t("settings.fixLast.open.button")}
        </Button>
      </SettingContainer>
    </SettingsGroup>
  );
};
