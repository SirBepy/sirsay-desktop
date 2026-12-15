import React, { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { ProgressBar } from "../shared";
import { useSettings } from "../../hooks/useSettings";
import { useUpdateStore } from "../../stores/updateStore";
import { PortableUpdateDialog, useUpdateInstall } from "./useUpdateInstall";

interface UpdateCheckerProps {
  className?: string;
}

// The footer's update line. It looks for an update on its own, but only ever
// downloads or installs one after a click.
const UpdateChecker: React.FC<UpdateCheckerProps> = ({ className = "" }) => {
  const { t } = useTranslation();
  const { settings, isLoading, updateChecksLocked } = useSettings();
  // Wait for the lock state too (null = not loaded yet), otherwise the first
  // render could fire an update check before the lock is known.
  const settingsLoaded =
    !isLoading && settings !== null && updateChecksLocked !== null;
  const updateChecksEnabled =
    (settings?.update_checks_enabled ?? false) && updateChecksLocked === false;

  const { phase, progress, blocked } = useUpdateStore();
  const checkNow = useUpdateStore((s) => s.checkNow);
  const { startInstall, portableDialogProps } = useUpdateInstall();

  useEffect(() => {
    if (!settingsLoaded || !updateChecksEnabled) return;

    void checkNow(false);
    // The tray's "Check for updates" item.
    const unlisten = listen("check-for-updates", () => void checkNow(true));
    return () => {
      unlisten.then((fn) => fn());
    };
  }, [settingsLoaded, updateChecksEnabled, checkNow]);

  const statusText = () => {
    if (!updateChecksEnabled) return t("footer.updateCheckingDisabled");
    switch (phase) {
      case "downloading":
        return progress > 0 && progress < 100
          ? t("footer.downloading", {
              progress: progress.toString().padStart(3),
            })
          : progress === 100
            ? t("footer.installing")
            : t("footer.preparing");
      case "checking":
        return t("footer.checkingUpdates");
      case "upToDate":
        return t("footer.upToDate");
      case "available":
        return blocked
          ? t("footer.updateBlocked")
          : t("footer.updateAvailableShort");
      case "ready":
        return blocked ? t("footer.updateBlocked") : t("footer.updateReady");
      case "installed":
        return t("footer.updateInstalled");
      default:
        return t("footer.checkForUpdates");
    }
  };

  const action =
    !updateChecksEnabled || phase === "downloading" || phase === "checking"
      ? undefined
      : phase === "available" || phase === "ready"
        ? startInstall
        : phase === "idle"
          ? () => void checkNow(true)
          : undefined;

  const offered = phase === "available" || phase === "ready";

  return (
    <>
      <PortableUpdateDialog {...portableDialogProps} />
      <div className={`flex items-center gap-3 ${className}`}>
        {action ? (
          <button
            onClick={action}
            className={`transition-colors tabular-nums ${
              offered
                ? "text-logo-primary hover:text-logo-primary font-medium"
                : "text-ink-2 hover:text-text"
            }`}
          >
            {statusText()}
          </button>
        ) : (
          <span className="text-ink-2 tabular-nums">{statusText()}</span>
        )}

        {phase === "downloading" && progress > 0 && progress < 100 && (
          <ProgressBar
            progress={[{ id: "update", percentage: progress }]}
            size="large"
          />
        )}
      </div>
    </>
  );
};

export default UpdateChecker;
