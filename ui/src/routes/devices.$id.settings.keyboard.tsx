import { useCallback, useEffect } from "react";
import { useTranslation } from "react-i18next";

import { useSettingsStore } from "@/hooks/stores";
import useKeyboardLayout, { joinLayoutId } from "@/hooks/useKeyboardLayout";
import { request } from "@/hooks/useKvmClient";
import { useProperty } from "@/hooks/useProperty";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { SettingsPageHeader } from "@components/SettingsPageheader";
import { SettingsSectionHeader } from "@/components/SettingsSectionHeader";
import { Checkbox } from "@/components/Checkbox";
import { SelectMenuBasic } from "@/components/SelectMenuBasic";
import {
  detectKeyboardPlatform,
  keyRemapForPlatform,
  normalizeKeyRemap,
  REMAPPABLE_MODIFIERS,
  type KeyRemapPreset,
  type RemappableModifier,
} from "@/lib/keyboardRemap";
import notifications from "@/notifications";

import { SettingsItem } from "./devices.$id.settings";

export default function SettingsKeyboardRoute() {
  const { t } = useTranslation();
  const { setKeyboardLayout } = useSettingsStore();
  const { showPressedKeys, setShowPressedKeys } = useSettingsStore();
  const {
    selectedKeyboard,
    platform: targetSystem,
    keyboardOptions,
    platformOptions,
  } = useKeyboardLayout();
  const { navigateTo } = useDeviceUiNavigation();
  const keyRemap = normalizeKeyRemap(useSettingsStore(state => state.keyRemap));
  const setKeyRemap = useSettingsStore(state => state.setKeyRemap);
  const keyRemapPreset = useSettingsStore(state => state.keyRemapPreset);
  const setKeyRemapPreset = useSettingsStore(state => state.setKeyRemapPreset);
  const platform = detectKeyboardPlatform(navigator.platform, navigator.userAgent);
  const sourceLabels = {
    control: platform === "mac" ? "MacControl" : "Control",
    alt: platform === "mac" ? "Option" : "Alt",
    meta:
      platform === "mac"
        ? "Command"
        : platform === "windows"
          ? "Windows"
          : platform === "linux"
            ? "Super"
            : "Meta",
  };
  const sources: readonly RemappableModifier[] =
    platform === "mac" ? ["meta", "control", "alt"] : REMAPPABLE_MODIFIERS;
  const targetOptions = REMAPPABLE_MODIFIERS.map(value => ({
    value,
    label: t(`SettingsKeyboard.KeyRemap.Targets.${value}`),
  }));
  const presetOptions = [
    { value: "pc", label: t("SettingsKeyboard.KeyRemap.Presets.WindowsLinux") },
    { value: "mac", label: t("SettingsKeyboard.KeyRemap.Presets.MacOS") },
    { value: "custom", label: t("SettingsKeyboard.KeyRemap.Presets.Custom") },
  ];

  // Refresh an active preset when its definition or the local platform changes.
  // Manual mappings select Custom and are left alone.
  useEffect(() => {
    if (keyRemapPreset !== "pc" && keyRemapPreset !== "mac") return;
    const expected = keyRemapForPlatform(platform, keyRemapPreset);
    if (
      keyRemap.control !== expected.control ||
      keyRemap.alt !== expected.alt ||
      keyRemap.meta !== expected.meta
    ) {
      setKeyRemapPreset(keyRemapPreset, expected);
    }
  }, [keyRemapPreset, platform, keyRemap.control, keyRemap.alt, keyRemap.meta, setKeyRemapPreset]);

  // `Property.keyboard_layout` is config-backed on the server (arrives in
  // the on-connect burst, empty = client default). The browser-local
  // layout stays the fallback for a device that predates the property.
  const keyboardLayout = useProperty("keyboardLayout");

  useEffect(() => {
    const isoCode = keyboardLayout?.layout;
    if (isoCode && isoCode.length > 0) setKeyboardLayout(isoCode);
  }, [keyboardLayout, setKeyboardLayout]);

  // The layout (locale) and the target system are one device property:
  // `de-DE` (Windows), `de-DE-linux`, `de-DE-mac`.
  const applyKeyboardLayout = useCallback(
    async (id: string) => {
      // A direct `set_property` rather than `setProperty`'s read-modify-
      // write: `KeyboardLayout` has a single field, so the message is
      // whole either way, and this also works against a server that has
      // never pushed the property.
      const outcome = await request({
        case: "setProperty",
        value: { prop: { case: "keyboardLayout", value: { layout: id } } },
      });
      if (outcome.ok) {
        notifications.success(t("SettingsKeyboard.LayoutSetSuccess"));
      }
      // The layout also drives this browser's paste/typing table, so it
      // is applied locally regardless of whether the device stored it.
      setKeyboardLayout(id);
    },
    [setKeyboardLayout, t],
  );

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsKeyboard.Title")}
        description={t("SettingsKeyboard.Description")}
      />

      <div className="space-y-4">
        <SettingsItem
          title={t("SettingsKeyboard.PasteText.Title")}
          description={t("SettingsKeyboard.PasteText.Description")}
        >
          <SelectMenuBasic
            size="SM"
            label=""
            fullWidth
            value={selectedKeyboard.isoCode}
            onChange={e => void applyKeyboardLayout(joinLayoutId(e.target.value, targetSystem))}
            options={keyboardOptions}
          />
        </SettingsItem>
        <SettingsItem
          title={t("SettingsKeyboard.TargetSystem.Title")}
          description={t("SettingsKeyboard.TargetSystem.Description")}
        >
          <SelectMenuBasic
            size="SM"
            label=""
            ariaLabel={t("SettingsKeyboard.TargetSystem.Title")}
            value={targetSystem}
            onChange={e =>
              void applyKeyboardLayout(joinLayoutId(selectedKeyboard.isoCode, e.target.value))
            }
            options={platformOptions}
          />
        </SettingsItem>
        <p className="text-xs text-slate-600 dark:text-slate-400">
          {t("SettingsKeyboard.PasteText.Help")}
        </p>
      </div>

      <div className="space-y-4">
        <SettingsItem
          title={t("SettingsKeyboard.ShowPressedKeys.Title")}
          description={t("SettingsKeyboard.ShowPressedKeys.Description")}
        >
          <Checkbox
            checked={showPressedKeys}
            onChange={e => setShowPressedKeys(e.target.checked)}
          />
        </SettingsItem>
      </div>

      <section aria-labelledby="keyboard-remap-title" className="space-y-3">
        <SettingsSectionHeader
          title={<span id="keyboard-remap-title">{t("SettingsKeyboard.KeyRemap.Title")}</span>}
          description={t("SettingsKeyboard.KeyRemap.Description")}
        />
        <SettingsItem
          title={t("SettingsKeyboard.KeyRemap.TargetPlatform")}
          description={t("SettingsKeyboard.KeyRemap.PresetDescription")}
          className="flex-wrap gap-y-2"
        >
          <SelectMenuBasic
            size="SM"
            className="max-w-full [&_select]:min-w-0"
            ariaLabel={t("SettingsKeyboard.KeyRemap.TargetPlatform")}
            value={
              presetOptions.some(option => option.value === keyRemapPreset)
                ? keyRemapPreset
                : "custom"
            }
            options={presetOptions}
            onChange={event => {
              const preset = event.target.value as KeyRemapPreset;
              setKeyRemapPreset(
                preset,
                preset === "custom" ? keyRemap : keyRemapForPlatform(platform, preset),
              );
            }}
          />
        </SettingsItem>
        {sources.map(source => {
          const label = t(`SettingsKeyboard.KeyRemap.Keys.${sourceLabels[source]}`);
          return (
            <SettingsItem
              key={source}
              title={label}
              description={null}
              className="flex-wrap gap-y-2"
            >
              <SelectMenuBasic
                size="SM"
                className="max-w-full [&_select]:min-w-0"
                ariaLabel={t("SettingsKeyboard.KeyRemap.RemapKey", { key: label })}
                value={keyRemap[source]}
                options={targetOptions}
                onChange={event => setKeyRemap(source, event.target.value as RemappableModifier)}
              />
            </SettingsItem>
          );
        })}
      </section>

      <div className="h-px w-full bg-slate-800/10 dark:bg-slate-300/20" />

      <p className="text-xs text-slate-600 dark:text-slate-400">
        {t("SettingsKeyboard.UsbHint")}{" "}
        <button
          type="button"
          className="font-medium text-blue-700 hover:underline dark:text-blue-400"
          onClick={() => navigateTo("/settings/hardware#usb")}
        >
          {t("SettingsKeyboard.UsbLink")}
        </button>
      </p>
    </div>
  );
}
