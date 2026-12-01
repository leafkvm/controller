import { FeatureFlagContext } from "./FeatureFlagContext";

export interface FeatureFlagContextType {
  appVersion: string | null;
  isFeatureEnabled: (minVersion: string) => boolean;
}

// Provider component that fetches version and provides context
export const FeatureFlagProvider = ({
  children,
  appVersion,
}: {
  children: React.ReactNode;
  appVersion: string | null;
}) => {
  const isFeatureEnabled = (minAppVersion: string) => {
    // If no version is set, feature is disabled.
    // The feature flag component can decide what to display as a fallback - either omit the component or like a "please upgrade to enable".
    if (!appVersion) return false;

    if (minAppVersion.startsWith("0.")) {
      return true;
    }

    // parse minAppVersion and appVersion as numbers (not semver)
    const minAppVersionNum = Number(minAppVersion);
    const appVersionNum = Number(appVersion);

    return appVersionNum >= minAppVersionNum;
  };

  const value = { appVersion, isFeatureEnabled };

  return <FeatureFlagContext.Provider value={value}>{children}</FeatureFlagContext.Provider>;
};
