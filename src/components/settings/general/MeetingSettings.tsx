import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { commands, events, type MeetingState } from "@/bindings";
import { notify } from "@/stores/noticeStore";
import { useSettings } from "../../../hooks/useSettings";
import { Button } from "../../ui/Button";
import { SettingContainer } from "../../ui/SettingContainer";
import { SettingsGroup } from "../../ui/SettingsGroup";
import { ToggleSwitch } from "../../ui/ToggleSwitch";
import { ShortcutInput } from "../ShortcutInput";

const clock = (totalSeconds: number) => {
  const s = Math.max(0, totalSeconds);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(Math.floor(s / 3600))}:${pad(Math.floor((s % 3600) / 60))}:${pad(s % 60)}`;
};

/** Whether a meeting is recording, kept in step with the backend. */
const useMeetingState = () => {
  const [state, setState] = useState<MeetingState>({
    active: false,
    started_at_ms: 0,
    system_audio: false,
  });

  useEffect(() => {
    let cancelled = false;
    commands.getMeetingState().then((initial) => {
      if (!cancelled) setState(initial);
    });
    const unlisten = events.meetingState.listen((event) => {
      setState(event.payload);
    });
    return () => {
      cancelled = true;
      unlisten.then((fn) => fn());
    };
  }, []);

  return state;
};

export const MeetingSettings: React.FC = () => {
  const { t } = useTranslation();
  const meeting = useMeetingState();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const systemAudio = getSetting("meeting_system_audio") ?? true;
  const [busy, setBusy] = useState(false);
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (!meeting.active) return;
    setNow(Date.now());
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [meeting.active]);

  const toggle = async () => {
    setBusy(true);
    try {
      const result = meeting.active
        ? await commands.stopMeeting()
        : await commands.startMeeting();
      if (result.status !== "ok") {
        notify({
          title: t("settings.meeting.failed"),
          detail: String(result.error),
        });
      }
    } catch (error) {
      console.error("Meeting toggle failed:", error);
      notify({ title: t("settings.meeting.failed") });
    } finally {
      setBusy(false);
    }
  };

  const openFolder = async () => {
    const result = await commands.openMeetingsFolder();
    if (result.status !== "ok") {
      notify({ title: t("settings.meeting.openFolderFailed") });
    }
  };

  const elapsed = meeting.active
    ? Math.floor((now - meeting.started_at_ms) / 1000)
    : 0;

  return (
    <SettingsGroup title={t("settings.meeting.title")}>
      <ShortcutInput shortcutId="meeting" grouped={true} />
      <SettingContainer
        title={t("settings.meeting.record.title")}
        description={t("settings.meeting.record.description")}
        grouped={true}
      >
        <div className="flex items-center gap-3">
          {meeting.active && (
            <span className="text-sm tabular-nums text-text/70">
              {clock(elapsed)}
              {/* The track is asked for but missing: say so, so a meeting is
                  not trusted to hold the other side when it does not. */}
              {meeting.system_audio
                ? ` · ${t("settings.meeting.systemAudio.recording")}`
                : systemAudio
                  ? ` · ${t("settings.meeting.systemAudio.unavailable")}`
                  : ""}
            </span>
          )}
          <Button
            variant={meeting.active ? "danger" : "primary"}
            size="md"
            onClick={toggle}
            disabled={busy}
          >
            {meeting.active
              ? t("settings.meeting.stop")
              : t("settings.meeting.start")}
          </Button>
        </div>
      </SettingContainer>
      <ToggleSwitch
        checked={systemAudio}
        onChange={(enabled) => updateSetting("meeting_system_audio", enabled)}
        isUpdating={isUpdating("meeting_system_audio")}
        label={t("settings.meeting.systemAudio.label")}
        description={t("settings.meeting.systemAudio.description")}
        descriptionMode="tooltip"
        grouped={true}
      />
      <SettingContainer
        title={t("settings.meeting.folder.title")}
        description={t("settings.meeting.folder.description")}
        grouped={true}
      >
        <Button variant="secondary" size="md" onClick={openFolder}>
          {t("settings.meeting.folder.open")}
        </Button>
      </SettingContainer>
    </SettingsGroup>
  );
};
