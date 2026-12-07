import React from "react";
import { useTranslation } from "react-i18next";
import { ToggleSwitch } from "../ui/ToggleSwitch";
import { useSettings } from "../../hooks/useSettings";

interface AllowEmDashesProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
}

export const AllowEmDashes: React.FC<AllowEmDashesProps> = React.memo(
  ({ descriptionMode = "tooltip", grouped = false }) => {
    const { t } = useTranslation();
    const { getSetting, updateSetting, isUpdating } = useSettings();
    const allowed = getSetting("allow_em_dashes") ?? false;

    return (
      <ToggleSwitch
        checked={allowed}
        onChange={(nextAllowed) =>
          updateSetting("allow_em_dashes", nextAllowed)
        }
        isUpdating={isUpdating("allow_em_dashes")}
        label={t("settings.advanced.emDashes.title")}
        description={t("settings.advanced.emDashes.description")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      />
    );
  },
);
