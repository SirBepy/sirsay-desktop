import React from "react";
import { useTranslation } from "react-i18next";
import { SettingContainer } from "../../ui/SettingContainer";
import { Button } from "../../ui/Button";
import { useSettings } from "../../../hooks/useSettings";
import { useUpdateStore } from "../../../stores/updateStore";
import {
  PortableUpdateDialog,
  useUpdateInstall,
} from "../../update-checker/useUpdateInstall";

// The Settings side of updating: check on a click, and install only on a
// click. SirSay never updates, or closes, by itself.
export const UpdateSetting: React.FC = () => {
  const { t } = useTranslation();
  const { settings, updateChecksLocked } = useSettings();
  const enabled =
    (settings?.update_checks_enabled ?? false) && updateChecksLocked === false;

  const { phase, version, progress, blocked, failed } = useUpdateStore();
  const checkNow = useUpdateStore((s) => s.checkNow);
  const { startInstall, portableDialogProps } = useUpdateInstall();

  const v = version ?? "";
  const status = (() => {
    if (!enabled) return t("settings.about.updates.disabled");
    if (blocked) return t("settings.about.updates.blocked");
    if (failed) return t("settings.about.updates.failed");
    switch (phase) {
      case "upToDate":
        return t("settings.about.updates.upToDate");
      case "available":
        return t("settings.about.updates.available", { version: v });
      case "downloading":
        return t("settings.about.updates.downloading", { progress });
      case "ready":
        return t("settings.about.updates.ready", { version: v });
      case "installed":
        return t("settings.about.updates.installed");
      default:
        return "";
    }
  })();

  const button = (() => {
    switch (phase) {
      case "available":
        return (
          <Button
            variant="primary"
            size="md"
            onClick={() => void startInstall()}
          >
            {t("settings.about.updates.install", { version: v })}
          </Button>
        );
      case "ready":
        return (
          <Button
            variant="primary"
            size="md"
            onClick={() => void startInstall()}
          >
            {t("settings.about.updates.installNow")}
          </Button>
        );
      case "downloading":
      case "installed":
        return null;
      default:
        return (
          <Button
            variant="secondary"
            size="md"
            disabled={!enabled || phase === "checking"}
            onClick={() => void checkNow(true)}
          >
            {phase === "checking"
              ? t("settings.about.updates.checking")
              : t("settings.about.updates.check")}
          </Button>
        );
    }
  })();

  return (
    <>
      <PortableUpdateDialog {...portableDialogProps} />
      <SettingContainer
        title={t("settings.about.updates.title")}
        description={t("settings.about.updates.description")}
        grouped={true}
      >
        <div className="flex items-center gap-3">
          {status && (
            <span
              className={`text-sm ${blocked || failed ? "text-warning" : "text-ink-2"}`}
              role="status"
            >
              {status}
            </span>
          )}
          {button}
        </div>
      </SettingContainer>
    </>
  );
};
