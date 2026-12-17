import React, { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { commands } from "@/bindings";
import type { CloudCleanupProvider, CloudTestResult } from "@/bindings";
import { useSettings } from "@/hooks/useSettings";
import { Alert } from "../../ui/Alert";
import { Button } from "../../ui/Button";
import { Dropdown } from "../../ui/Dropdown";
import { Input } from "../../ui/Input";
import { SettingContainer } from "../../ui/SettingContainer";
import { SettingsGroup } from "../../ui/SettingsGroup";
import { ToggleSwitch } from "../../ui/ToggleSwitch";

type TestState = "idle" | "running" | CloudTestResult;

/**
 * The opt-in cloud cleanup. The API key is typed here once and handed to the
 * OS credential store; nothing on this page can read it back, and it is not
 * part of the settings.
 */
export const CloudCleanupSettings: React.FC = () => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();

  const enabled = getSetting("cloud_cleanup_enabled") ?? false;
  const provider = getSetting("cloud_cleanup_provider") ?? "anthropic";
  const savedBaseUrl = getSetting("cloud_cleanup_base_url") ?? "";
  const savedModel = getSetting("cloud_cleanup_model") ?? "";

  const [baseUrl, setBaseUrl] = useState(savedBaseUrl);
  const [model, setModel] = useState(savedModel);
  const [keyDraft, setKeyDraft] = useState("");
  const [hasKey, setHasKey] = useState(false);
  const [keyError, setKeyError] = useState<string | null>(null);
  const [test, setTest] = useState<TestState>("idle");

  useEffect(() => setBaseUrl(savedBaseUrl), [savedBaseUrl]);
  useEffect(() => setModel(savedModel), [savedModel]);
  useEffect(() => {
    commands.cloudCleanupHasKey().then(setHasKey);
  }, []);

  const saveKey = useCallback(async () => {
    setKeyError(null);
    const result = await commands.setCloudCleanupKey(keyDraft);
    if (result.status === "ok") {
      setKeyDraft("");
      setHasKey(true);
      setTest("idle");
    } else {
      setKeyError(
        result.error === "empty" || result.error === "invalid"
          ? t("settings.postProcessing.cloud.apiKey.invalid")
          : t("settings.postProcessing.cloud.apiKey.saveFailed"),
      );
    }
  }, [keyDraft, t]);

  const removeKey = useCallback(async () => {
    setKeyError(null);
    const result = await commands.clearCloudCleanupKey();
    if (result.status === "ok") {
      setHasKey(false);
      setTest("idle");
    } else {
      setKeyError(t("settings.postProcessing.cloud.apiKey.saveFailed"));
    }
  }, [t]);

  const runTest = useCallback(async () => {
    setTest("running");
    // The fields commit on blur; the test reads the saved values, so make
    // sure what is typed has been saved first.
    if (model.trim() !== savedModel) {
      await updateSetting("cloud_cleanup_model", model.trim());
    }
    if (provider === "openai_compatible" && baseUrl.trim() !== savedBaseUrl) {
      await updateSetting("cloud_cleanup_base_url", baseUrl.trim());
    }
    setTest(await commands.testCloudCleanup());
  }, [baseUrl, model, provider, savedBaseUrl, savedModel, updateSetting]);

  const testMessage =
    test === "idle" || test === "running"
      ? null
      : t(`settings.postProcessing.cloud.test.result.${test}`);

  return (
    <SettingsGroup
      title={t("settings.postProcessing.cloud.title")}
      description={t("settings.postProcessing.cloud.disclosure")}
    >
      <ToggleSwitch
        checked={enabled}
        onChange={(value) => updateSetting("cloud_cleanup_enabled", value)}
        isUpdating={isUpdating("cloud_cleanup_enabled")}
        label={t("settings.postProcessing.cloud.enable.title")}
        description={t("settings.postProcessing.cloud.enable.description")}
        descriptionMode="inline"
        grouped={true}
      />

      <SettingContainer
        title={t("settings.postProcessing.cloud.provider.title")}
        description={t("settings.postProcessing.cloud.provider.description")}
        descriptionMode="tooltip"
        layout="horizontal"
        grouped={true}
      >
        <Dropdown
          options={[
            {
              value: "anthropic",
              label: t("settings.postProcessing.cloud.provider.anthropic"),
            },
            {
              value: "openai_compatible",
              label: t("settings.postProcessing.cloud.provider.openai"),
            },
          ]}
          selectedValue={provider}
          onSelect={(value) =>
            updateSetting(
              "cloud_cleanup_provider",
              value as CloudCleanupProvider,
            )
          }
          disabled={isUpdating("cloud_cleanup_provider")}
        />
      </SettingContainer>

      {provider === "openai_compatible" && (
        <SettingContainer
          title={t("settings.postProcessing.cloud.baseUrl.title")}
          description={t("settings.postProcessing.cloud.baseUrl.description")}
          descriptionMode="tooltip"
          layout="horizontal"
          grouped={true}
        >
          <Input
            type="text"
            value={baseUrl}
            onChange={(event) => setBaseUrl(event.target.value)}
            onBlur={() => {
              if (baseUrl.trim() !== savedBaseUrl) {
                updateSetting("cloud_cleanup_base_url", baseUrl.trim());
              }
            }}
            placeholder={t("settings.postProcessing.cloud.baseUrl.placeholder")}
            variant="compact"
            className="min-w-[320px]"
          />
        </SettingContainer>
      )}

      <SettingContainer
        title={t("settings.postProcessing.cloud.model.title")}
        description={t("settings.postProcessing.cloud.model.description")}
        descriptionMode="tooltip"
        layout="horizontal"
        grouped={true}
      >
        <Input
          type="text"
          value={model}
          onChange={(event) => setModel(event.target.value)}
          onBlur={() => {
            if (model.trim() !== savedModel) {
              updateSetting("cloud_cleanup_model", model.trim());
            }
          }}
          placeholder={
            provider === "anthropic"
              ? t("settings.postProcessing.cloud.model.placeholderAnthropic")
              : t("settings.postProcessing.cloud.model.placeholderOpenai")
          }
          variant="compact"
          className="min-w-[320px]"
        />
      </SettingContainer>

      <SettingContainer
        title={t("settings.postProcessing.cloud.apiKey.title")}
        description={t("settings.postProcessing.cloud.apiKey.description")}
        descriptionMode="tooltip"
        layout="stacked"
        grouped={true}
      >
        <div className="space-y-2">
          <p className="text-sm text-ink-2">
            {hasKey
              ? t("settings.postProcessing.cloud.apiKey.saved")
              : t("settings.postProcessing.cloud.apiKey.notSaved")}
          </p>
          <div className="flex items-center gap-2">
            <Input
              type="password"
              value={keyDraft}
              onChange={(event) => setKeyDraft(event.target.value)}
              placeholder={t(
                "settings.postProcessing.cloud.apiKey.placeholder",
              )}
              variant="compact"
              autoComplete="off"
              spellCheck={false}
              className="flex-1 min-w-[320px]"
            />
            <Button
              onClick={saveKey}
              variant="primary"
              size="md"
              disabled={keyDraft.trim() === ""}
            >
              {t("settings.postProcessing.cloud.apiKey.save")}
            </Button>
            {hasKey && (
              <Button onClick={removeKey} variant="secondary" size="md">
                {t("settings.postProcessing.cloud.apiKey.remove")}
              </Button>
            )}
          </div>
          {keyError && <Alert variant="error">{keyError}</Alert>}
        </div>
      </SettingContainer>

      <SettingContainer
        title={t("settings.postProcessing.cloud.test.title")}
        description={t("settings.postProcessing.cloud.test.description")}
        descriptionMode="tooltip"
        layout="stacked"
        grouped={true}
      >
        <div className="space-y-2">
          <Button
            onClick={runTest}
            variant="secondary"
            size="md"
            disabled={test === "running"}
          >
            {test === "running"
              ? t("settings.postProcessing.cloud.test.running")
              : t("settings.postProcessing.cloud.test.button")}
          </Button>
          {testMessage && (
            <Alert variant={test === "ok" ? "success" : "error"}>
              {testMessage}
            </Alert>
          )}
        </div>
      </SettingContainer>
    </SettingsGroup>
  );
};
