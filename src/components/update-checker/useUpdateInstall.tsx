import React, { useState } from "react";
import { useTranslation } from "react-i18next";
import { openUrl } from "@tauri-apps/plugin-opener";
import { arch, platform } from "@tauri-apps/plugin-os";
import { commands } from "../../bindings";
import { useUpdateStore } from "../../stores/updateStore";
import {
  resolvePortableInstallerUrl,
  PORTABLE_RELEASES_URL,
} from "./portableInstaller";

/**
 * What the Update buttons (the footer's and the Settings one) do on a click:
 * a portable install can't update in place, so it opens the download page;
 * anything else goes to the store, which refuses while recording.
 */
export function useUpdateInstall() {
  const install = useUpdateStore((s) => s.install);
  const rawJson = useUpdateStore((s) => s.rawJson);
  const [showPortableDialog, setShowPortableDialog] = useState(false);

  const startInstall = async () => {
    if (await commands.isPortable()) {
      setShowPortableDialog(true);
      return;
    }
    await install();
  };

  const portableInstallerUrl = rawJson
    ? resolvePortableInstallerUrl(rawJson, platform(), arch())
    : PORTABLE_RELEASES_URL;

  return {
    startInstall,
    portableDialogProps: {
      open: showPortableDialog,
      installerUrl: portableInstallerUrl,
      onClose: () => setShowPortableDialog(false),
    },
  };
}

interface PortableUpdateDialogProps {
  open: boolean;
  installerUrl: string;
  onClose: () => void;
}

export const PortableUpdateDialog: React.FC<PortableUpdateDialogProps> = ({
  open,
  installerUrl,
  onClose,
}) => {
  const { t } = useTranslation();
  if (!open) return null;

  // When no installer could be resolved for this target the button falls back
  // to the releases index, so the dialog has to say "browse", not "download".
  const hasDirectInstaller = installerUrl !== PORTABLE_RELEASES_URL;

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
      <div className="bg-background border border-line rounded-lg p-6 max-w-md w-full mx-4 space-y-4">
        <h2 className="text-base font-semibold">
          {t("footer.portableUpdateTitle")}
        </h2>
        <p className="text-sm text-ink-2">
          {hasDirectInstaller
            ? t("footer.portableUpdateMessage")
            : t("footer.portableUpdateBrowseMessage")}
        </p>
        <div className="flex gap-2 justify-end">
          <button
            className="px-3 py-1.5 text-sm rounded border border-line hover:bg-wash transition-colors"
            onClick={onClose}
          >
            {t("common.close")}
          </button>
          <button
            className="px-3 py-1.5 text-sm rounded bg-logo-primary text-white hover:bg-logo-primary/80 transition-colors"
            onClick={() => {
              openUrl(installerUrl);
              onClose();
            }}
          >
            {hasDirectInstaller
              ? t("footer.portableUpdateButton")
              : t("footer.portableUpdateBrowseButton")}
          </button>
        </div>
      </div>
    </div>
  );
};
