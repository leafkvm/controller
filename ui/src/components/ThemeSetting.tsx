import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";

import { SettingsItem } from "../routes/devices.$id.settings";

import { SelectMenuBasic } from "./SelectMenuBasic";

/** This browser's theme (`localStorage.theme`), shown on the general page. */
export function ThemeSetting() {
  const { t } = useTranslation();
  const [currentTheme, setCurrentTheme] = useState(() => {
    return localStorage.theme || "system";
  });

  const handleThemeChange = useCallback((value: string) => {
    const root = document.documentElement;

    if (value === "system") {
      localStorage.removeItem("theme");
      // Check system preference
      const systemTheme = window.matchMedia("(prefers-color-scheme: dark)").matches
        ? "dark"
        : "light";
      root.classList.remove("light", "dark");
      root.classList.add(systemTheme);
    } else {
      localStorage.theme = value;
      root.classList.remove("light", "dark");
      root.classList.add(value);
    }
  }, []);

  return (
    <SettingsItem
      title={t("SettingsAppearance.Theme.Title")}
      description={t("SettingsAppearance.Theme.Description")}
    >
      <SelectMenuBasic
        size="SM"
        label=""
        value={currentTheme}
        options={[
          { value: "system", label: t("SettingsAppearance.Theme.Options.System") },
          { value: "light", label: t("SettingsAppearance.Theme.Options.Light") },
          { value: "dark", label: t("SettingsAppearance.Theme.Options.Dark") },
        ]}
        onChange={e => {
          setCurrentTheme(e.target.value);
          handleThemeChange(e.target.value);
        }}
      />
    </SettingsItem>
  );
}
