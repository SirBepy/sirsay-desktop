import { create } from "zustand";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { commands } from "@/bindings";
import {
  canStartInstall,
  initialUpdateState,
  updateReducer,
  type UpdateEvent,
  type UpdateState,
} from "@/components/update-checker/updateState";

interface UpdateStore extends UpdateState {
  /** The raw manifest of the update on offer, for the portable installer link. */
  rawJson: Record<string, unknown> | null;
  /** Looks for a newer version. Never downloads or installs anything. */
  checkNow: (manual: boolean) => Promise<void>;
  /**
   * Downloads and installs the update on offer. Only ever called from a click,
   * and refused while a recording or meeting is in progress.
   */
  install: () => Promise<void>;
}

// The plugin's handle can't live in the store state (it isn't plain data).
let pending: Update | null = null;
let upToDateTimer: ReturnType<typeof setTimeout> | undefined;
// True from a click until its download and install call return; a second click
// in between must not start the installer twice.
let installing = false;

const UP_TO_DATE_SHOWN_MS = 3000;

export const useUpdateStore = create<UpdateStore>((set, get) => {
  const dispatch = (event: UpdateEvent) =>
    set((state) => updateReducer(state, event));

  // Whether this click has to stop: nothing to install, or a recording or
  // meeting is in progress (which is also shown to the user).
  const mustStop = async () => {
    const busy = await commands.isBusyForUpdate();
    if (canStartInstall(get(), busy)) return false;
    if (busy) dispatch({ type: "refused" });
    return true;
  };

  const downloadAndInstall = async (update: Update) => {
    try {
      if (get().phase === "available") {
        dispatch({ type: "downloadStarted" });
        let total = 0;
        let downloaded = 0;
        await update.download((event) => {
          if (event.event === "Started") {
            total = event.data.contentLength ?? 0;
            downloaded = 0;
          } else if (event.event === "Progress") {
            downloaded += event.data.chunkLength;
            dispatch({ type: "progress", downloaded, total });
          }
        });
        dispatch({ type: "downloaded" });
      }

      // A recording may have started while the download ran, and installing
      // closes the app. The download stays, and the next click installs it.
      if (await mustStop()) return;
      // On Windows the installer takes over and ends the app here. Nothing
      // relaunches it: the user reopens SirSay when they choose.
      await update.install();
      dispatch({ type: "installed" });
    } catch (error) {
      console.error("Failed to install update:", error);
      dispatch({ type: "downloadFailed" });
    }
  };

  return {
    ...initialUpdateState,
    rawJson: null,

    checkNow: async (manual) => {
      if (get().phase === "checking") return;
      dispatch({ type: "checkStarted" });
      // The reducer ignores a check while a download is under way.
      if (get().phase !== "checking") return;
      try {
        const update = await check();
        if (update) {
          pending = update;
          dispatch({ type: "found", version: update.version });
          set({ rawJson: update.rawJson });
        } else {
          pending = null;
          dispatch({ type: "none", manual });
          set({ rawJson: null });
          if (manual) {
            clearTimeout(upToDateTimer);
            upToDateTimer = setTimeout(
              () => dispatch({ type: "upToDateShown" }),
              UP_TO_DATE_SHOWN_MS,
            );
          }
        }
      } catch (error) {
        console.error("Failed to check for updates:", error);
        dispatch({ type: "checkFailed" });
      }
    },

    install: async () => {
      if (installing) return;
      installing = true;
      try {
        if (await mustStop()) return;
        const update = pending;
        if (!update) return;
        dispatch({ type: "installStarted" });
        await downloadAndInstall(update);
      } finally {
        installing = false;
      }
    },
  };
});
