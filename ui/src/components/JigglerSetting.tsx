import { useState } from "react";
import { useTranslation } from "react-i18next";
import { LuExternalLink } from "react-icons/lu";

import { Button, LinkButton } from "@components/Button";

import { InputFieldWithLabel } from "./InputField";

/** The settable half of `Property.jiggler` (the `enabled` flag lives in
 * the same proto message but is driven by the preset select on the mouse
 * page). `Jiggler.timezone` never existed on the wire and is gone. */
export interface JigglerConfig {
  inactivityLimitSeconds: number;
  jitterPercentage: number;
  scheduleCrontab: string;
}

export function JigglerSetting({
  onSave,
  defaultJigglerState,
}: {
  onSave: (jigglerConfig: JigglerConfig) => void;
  defaultJigglerState?: JigglerConfig;
}) {
  const { t } = useTranslation();
  const [jigglerConfigState, setJigglerConfigState] = useState<JigglerConfig>(
    defaultJigglerState || {
      inactivityLimitSeconds: 20,
      jitterPercentage: 0,
      scheduleCrontab: "*/20 * * * * *",
    },
  );

  const exampleConfigs = [
    {
      nameKey: "SettingsMouse.Jiggler.Examples.BusinessHours9to17",
      config: {
        inactivityLimitSeconds: 60,
        jitterPercentage: 25,
        scheduleCrontab: "0 * 9-17 * * 1-5",
      },
    },
    {
      nameKey: "SettingsMouse.Jiggler.Examples.BusinessHours8to17",
      config: {
        inactivityLimitSeconds: 60,
        jitterPercentage: 25,
        scheduleCrontab: "0 * 8-17 * * 1-5",
      },
    },
  ];

  return (
    <div className="space-y-4">
      <div className="space-y-2">
        <h4 className="text-sm font-semibold text-gray-900 dark:text-gray-100">
          {t("SettingsMouse.Jiggler.Examples.Title")}
        </h4>
        <div className="flex flex-wrap gap-2">
          {exampleConfigs.map((example, index) => (
            <Button
              key={index}
              size="XS"
              theme="light"
              text={t(example.nameKey)}
              onClick={() => setJigglerConfigState(example.config)}
            />
          ))}
          <LinkButton
            to="https://crontab.guru/examples.html"
            size="XS"
            theme="light"
            text={t("SettingsMouse.Jiggler.MoreExamples")}
            LeadingIcon={LuExternalLink}
          />
        </div>
      </div>

      <div className="grid grid-cols-1 items-end gap-4 md:grid-cols-2">
        <InputFieldWithLabel
          required
          size="SM"
          label={t("SettingsMouse.Jiggler.CronSchedule.Label")}
          description={t("SettingsMouse.Jiggler.CronSchedule.Description")}
          placeholder="*/20 * * * * *"
          value={jigglerConfigState.scheduleCrontab}
          onChange={e =>
            setJigglerConfigState({
              ...jigglerConfigState,
              scheduleCrontab: e.target.value,
            })
          }
        />

        <InputFieldWithLabel
          size="SM"
          label={t("SettingsMouse.Jiggler.InactivityLimit.Label")}
          description={t("SettingsMouse.Jiggler.InactivityLimit.Description")}
          value={jigglerConfigState.inactivityLimitSeconds}
          type="number"
          min="1"
          max="100"
          onChange={e =>
            setJigglerConfigState({
              ...jigglerConfigState,
              inactivityLimitSeconds: Number(e.target.value),
            })
          }
        />

        <InputFieldWithLabel
          required
          size="SM"
          label={t("SettingsMouse.Jiggler.RandomDelay.Label")}
          description={t("SettingsMouse.Jiggler.RandomDelay.Description")}
          placeholder="25"
          TrailingElm={<span className="px-2 text-xs text-slate-500">%</span>}
          value={jigglerConfigState.jitterPercentage}
          type="number"
          min="0"
          max="100"
          onChange={e =>
            setJigglerConfigState({
              ...jigglerConfigState,
              jitterPercentage: Number(e.target.value),
            })
          }
        />
      </div>

      <div className="flex gap-x-2">
        <Button
          size="SM"
          theme="primary"
          text={t("SettingsMouse.Jiggler.SaveButton")}
          onClick={() => onSave(jigglerConfigState)}
        />
      </div>
    </div>
  );
}
