import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { LuArrowLeft, LuExternalLink } from "react-icons/lu";

import Card from "@/components/Card";
import { SettingsPageHeader } from "@/components/SettingsPageheader";

const LICENSES_URL = `${import.meta.env.BASE_URL.replace(/\/$/, "")}/LICENSES.txt`;

export default function SettingsLicensesRoute() {
  const { t } = useTranslation();
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const ctrl = new AbortController();
    fetch(LICENSES_URL, { signal: ctrl.signal })
      .then(res => {
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        return res.text();
      })
      .then(setText)
      .catch(err => {
        if (!ctrl.signal.aborted) setError(err instanceof Error ? err.message : String(err));
      });
    return () => ctrl.abort();
  }, []);

  return (
    <div className="space-y-4">
      <Link
        to="../system"
        className="inline-flex items-center gap-1 text-xs font-medium text-slate-600 hover:text-slate-900 dark:text-slate-400 dark:hover:text-white"
      >
        <LuArrowLeft className="h-3.5 w-3.5" />
        <span>{t("SettingsSystemInfo.Title")}</span>
      </Link>

      <SettingsPageHeader
        title={t("SettingsLicenses.Title")}
        description={t("SettingsLicenses.Description")}
      />

      <Card className="flex items-center justify-between px-4 py-3 text-sm">
        <span className="font-medium text-slate-900 dark:text-white">
          {t("SettingsLicenses.SourceCodeTitle")}
        </span>
        <a
          href="https://github.com/leafkvm/controller"
          target="_blank"
          rel="noopener noreferrer"
          className="inline-flex items-center gap-1.5 text-xs text-blue-600 hover:underline dark:text-blue-400"
        >
          github.com/leafkvm/controller
          <LuExternalLink className="h-3.5 w-3.5" />
        </a>
      </Card>

      <Card className="overflow-hidden">
        <div className="max-h-[65vh] overflow-auto bg-slate-50 p-4 dark:bg-slate-900/70">
          {error ? (
            <p className="text-xs text-red-600 dark:text-red-400">{error}</p>
          ) : text === null ? (
            <p className="text-xs text-slate-500 dark:text-slate-400">
              {t("SettingsLicenses.Loading")}
            </p>
          ) : (
            <pre className="whitespace-pre-wrap break-words font-mono text-[11px] leading-relaxed text-slate-800 dark:text-slate-200">
              {text}
            </pre>
          )}
        </div>
      </Card>
    </div>
  );
}
