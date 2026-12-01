import { useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowUpDown, Touchpad } from "lucide-react";
import { LuMouse, LuSquareDashedMousePointer } from "react-icons/lu";

import { Checkbox } from "@/components/Checkbox";
import InputField from "@/components/InputField";
import { OptionCard } from "@/components/OptionCard";
import {
  effectiveScrollMode,
  MAX_SCROLL_SENSITIVITY,
  MIN_SCROLL_SENSITIVITY,
  normalizeScrollSensitivity,
} from "@/lib/wheel";
import {
  clampRelativeMouseSensitivity,
  MIN_RELATIVE_MOUSE_SENSITIVITY,
  MAX_RELATIVE_MOUSE_SENSITIVITY,
  useSettingsStore,
} from "@/hooks/stores";
import { useProperty } from "@/hooks/useProperty";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { MouseJiggler } from "@components/MouseJiggler";
import { SettingsPageHeader } from "@components/SettingsPageheader";

import { SettingsItem } from "./devices.$id.settings";

export default function SettingsMouseRoute() {
  const { t } = useTranslation();
  const {
    isCursorHidden,
    setCursorVisibility,
    mouseMode,
    setMouseMode,
    scrollMode,
    setScrollMode,
    scrollSensitivity,
    setScrollSensitivity,
    relativeMouseSensitivity,
    setRelativeMouseSensitivity,
  } = useSettingsStore();
  const { navigateTo } = useDeviceUiNavigation();
  // A mode sends to its USB function; one that is off reaches nothing.
  // Until the first push both count as on.
  const usbConfig = useProperty("usbConfig");
  const available = {
    absolute: usbConfig?.absoluteMouse ?? true,
    relative: usbConfig?.relativeMouse ?? true,
  };
  const normalizedRelativeMouseSensitivity =
    clampRelativeMouseSensitivity(relativeMouseSensitivity);
  const activeScrollMode = effectiveScrollMode(mouseMode, scrollMode);

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsMouse.Title")}
        description={t("SettingsMouse.Description")}
      />

      <div className="space-y-4">
        <SettingsItem
          title={t("SettingsMouse.HideCursor.Title")}
          description={t("SettingsMouse.HideCursor.Description")}
        >
          <Checkbox
            checked={isCursorHidden}
            onChange={e => setCursorVisibility(e.target.checked)}
          />
        </SettingsItem>

        <div className="space-y-4">
          <SettingsItem
            title={t("SettingsMouse.Modes.Title")}
            description={t("SettingsMouse.Modes.Description")}
          />
          <div className="grid grid-cols-2 gap-2">
            <OptionCard
              icon={
                <LuSquareDashedMousePointer
                  className="size-6"
                  role="img"
                  aria-label={t("SettingsMouse.Modes.Absolute.Alt")}
                />
              }
              title={t("SettingsMouse.Modes.Absolute.Title")}
              description={
                available.absolute
                  ? t("SettingsMouse.Modes.Absolute.Description")
                  : t("SettingsMouse.Modes.OffInUsb")
              }
              selected={mouseMode === "absolute"}
              disabled={!available.absolute}
              onSelect={() => setMouseMode("absolute")}
            />
            <OptionCard
              icon={
                <LuMouse
                  className="size-6"
                  role="img"
                  aria-label={t("SettingsMouse.Modes.Relative.Alt")}
                />
              }
              title={t("SettingsMouse.Modes.Relative.Title")}
              description={
                available.relative
                  ? t("SettingsMouse.Modes.Relative.Description")
                  : t("SettingsMouse.Modes.OffInUsb")
              }
              selected={mouseMode === "relative"}
              disabled={!available.relative}
              onSelect={() => setMouseMode("relative")}
            />
          </div>
        </div>

        {mouseMode === "relative" && (
          <SettingsItem
            title={t("SettingsMouse.RelativeSensitivity.Title")}
            description={t("SettingsMouse.RelativeSensitivity.Description", {
              min: MIN_RELATIVE_MOUSE_SENSITIVITY,
              max: MAX_RELATIVE_MOUSE_SENSITIVITY,
            })}
          >
            <SensitivityInput
              label={t("SettingsMouse.RelativeSensitivity.Title")}
              min={MIN_RELATIVE_MOUSE_SENSITIVITY}
              max={MAX_RELATIVE_MOUSE_SENSITIVITY}
              value={normalizedRelativeMouseSensitivity}
              onChange={setRelativeMouseSensitivity}
            />
          </SettingsItem>
        )}

        <div className="space-y-4">
          <SettingsItem
            title={t("SettingsMouse.ScrollMode.Title")}
            description={t(
              mouseMode === "relative"
                ? "SettingsMouse.ScrollMode.RelativeDescription"
                : "SettingsMouse.ScrollMode.Description",
            )}
          />
          <div className="grid grid-cols-2 gap-2">
            {(
              [
                { mode: "traditional", label: "Traditional", icon: ArrowUpDown },
                { mode: "high-precision", label: "HighPrecision", icon: Touchpad },
              ] as const
            ).map(({ mode, label, icon: Icon }) => (
              <OptionCard
                key={mode}
                icon={<Icon className="h-6 w-6 text-black dark:text-white" aria-hidden="true" />}
                title={t(`SettingsMouse.ScrollMode.${label}`)}
                description={t(`SettingsMouse.ScrollMode.${label}Description`)}
                selected={activeScrollMode === mode}
                disabled={mouseMode === "relative" && mode === "high-precision"}
                onSelect={() => setScrollMode(mode)}
              />
            ))}
          </div>
          <SettingsItem
            title={t("SettingsMouse.ScrollSensitivity.Title")}
            description={t("SettingsMouse.ScrollSensitivity.Description", {
              min: MIN_SCROLL_SENSITIVITY,
              max: MAX_SCROLL_SENSITIVITY,
            })}
          >
            <SensitivityInput
              key={activeScrollMode}
              label={t("SettingsMouse.ScrollSensitivity.Title")}
              min={MIN_SCROLL_SENSITIVITY}
              max={MAX_SCROLL_SENSITIVITY}
              value={normalizeScrollSensitivity(scrollSensitivity[activeScrollMode])}
              onChange={value => setScrollSensitivity(activeScrollMode, value)}
            />
          </SettingsItem>
        </div>

        <MouseJiggler />

        <div className="h-px w-full bg-slate-800/10 dark:bg-slate-300/20" />

        <p className="text-xs text-slate-600 dark:text-slate-400">
          {t("SettingsMouse.Modes.UsbHint")}{" "}
          <button
            type="button"
            className="font-medium text-blue-700 hover:underline dark:text-blue-400"
            onClick={() => navigateTo("/settings/hardware#usb")}
          >
            {t("SettingsMouse.Modes.UsbLink")}
          </button>
        </p>
      </div>
    </div>
  );
}

function SensitivityInput({
  label,
  min,
  max,
  value,
  onChange,
}: {
  label: string;
  min: number;
  max: number;
  value: number;
  onChange: (value: number) => void;
}) {
  // Keep an editable draft so decimals, empty text, and exponent notation
  // remain typeable. Only valid values affect sensitivity and persistence.
  const [draft, setDraft] = useState(String(value));
  return (
    <div className="w-32">
      <InputField
        size="SM"
        type="number"
        inputMode="decimal"
        aria-label={label}
        min={min}
        max={max}
        step="any"
        value={draft}
        TrailingElm={<span aria-hidden="true">×</span>}
        onChange={event => {
          setDraft(event.target.value);
          const next = event.target.valueAsNumber;
          if (Number.isFinite(next) && event.target.validity.valid) onChange(next);
        }}
        onBlur={() => setDraft(String(value))}
        onKeyDown={event => {
          if (event.key === "Enter") event.currentTarget.blur();
        }}
      />
    </div>
  );
}
