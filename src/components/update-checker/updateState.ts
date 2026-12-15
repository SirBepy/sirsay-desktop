// What the update button knows, as plain data. The store feeds it events and
// the components only read it, so every rule about when an update may start
// lives here and can be tested without Tauri.

export type UpdatePhase =
  /** Nothing known, or no newer version. */
  | "idle"
  | "checking"
  /** A manual check found nothing newer; shows briefly. */
  | "upToDate"
  | "available"
  | "downloading"
  /** Downloaded, waiting for a click to install. */
  | "ready"
  /** Installed but the app is still running; the user restarts it. */
  | "installed";

export interface UpdateState {
  phase: UpdatePhase;
  version: string | null;
  /** 0 to 100, while downloading. */
  progress: number;
  /** An install was refused because a recording or meeting is in progress. */
  blocked: boolean;
  /** The last check or download failed. */
  failed: boolean;
}

export type UpdateEvent =
  | { type: "checkStarted" }
  | { type: "found"; version: string }
  | { type: "none"; manual: boolean }
  | { type: "checkFailed" }
  | { type: "upToDateShown" }
  | { type: "downloadStarted" }
  | { type: "progress"; downloaded: number; total: number }
  | { type: "downloaded" }
  | { type: "downloadFailed" }
  | { type: "installStarted" }
  | { type: "installed" }
  | { type: "refused" };

export const initialUpdateState: UpdateState = {
  phase: "idle",
  version: null,
  progress: 0,
  blocked: false,
  failed: false,
};

// A download or a finished install is never replaced by a later check.
const isLocked = (phase: UpdatePhase) =>
  phase === "downloading" || phase === "ready" || phase === "installed";

export function updateReducer(
  state: UpdateState,
  event: UpdateEvent,
): UpdateState {
  switch (event.type) {
    case "checkStarted":
      if (isLocked(state.phase) || state.phase === "checking") return state;
      return { ...state, phase: "checking", failed: false };
    case "found":
      if (isLocked(state.phase)) return state;
      return {
        ...initialUpdateState,
        phase: "available",
        version: event.version,
      };
    case "none":
      if (isLocked(state.phase)) return state;
      return {
        ...initialUpdateState,
        phase: event.manual ? "upToDate" : "idle",
      };
    case "checkFailed":
      if (isLocked(state.phase)) return state;
      return { ...initialUpdateState, failed: true };
    case "upToDateShown":
      return state.phase === "upToDate" ? { ...state, phase: "idle" } : state;
    case "downloadStarted":
      if (state.phase !== "available") return state;
      return {
        ...state,
        phase: "downloading",
        progress: 0,
        blocked: false,
        failed: false,
      };
    case "progress": {
      if (state.phase !== "downloading") return state;
      const percent =
        event.total > 0
          ? Math.round((event.downloaded / event.total) * 100)
          : 0;
      return { ...state, progress: Math.max(0, Math.min(percent, 100)) };
    }
    case "downloaded":
      if (state.phase !== "downloading") return state;
      return { ...state, phase: "ready", progress: 100 };
    case "downloadFailed":
      // A failed install of a finished download keeps it ready to retry.
      if (state.phase === "ready") return { ...state, failed: true };
      if (state.phase !== "downloading") return state;
      return { ...state, phase: "available", progress: 0, failed: true };
    case "installStarted":
      // A click that passed the busy check clears the last refusal or failure.
      if (state.phase !== "available" && state.phase !== "ready") return state;
      return { ...state, blocked: false, failed: false };
    case "installed":
      if (state.phase !== "ready") return state;
      return { ...state, phase: "installed", blocked: false, failed: false };
    case "refused":
      // Only an install that was about to start can be refused.
      if (state.phase !== "available" && state.phase !== "ready") return state;
      return { ...state, blocked: true };
  }
}

/**
 * Whether a click on the update button may start the download or the install:
 * only with an update to take, and never while a recording or meeting is in
 * progress, because installing closes the app.
 */
export function canStartInstall(state: UpdateState, busy: boolean): boolean {
  return (state.phase === "available" || state.phase === "ready") && !busy;
}
