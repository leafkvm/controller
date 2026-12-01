import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { requestValue } from "@/hooks/useKvmClient";

export interface MacroValidation {
  status: "checking" | "valid" | "invalid";
  error: string;
  line: number;
}

/** Validation belongs to the source, so switching editors cannot bypass it. */
export function useMacroValidation(script: string): MacroValidation {
  const { t } = useTranslation();
  const [result, setResult] = useState<(MacroValidation & { script: string }) | null>(null);
  useEffect(() => {
    let cancelled = false;
    const timer = window.setTimeout(async () => {
      try {
        const response = await requestValue(
          {
            case: "runMacro",
            value: {
              source: { case: "script", value: new TextEncoder().encode(script) },
              dryRun: true,
            },
          },
          "runMacro",
          { quiet: true },
        );
        if (cancelled) return;
        const error = response.ok ? response.value.error : response.message;
        setResult({
          script,
          status: response.ok && !error ? "valid" : "invalid",
          error: error || (response.ok ? "" : t("SettingsMacros.Form.Errors.ValidationFailed")),
          line: response.ok ? response.value.line : 1,
        });
      } catch (cause) {
        if (!cancelled) setResult({ script, status: "invalid", error: String(cause), line: 1 });
      }
    }, 500);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [script, t]);
  return result?.script === script ? result : { status: "checking", error: "", line: 1 };
}
