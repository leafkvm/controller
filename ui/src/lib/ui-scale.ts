import { useSettingsStore } from "@/hooks/stores";

/**
 * Mirrors the persisted UI scale onto <html data-ui-scale>, where index.css
 * turns it into a root font size. Runs before the first render so the page
 * does not jump, and follows the setting afterwards.
 */
export function installUiScale() {
  const apply = (scale: number) => {
    const root = document.documentElement;
    if (scale === 100) root.removeAttribute("data-ui-scale");
    else root.setAttribute("data-ui-scale", String(scale));
  };
  apply(useSettingsStore.getState().uiScale);
  useSettingsStore.subscribe((state, prev) => {
    if (state.uiScale !== prev.uiScale) apply(state.uiScale);
  });
}
