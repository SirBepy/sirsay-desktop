import type { HistoryEntry } from "@/bindings";

/**
 * A cancelled take that was never transcribed: only its audio is kept, so
 * History offers to transcribe it. A cancelled take that already has text
 * (it finished transcribing before the cancel) reads as an ordinary entry.
 */
export const isUntranscribedCancel = (
  entry: Pick<HistoryEntry, "cancelled" | "transcription_text">,
): boolean => entry.cancelled && entry.transcription_text.trim().length === 0;
