import { useTranslation } from "react-i18next";
import { ExclamationTriangleIcon } from "@heroicons/react/16/solid";

import { EncoderCodec, EncoderMode, StreamState, VideoCodec } from "@/api/gen/video_pb";
import { CODEC_LABELS } from "@/api/video-capability";
import { BitratePicker } from "@/components/BitratePicker";
import { SearchableSelect } from "@/components/SearchableSelect";
import Checkbox from "@/components/Checkbox";
import { SelectMenuBasic } from "@/components/SelectMenuBasic";
import { SettingsSectionHeader } from "@/components/SettingsSectionHeader";
import { SettingsPageHeader } from "@/components/SettingsPageheader";
import { setProperty, useProperty } from "@/hooks/useProperty";
import { useVideoStore } from "@/hooks/stores";
import { useVideoCapability } from "@/hooks/useVideoCapability";
import { streamBitrateLabel } from "@/lib/videoDiagnostics";

import { SettingsItem } from "./devices.$id.settings";

const row =
  "flex-col items-stretch gap-y-2 sm:flex-row sm:items-center [&>div:last-child]:shrink-0";

export default function SettingsEncodingRoute() {
  const { t } = useTranslation();
  const config = useProperty("encoderConfig");
  const stream = useProperty("streamInfo");
  const input = useProperty("videoInputState");
  const { capability, incompatibleCodec } = useVideoCapability();
  const minimal = config?.mode === EncoderMode.MINIMAL_BANDWIDTH;
  const chromaHint = !capability
    ? "SettingsEncoding.CheckingCapability"
    : !capability.chroma444
      ? "SettingsEncoding.Chroma444.Unsupported"
      : minimal
        ? "SettingsEncoding.Chroma444.Minimal"
        : null;
  const codec = stream?.codec;
  // The same hint as the info bar's warning sign, next to the switch it is about.
  const chroma444Lagging =
    useVideoStore(state => state.chroma444Lagging) && Boolean(stream?.chroma444);

  return (
    <div className="space-y-6">
      <SettingsPageHeader
        title={t("SettingsEncoding.Title")}
        description={t("SettingsEncoding.Description")}
      />
      {incompatibleCodec && (
        <p role="alert" className="text-sm text-amber-700 dark:text-amber-300">
          {t("VideoOverlay.UnsupportedCodec.Title", { codec: incompatibleCodec })}{" "}
          {t("VideoOverlay.UnsupportedCodec.Description")}
        </p>
      )}
      <SettingsItem
        className={row}
        title={t("SettingsEncoding.Mode.Title")}
        description={t("SettingsEncoding.Mode.Description")}
      >
        <SearchableSelect
          ariaLabel={t("SettingsEncoding.Mode.Title")}
          searchable={false}
          contentClassName="w-80"
          label={
            config
              ? t(minimal ? "SettingsEncoding.Mode.Minimal" : "SettingsEncoding.Mode.Best")
              : undefined
          }
          emptyText=""
          search={() =>
            [
              { mode: EncoderMode.BEST_EXPERIENCE, key: "Best" },
              { mode: EncoderMode.MINIMAL_BANDWIDTH, key: "Minimal" },
            ].map(({ mode, key }) => ({
              id: String(mode),
              label: t(`SettingsEncoding.Mode.${key}`),
              lines: [t(`SettingsEncoding.Mode.${key}Description`)],
              selected: config?.mode === mode,
              onSelect: () => void setProperty("encoderConfig", { mode }),
            }))
          }
        />
      </SettingsItem>
      <SettingsItem
        className={row}
        title={t(
          minimal ? "SettingsEncoding.Bitrate.TargetTitle" : "SettingsEncoding.Bitrate.MaxTitle",
        )}
        description={t(
          minimal
            ? "SettingsEncoding.Bitrate.FixedDescription"
            : "SettingsEncoding.Bitrate.MaxDescription",
        )}
      >
        <BitratePicker
          value={config?.bitrateKbps}
          onChange={bitrateKbps => void setProperty("encoderConfig", { bitrateKbps })}
        />
      </SettingsItem>
      <SettingsItem
        className={row}
        title={t("SettingsEncoding.Codecs.Title")}
        description={
          <>
            {t("SettingsEncoding.Codecs.Description")}
            {capability && !capability.codecs.includes(VideoCodec.H265) && (
              <p>{t("SettingsEncoding.Codecs.Unsupported")}</p>
            )}
          </>
        }
      >
        <SelectMenuBasic
          size="SM"
          ariaLabel={t("SettingsEncoding.Codecs.Title")}
          value={config && String(config.codec)}
          options={[
            { value: String(EncoderCodec.AUTO), label: t("SettingsEncoding.Codecs.Auto") },
            { value: String(EncoderCodec.H264), label: "H.264" },
            {
              value: String(EncoderCodec.H265),
              label: "H.265",
              disabled: !capability?.codecs.includes(VideoCodec.H265),
            },
          ]}
          onChange={e =>
            void setProperty("encoderConfig", { codec: Number(e.target.value) as EncoderCodec })
          }
        />
      </SettingsItem>
      <SettingsItem
        className={row}
        title={t("SettingsEncoding.Chroma444.Title")}
        description={
          <>
            {t("SettingsEncoding.Chroma444.Description")}
            {chromaHint && <p id="chroma444-hint">{t(chromaHint)}</p>}
            {chroma444Lagging && (
              <p
                role="status"
                className="mt-1 flex items-start gap-x-1 font-semibold text-amber-600 dark:text-amber-400"
              >
                <ExclamationTriangleIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                {t("SettingsEncoding.Chroma444.Lagging")}
              </p>
            )}
          </>
        }
      >
        <Checkbox
          aria-label={t("SettingsEncoding.Chroma444.Title")}
          aria-describedby={chromaHint ? "chroma444-hint" : undefined}
          disabled={!config || !!chromaHint}
          checked={config?.chroma444 ?? false}
          onChange={e => void setProperty("encoderConfig", { chroma444: e.target.checked })}
        />
      </SettingsItem>
      <div className="space-y-3">
        <SettingsSectionHeader
          title={t("SettingsEncoding.InUse.Title")}
          description={t("SettingsEncoding.InUse.Description")}
        />
        {!stream || !input ? (
          <p className="text-sm">{t("SettingsEncoding.InUse.Loading")}</p>
        ) : !input.ready ? (
          <p className="text-sm">{t("SettingsEncoding.InUse.NoSignal")}</p>
        ) : stream.viewers === 0 ? (
          <p className="text-sm">{t("SettingsEncoding.InUse.Idle")}</p>
        ) : (
          <>
            {stream.state === StreamState.NO_COMMON_CODEC && (
              <p role="alert" className="text-sm text-red-600 dark:text-red-400">
                {t("SettingsEncoding.InUse.NoCommonCodec")}
              </p>
            )}
            <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm text-slate-700 dark:text-slate-300">
              <dt className="font-semibold">{t("SettingsEncoding.InUse.Codec")}</dt>
              <dd>{codec === undefined ? "—" : CODEC_LABELS[codec]}</dd>
              <dt className="font-semibold">{t("SettingsEncoding.InUse.Bitrate")}</dt>
              <dd>{codec === undefined ? "—" : streamBitrateLabel(t, stream)}</dd>
              <dt className="font-semibold">{t("SettingsEncoding.InUse.Chroma444")}</dt>
              <dd>{t(stream.chroma444 ? "Common.On" : "Common.Off")}</dd>
              <dt className="font-semibold">{t("SettingsEncoding.InUse.Viewers")}</dt>
              <dd>{stream.viewers}</dd>
            </dl>
            {config?.chroma444 && !stream.chroma444 && codec !== undefined && (
              <p className="text-sm text-slate-700 dark:text-slate-300">
                {t(
                  minimal
                    ? "SettingsEncoding.Chroma444.Minimal"
                    : "SettingsEncoding.Chroma444.Inactive",
                )}
              </p>
            )}
          </>
        )}
      </div>
    </div>
  );
}
