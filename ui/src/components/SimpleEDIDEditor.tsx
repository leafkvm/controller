import { InformationCircleIcon, PlusCircleIcon } from "@heroicons/react/24/outline";
import { useEffect, useMemo, useRef, useState, type ChangeEvent } from "react";
import { useTranslation } from "react-i18next";

import { errorText, RpcError } from "@/api/errors";
import { ErrorCode } from "@/api/gen/common_pb";
import { VideoInput, VideoInputMode } from "@/api/gen/video_pb";
import { Button } from "@/components/Button";
import Card from "@/components/Card";
import Checkbox from "@/components/Checkbox";
import Fieldset from "@/components/Fieldset";
import InputField, { FieldError } from "@/components/InputField";
import LoadingSpinner from "@/components/LoadingSpinner";
import Modal, { ModalCloseButton } from "@/components/Modal";
import { SelectMenuBasic } from "@/components/SelectMenuBasic";
import { SettingsPageHeader } from "@/components/SettingsPageheader";
import { SettingsSectionHeader } from "@/components/SettingsSectionHeader";
import { TextAreaWithLabel } from "@/components/TextArea";
import { getSession } from "@/hooks/useKvmClient";
import { setProperty, useProperty } from "@/hooks/useProperty";
import {
  bytesToHex,
  cvtRbTiming,
  findMode,
  hexToBytes,
  isStandardSrgb,
  advertisesDeepColor,
  newEdidPath,
  edidName,
  edidSelectionAfterSave,
  edidNameIssue,
  listEdidEntries,
  deleteEdidFile,
  uniqueEdidName,
  EDID_DIR,
  NO_EDID_PATH,
  normalizeEdidHex,
  parseEdidIdentity,
  timingFromMode,
  VGA_MODES,
  writeEdidFile,
  type EdidFile,
  type EdidIdentity,
  type EdidInput,
} from "@/lib/edid";
import { cx } from "@/tv";
import { runEdidDecode, type EdidDecodeResult } from "@/lib/edidDecode";
import notifications from "@/notifications";
import { SettingsItem } from "@/routes/devices.$id.settings";

type EditorKind = "auto" | "hex";
type BusyAction = "save" | "copy" | null;

interface Props {
  kind: EditorKind;
  /** Existing entry when editing; absent when creating. */
  initialFile?: EdidFile;
  /** Prefilled name for a new entry ("New EDID", "New EDID (1)", …). */
  initialName?: string;
  /** Store path of the entry when editing. */
  path?: string;
  onCancel: () => void;
  onSaved: () => void;
}

function formatHex(bytes: Uint8Array): string {
  return (
    bytesToHex(bytes)
      .match(/.{1,32}/g)
      ?.join("\n") ?? ""
  );
}

// The device tops out at 4K (3840x2160) and can move 4K30 worth of active
// pixels per second. A resolution above 4K is rejected outright; within that
// cap, a mode is accepted while its pixel throughput stays inside the budget.
const MAX_RESOLUTION_PIXELS = 3840 * 2160;
const MAX_PIXELS_PER_SECOND = MAX_RESOLUTION_PIXELS * 30;

/** Highest whole refresh rate that fits the 4K30 budget at this resolution. */
function maxRefreshRateHz(width: number, height: number): number {
  return Math.floor(MAX_PIXELS_PER_SECOND / (width * height));
}

// Best display name an EDID advertises: its product-name descriptor, otherwise
// the PNP id plus product code. Undefined when the hex is not a full base block.
function identityName(identity: EdidIdentity | undefined): string | undefined {
  if (!identity || identity.byteCount < 128 || identity.manufacturer === "?") return undefined;
  return identity.productName ?? `${identity.manufacturer} ${identity.productCode}`;
}

// The status line lists this many decode messages; the rest are one click
// away in the full output.
const SHOWN_DECODE_MESSAGES = 3;

const DECODE_STATUS_CLASS: Record<EdidDecodeResult["status"], string> = {
  ok: "text-green-600 dark:text-green-400",
  warning: "text-yellow-600 dark:text-yellow-400",
  fail: "text-red-600 dark:text-red-400",
};

type AutoFieldErrors = Partial<
  Record<"name" | "hex" | "width" | "height" | "fps" | "widthCm" | "heightCm" | "mode", string>
>;

export function SimpleEDIDEditor({
  kind,
  initialFile,
  initialName,
  path,
  onCancel,
  onSaved,
}: Props) {
  const { t } = useTranslation();
  const config = useProperty("edidConfig");
  const activeVideoInput = useProperty("activeVideoInput");
  const initialSlot = initialFile?.slot;
  const editing = path !== undefined;
  const [name, setName] = useState(path ? edidName(path) : (initialName ?? ""));
  const [autoInput, setAutoInput] = useState<EdidInput>(initialSlot?.input ?? "hdmi");
  const [widthPx, setWidthPx] = useState(String(initialSlot?.width_px ?? 1920));
  const [heightPx, setHeightPx] = useState(String(initialSlot?.height_px ?? 1080));
  const [widthCm, setWidthCm] = useState(String(initialSlot?.width_cm ?? 53));
  const [heightCm, setHeightCm] = useState(String(initialSlot?.height_cm ?? 30));
  const [fps, setFps] = useState(String(initialSlot?.fps ?? 60));
  const [manufacturer, setManufacturer] = useState(initialSlot?.manufacturer ?? "KVM");
  const [model, setModel] = useState(initialSlot?.model ?? "LeafKVM");
  const [yuv444, setYuv444] = useState(initialSlot?.color.includes("yuv444") ?? true);
  const [yuv420, setYuv420] = useState(initialSlot?.color.includes("yuv420") ?? false);
  const [audio, setAudio] = useState(initialSlot?.audio ?? true);
  const [hex, setHex] = useState(initialFile?.hex ?? "");
  const [fileName, setFileName] = useState("");
  // The latest edid-decode answer, with the hex it is for.
  const [decoded, setDecoded] = useState<{ hex: string; result: EdidDecodeResult } | null>(null);
  const [decodeDetailsOpen, setDecodeDetailsOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [touched, setTouched] = useState<Partial<Record<keyof AutoFieldErrors, boolean>>>({});
  const [busy, setBusy] = useState<BusyAction>(null);
  const initialVgaMode = findMode(initialSlot?.detail);
  const [vgaVic, setVgaVic] = useState<number>(
    initialVgaMode?.vic ?? VGA_MODES.find(mode => mode.vic === 16)?.vic ?? VGA_MODES[0].vic,
  );
  const selectedVgaMode = useMemo(
    () => VGA_MODES.find(mode => mode.vic === vgaVic) ?? VGA_MODES[0],
    [vgaVic],
  );
  // The VGA picker is two plain dropdowns — resolution, then the rates that
  // resolution offers. `VGA_MODES` is ordered largest-first, so the resolution
  // groups (Map insertion order) are too, and each group's rates descend.
  const vgaGroups = useMemo(() => {
    const groups = new Map<string, (typeof VGA_MODES)[number][]>();
    for (const mode of VGA_MODES) {
      const key = `${mode.timing.h_active}x${mode.timing.v_active}`;
      const modes = groups.get(key);
      if (modes) modes.push(mode);
      else groups.set(key, [mode]);
    }
    return groups;
  }, []);
  const vgaResolution = `${selectedVgaMode.timing.h_active}x${selectedVgaMode.timing.v_active}`;
  const vgaResolutionOptions = useMemo(
    () => [...vgaGroups.keys()].map(key => ({ value: key, label: key })),
    [vgaGroups],
  );
  const vgaFpsOptions = (vgaGroups.get(vgaResolution) ?? []).map(mode => ({
    value: String(mode.vic),
    label: `${mode.fps} Hz`,
  }));
  const fileInput = useRef<HTMLInputElement>(null);
  const parsedIdentity = kind === "hex" ? parseEdidIdentity(hex) : undefined;
  // Hex mode's input follows the payload's digital-input bit; auto mode stores
  // the chosen input in the slot.
  const input: EdidInput =
    kind === "hex" ? (parsedIdentity?.videoInterface === "analog" ? "vga" : "hdmi") : autoInput;
  const resolvedName =
    kind === "auto" ? name.trim() : name.trim() || identityName(parsedIdentity) || "EDID";
  // A pasted EDID whose color characteristics are not the standard sRGB
  // primaries can make the connected host render wrong colors.
  const srgbWarning = kind === "hex" && isStandardSrgb(hex) === false;
  const depthWarning = kind === "hex" && advertisesDeepColor(hex) === true;

  // VGA selects an exact CTA mode, so its resolution/refresh come from that
  // mode; HDMI still derives its timing from the text fields.
  const vga = autoInput === "vga";
  const effectiveWidth = vga ? selectedVgaMode.timing.h_active : Number(widthPx);
  const effectiveHeight = vga ? selectedVgaMode.timing.v_active : Number(heightPx);
  const effectiveFps = vga ? selectedVgaMode.fps : Number(fps);

  const buildFile = (): EdidFile => {
    if (kind === "hex") {
      // Store the standard byte layout, not whatever spacing/extra blocks the
      // paste carried; see normalizeEdidHex.
      return { hex: normalizeEdidHex(hex) };
    }
    const hdmi = input === "hdmi";
    const timing = {
      width_px: effectiveWidth,
      height_px: effectiveHeight,
      width_cm: Number(widthCm),
      height_cm: Number(heightCm),
      fps: effectiveFps,
    };
    return {
      slot: {
        input: autoInput,
        ...timing,
        color: [
          "rgb",
          ...(hdmi && yuv444 ? ["yuv444"] : []),
          ...(hdmi && yuv420 ? ["yuv420"] : []),
        ],
        manufacturer: manufacturer.toUpperCase(),
        model,
        audio: hdmi && audio,
        detail: hdmi
          ? cvtRbTiming(timing)
          : timingFromMode(selectedVgaMode, Number(widthCm), Number(heightCm)),
      },
    };
  };

  // Every field is checked from the current values, so the live hints and Save
  // agree on exactly one error set.
  const errors = useMemo<AutoFieldErrors>(() => {
    const nextErrors: AutoFieldErrors = {};
    const nameIssue = edidNameIssue(resolvedName);
    if (!resolvedName) {
      nextErrors.name = t("SettingsVideo.EdidForm.NameRequired");
    } else if (nameIssue) {
      nextErrors.name = t(`SettingsVideo.EdidForm.${nameIssue.key}`, {
        characters: nameIssue.characters,
      });
    }
    if (kind === "hex" && !hex.trim()) {
      nextErrors.hex = t("SettingsVideo.EdidForm.HexRequired");
    }
    if (kind === "auto") {
      const physicalWidth = Number(widthCm);
      const physicalHeight = Number(heightCm);
      if (!Number.isInteger(physicalWidth) || physicalWidth < 1 || physicalWidth > 255) {
        nextErrors.widthCm = t("SettingsVideo.EdidForm.PhysicalSizeInvalid");
      }
      if (!Number.isInteger(physicalHeight) || physicalHeight < 1 || physicalHeight > 255) {
        nextErrors.heightCm = t("SettingsVideo.EdidForm.PhysicalSizeInvalid");
      }
      // The VGA timing comes from the CTA picker, so it is already valid; only
      // the HDMI-derived resolution/refresh fields need checking.
      if (!vga) {
        const width = effectiveWidth;
        const height = effectiveHeight;
        const refreshRate = effectiveFps;
        const widthOk = Number.isInteger(width) && width >= 640 && width <= 4095 && width % 8 === 0;
        const heightOk = Number.isInteger(height) && height >= 480 && height <= 4095;
        const fpsOk = Number.isInteger(refreshRate) && refreshRate >= 24;
        if (!widthOk) nextErrors.width = t("SettingsVideo.EdidForm.WidthInvalid");
        if (!heightOk) nextErrors.height = t("SettingsVideo.EdidForm.HeightInvalid");
        if (!fpsOk) nextErrors.fps = t("SettingsVideo.EdidForm.FpsInvalid");
        if (widthOk && heightOk) {
          if (width * height > MAX_RESOLUTION_PIXELS) {
            nextErrors.mode = t("SettingsVideo.EdidForm.ModeTooLarge");
          } else if (fpsOk) {
            const maxRefresh = maxRefreshRateHz(width, height);
            if (refreshRate > maxRefresh) {
              nextErrors.fps = t("SettingsVideo.EdidForm.MaxRefresh", {
                max: maxRefresh,
                resolution: `${width}×${height}`,
              });
            }
          }
        }
      }
    }
    return nextErrors;
  }, [
    kind,
    resolvedName,
    hex,
    vga,
    effectiveWidth,
    effectiveHeight,
    effectiveFps,
    widthCm,
    heightCm,
    t,
  ]);

  // Hints appear once the user leaves a field (or tries to save) rather than
  // while a half-typed number is still on screen.
  const visibleErrors = useMemo<AutoFieldErrors>(() => {
    const shown: AutoFieldErrors = {};
    if (errors.name && touched.name) shown.name = errors.name;
    if (errors.hex && touched.hex) shown.hex = errors.hex;
    if (errors.width && touched.width) shown.width = errors.width;
    if (errors.height && touched.height) shown.height = errors.height;
    if (errors.fps && (touched.fps || touched.width || touched.height)) shown.fps = errors.fps;
    if (errors.widthCm && touched.widthCm) shown.widthCm = errors.widthCm;
    if (errors.heightCm && touched.heightCm) shown.heightCm = errors.heightCm;
    if (errors.mode && (touched.width || touched.height || touched.fps)) shown.mode = errors.mode;
    return shown;
  }, [errors, touched]);

  const markTouched = (...fields: (keyof AutoFieldErrors)[]) =>
    setTouched(previous => {
      if (fields.every(field => previous[field])) return previous;
      const next = { ...previous };
      for (const field of fields) next[field] = true;
      return next;
    });

  // Adopt the name advertised by the EDID when the user has not typed one, for
  // pasted hex. Uploads use the source filename.
  const autofillName = (hexValue: string) => {
    if (kind !== "hex" || name.trim()) return;
    const suggested = identityName(parseEdidIdentity(hexValue));
    if (suggested) setName(suggested);
  };

  // Pasting hex and leaving the field parses it immediately: when the name is
  // still empty we adopt the name advertised by the EDID without waiting for
  // Save.
  const handleHexBlur = () => {
    markTouched("hex");
    autofillName(hex);
  };

  const validateForSave = (): EdidFile | null => {
    if (Object.keys(errors).length > 0) {
      setTouched({
        name: true,
        hex: true,
        width: true,
        height: true,
        fps: true,
        widthCm: true,
        heightCm: true,
        mode: true,
      });
      return null;
    }
    setError(null);
    return buildFile();
  };

  // Every paste, upload or edit is decoded right away (debounced while
  // typing), so the result is on screen before Save and Save never asks.
  useEffect(() => {
    if (kind !== "hex" || !hex.trim()) return;
    let stale = false;
    const timer = setTimeout(() => {
      void (async (): Promise<EdidDecodeResult> => {
        // Decode what Save stores: the normalized byte layout.
        const bytes = hexToBytes(normalizeEdidHex(hex));
        if (!bytes) {
          const message = t("SettingsVideo.EdidForm.HexInvalid");
          return { status: "fail", exitCode: -1, messages: [message], output: message };
        }
        try {
          return await runEdidDecode(new Uint8Array(bytes));
        } catch (caught) {
          const message = errorText(caught);
          return { status: "fail", exitCode: -1, messages: [message], output: message };
        }
      })().then(result => {
        if (!stale) setDecoded({ hex, result });
      });
    }, 250);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [kind, hex, t]);
  // null: nothing to decode; "pending": no answer for the current hex yet.
  const decode =
    kind !== "hex" || !hex.trim() ? null : decoded?.hex === hex ? decoded.result : "pending";

  // New names are new paths. Write the replacement before switching selected
  // inputs, then remove the old file. Only an active in-place edit needs HPD
  // released through NO_EDID while its bytes are replaced.
  const persist = async (file: EdidFile, asCopy = false) => {
    setBusy(asCopy ? "copy" : "save");
    const session = getSession();
    const activeIsVga =
      activeVideoInput === undefined
        ? config?.mode === VideoInputMode.VGA
        : activeVideoInput.input === VideoInput.VGA;
    const activePath = activeIsVga ? config?.vga : config?.hdmi;
    const selection = (value: string) => (activeIsVga ? { vga: value } : { hdmi: value });
    let released = false;
    let savedName = resolvedName;
    try {
      if (!session || !config) throw new RpcError("not connected", "", ErrorCode.UNAVAILABLE);
      const existing = await listEdidEntries(session, EDID_DIR);
      const otherNames = existing
        .filter(entry => asCopy || `${EDID_DIR}/${entry.name}` !== path)
        .map(entry => edidName(entry.name));
      if (asCopy) {
        const base =
          resolvedName === (path ? edidName(path) : undefined)
            ? `${resolvedName}${t("SettingsVideo.EdidForm.CopySuffix")}`
            : resolvedName;
        savedName = uniqueEdidName(otherNames, base);
      } else if (otherNames.includes(savedName)) {
        throw new Error(t("SettingsVideo.EdidForm.NameExists"));
      }
      const nameIssue = edidNameIssue(savedName);
      if (nameIssue)
        throw new Error(
          t(`SettingsVideo.EdidForm.${nameIssue.key}`, { characters: nameIssue.characters }),
        );
      const target = newEdidPath(savedName, kind);
      const inPlace = !asCopy && target === path;
      if (inPlace && activePath === path) {
        const outcome = await setProperty("edidConfig", selection(NO_EDID_PATH), { quiet: true });
        if (!outcome.ok) throw RpcError.from(outcome);
        released = true;
      }
      await writeEdidFile(session, target, file, inPlace);
      const renamed = editing && !asCopy && target !== path;
      const updates =
        editing &&
        !asCopy &&
        (renamed ||
          released ||
          (config.hdmi === path && input !== "hdmi") ||
          (config.vga === path && input !== "vga"))
          ? edidSelectionAfterSave(config, path, target, input)
          : {};
      if (Object.keys(updates).length) {
        const outcome = await setProperty("edidConfig", updates, { quiet: true });
        if (!outcome.ok) throw RpcError.from(outcome);
        released = false;
      }
      if (renamed) await deleteEdidFile(session, path);
    } catch (caught) {
      if (released && path) await setProperty("edidConfig", selection(path), { quiet: true });
      setError(errorText(caught));
      setBusy(null);
      return;
    }
    notifications.success(
      t(
        asCopy ? "SettingsVideo.EdidForm.SavedCopySuccess" : "SettingsVideo.EdidForm.SavedSuccess",
        { name: savedName },
      ),
    );
    setBusy(null);
    onSaved();
  };

  const save = async () => {
    const file = validateForSave();
    if (file) await persist(file);
  };

  const saveAsCopy = async () => {
    const file = validateForSave();
    if (file) await persist(file, true);
  };

  const upload = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    if (!file) return;
    const bytes = new Uint8Array(await file.arrayBuffer());
    const uploadedHex = /\.hex$/i.test(file.name)
      ? normalizeEdidHex(new TextDecoder().decode(bytes))
      : formatHex(bytes);
    setHex(uploadedHex);
    setFileName(file.name);
    setError(null);
    markTouched("hex");
    if (!name.trim()) setName(file.name.replace(/\.[^.]*$/, ""));
  };

  const hdmi = input === "hdmi";
  const numericProps = { required: true, size: "SM", step: 1, type: "number" } as const;
  const controlWidth = "w-44 max-w-[48vw]";

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t(
          editing
            ? "SettingsVideo.EdidForm.EditTitle"
            : kind === "auto"
              ? "SettingsVideo.EdidForm.CreateTitle"
              : "SettingsVideo.EdidForm.UploadTitle",
        )}
        description={t(
          editing
            ? "SettingsVideo.EdidForm.EditDescription"
            : kind === "auto"
              ? "SettingsVideo.EdidForm.CreateDescription"
              : "SettingsVideo.EdidForm.UploadDescription",
        )}
      />

      <Fieldset disabled={busy !== null} className="space-y-6">
        <section className="space-y-4">
          <SettingsItem
            title={t("SettingsVideo.EdidForm.Name")}
            description={t("SettingsVideo.EdidForm.NameDescription")}
          >
            <div className={controlWidth}>
              <InputField
                size="SM"
                value={name}
                maxLength={64}
                onChange={event => setName(event.target.value)}
                onBlur={() => markTouched("name")}
                error={visibleErrors.name}
              />
            </div>
          </SettingsItem>
          {kind === "auto" && (
            <>
              <SettingsItem
                title={t("SettingsVideo.EdidForm.Input")}
                description={t("SettingsVideo.EdidForm.InputDescription")}
              >
                <SelectMenuBasic
                  size="SM"
                  value={autoInput}
                  options={[
                    { value: "hdmi", label: t("SettingsVideo.VideoInput.Hdmi") },
                    { value: "vga", label: "VGA" },
                  ]}
                  onChange={event => setAutoInput(event.target.value as EdidInput)}
                />
              </SettingsItem>
              <SettingsItem
                title={t("SettingsVideo.EdidForm.Manufacturer")}
                description={t("SettingsVideo.EdidForm.ManufacturerDescription")}
              >
                <div className={controlWidth}>
                  <InputField
                    size="SM"
                    value={manufacturer}
                    minLength={3}
                    maxLength={3}
                    pattern="[A-Za-z]{3}"
                    onChange={event => setManufacturer(event.target.value)}
                    required
                  />
                </div>
              </SettingsItem>
              <SettingsItem
                title={t("SettingsVideo.EdidForm.Model")}
                description={t("SettingsVideo.EdidForm.ModelDescription")}
              >
                <div className={controlWidth}>
                  <InputField
                    size="SM"
                    value={model}
                    maxLength={13}
                    onChange={event => setModel(event.target.value)}
                    required
                  />
                </div>
              </SettingsItem>
            </>
          )}
        </section>

        {kind === "auto" ? (
          <>
            <section className="space-y-4">
              <SettingsSectionHeader
                title={t("SettingsVideo.EdidForm.DisplayTitle")}
                description={t("SettingsVideo.EdidForm.DisplayDescription")}
              />
              {autoInput === "vga" ? (
                <SettingsItem
                  title={t("SettingsVideo.EdidForm.Mode")}
                  description={t("SettingsVideo.EdidForm.ModeDescription")}
                >
                  <div className="flex items-center gap-2">
                    <SelectMenuBasic
                      size="SM"
                      value={vgaResolution}
                      options={vgaResolutionOptions}
                      onChange={event => {
                        const modes = vgaGroups.get(event.target.value);
                        if (modes) setVgaVic(modes[0].vic);
                      }}
                    />
                    <span className="text-sm text-slate-500">@</span>
                    <SelectMenuBasic
                      size="SM"
                      value={String(vgaVic)}
                      options={vgaFpsOptions}
                      onChange={event => setVgaVic(Number(event.target.value))}
                    />
                  </div>
                </SettingsItem>
              ) : (
                <>
                  <SettingsItem
                    title={t("SettingsVideo.EdidForm.Resolution")}
                    description={t("SettingsVideo.EdidForm.ResolutionDescription")}
                  >
                    <div className="space-y-1">
                      <div className="flex items-center gap-2">
                        <div className="w-24">
                          <InputField
                            value={widthPx}
                            onChange={event => setWidthPx(event.target.value)}
                            onBlur={() => markTouched("width")}
                            {...numericProps}
                            min={640}
                            step={8}
                            error={visibleErrors.width}
                          />
                        </div>
                        <span className="text-sm text-slate-500">×</span>
                        <div className="w-24">
                          <InputField
                            value={heightPx}
                            onChange={event => setHeightPx(event.target.value)}
                            onBlur={() => markTouched("height")}
                            {...numericProps}
                            min={480}
                            error={visibleErrors.height}
                          />
                        </div>
                      </div>
                      {visibleErrors.mode && <FieldError error={visibleErrors.mode} />}
                    </div>
                  </SettingsItem>
                  <SettingsItem
                    title={t("SettingsVideo.EdidForm.Fps")}
                    description={t("SettingsVideo.EdidForm.FpsDescription")}
                  >
                    <div className={controlWidth}>
                      <InputField
                        value={fps}
                        onChange={event => setFps(event.target.value)}
                        onBlur={() => markTouched("fps")}
                        {...numericProps}
                        min={24}
                        error={visibleErrors.fps}
                      />
                      {visibleErrors.mode && <FieldError error={visibleErrors.mode} />}
                    </div>
                  </SettingsItem>
                </>
              )}
              <SettingsItem
                title={t("SettingsVideo.EdidForm.PhysicalSize")}
                description={t("SettingsVideo.EdidForm.PhysicalSizeDescription")}
              >
                <div className="flex items-center gap-2">
                  <div className="w-24">
                    <InputField
                      value={widthCm}
                      onChange={event => setWidthCm(event.target.value)}
                      onBlur={() => markTouched("widthCm")}
                      {...numericProps}
                      min={1}
                      max={255}
                      error={visibleErrors.widthCm}
                    />
                  </div>
                  <span className="text-sm text-slate-500">×</span>
                  <div className="w-24">
                    <InputField
                      value={heightCm}
                      onChange={event => setHeightCm(event.target.value)}
                      onBlur={() => markTouched("heightCm")}
                      {...numericProps}
                      min={1}
                      max={255}
                      error={visibleErrors.heightCm}
                    />
                  </div>
                </div>
              </SettingsItem>
            </section>

            {/* Analog VGA advertises neither YCbCr nor audio, so the
                capability controls have nothing to configure in VGA mode. */}
            {!vga && (
              <section className="space-y-4">
                <SettingsSectionHeader
                  title={t("SettingsVideo.EdidForm.CapabilitiesTitle")}
                  description={t("SettingsVideo.EdidForm.CapabilitiesDescription")}
                />
                <SettingsItem
                  title={t("SettingsVideo.EdidForm.Yuv444")}
                  description={t("SettingsVideo.EdidForm.Yuv444Description")}
                >
                  <Checkbox
                    size="SM"
                    checked={hdmi && yuv444}
                    disabled={!hdmi}
                    aria-label={t("SettingsVideo.EdidForm.Yuv444")}
                    onChange={event => setYuv444(event.target.checked)}
                  />
                </SettingsItem>
                <SettingsItem
                  title={t("SettingsVideo.EdidForm.Yuv420")}
                  description={t("SettingsVideo.EdidForm.Yuv420Description")}
                >
                  <Checkbox
                    size="SM"
                    checked={hdmi && yuv420}
                    disabled={!hdmi}
                    aria-label={t("SettingsVideo.EdidForm.Yuv420")}
                    onChange={event => setYuv420(event.target.checked)}
                  />
                </SettingsItem>
                <SettingsItem
                  title={t("SettingsVideo.EdidForm.Audio")}
                  description={t("SettingsVideo.EdidForm.AudioDescription")}
                >
                  <Checkbox
                    size="SM"
                    checked={hdmi && audio}
                    disabled={!hdmi}
                    aria-label={t("SettingsVideo.EdidForm.Audio")}
                    onChange={event => setAudio(event.target.checked)}
                  />
                </SettingsItem>
              </section>
            )}
          </>
        ) : (
          <section className="space-y-4">
            <SettingsSectionHeader
              title={t("SettingsVideo.EdidForm.DataTitle")}
              description={t("SettingsVideo.EdidForm.DataDescription")}
            />
            <button
              type="button"
              className="group block w-full text-left"
              onClick={() => fileInput.current?.click()}
            >
              <Card className="cursor-pointer transition-all duration-300 group-hover:bg-blue-50/50 dark:group-hover:bg-blue-900/50">
                <div className="flex h-36 flex-col items-center justify-center space-y-1 px-4 text-center">
                  <span className="inline-block rounded-sm bg-white p-1 shadow-xs outline-1 outline-slate-800/30 dark:bg-slate-800 dark:outline-slate-300/20">
                    <PlusCircleIcon className="h-4 w-4 text-blue-500 dark:text-blue-400" />
                  </span>
                  <span className="text-sm font-semibold text-black dark:text-white">
                    {fileName || t("SettingsVideo.EdidForm.SelectFile")}
                  </span>
                  <span className="text-xs text-slate-700 dark:text-slate-300">
                    {t("SettingsVideo.EdidForm.SupportedFiles")}
                  </span>
                </div>
              </Card>
            </button>
            <input
              ref={fileInput}
              type="file"
              className="hidden"
              accept=".hex,.bin,.edid,text/plain,application/octet-stream"
              onChange={upload}
            />
            <TextAreaWithLabel
              label={t("SettingsVideo.EdidForm.Hex")}
              description={t("SettingsVideo.EdidForm.HexDescription")}
              value={hex}
              rows={12}
              spellCheck={false}
              className="font-mono"
              placeholder="00FFFFFFFFFFFF00..."
              error={visibleErrors.hex}
              onBlur={handleHexBlur}
              onChange={event => setHex(event.target.value)}
            />
            {decode !== null && (
              <div className="space-y-1 text-sm">
                <div className="flex items-center gap-2">
                  <span className="font-medium text-slate-900 dark:text-white">
                    {t("SettingsVideo.EdidForm.DecodeResult")}
                  </span>
                  {decode === "pending" ? (
                    <LoadingSpinner className="h-4 w-4 text-blue-500 dark:text-blue-400" />
                  ) : (
                    <>
                      <span className={cx("font-semibold", DECODE_STATUS_CLASS[decode.status])}>
                        {t(
                          decode.status === "ok"
                            ? "SettingsVideo.EdidForm.DecodeOk"
                            : decode.status === "warning"
                              ? "SettingsVideo.EdidForm.DecodeWarning"
                              : "SettingsVideo.EdidForm.DecodeFail",
                        )}
                      </span>
                      <button
                        type="button"
                        className="text-slate-500 hover:text-slate-800 dark:text-slate-400 dark:hover:text-slate-100"
                        aria-label={t("SettingsVideo.EdidForm.DecodeDetails")}
                        title={t("SettingsVideo.EdidForm.DecodeDetails")}
                        onClick={() => setDecodeDetailsOpen(true)}
                      >
                        <InformationCircleIcon className="h-5 w-5" aria-hidden="true" />
                      </button>
                    </>
                  )}
                </div>
                {decode !== "pending" && decode.status !== "ok" && (
                  <ul
                    className={cx(
                      "space-y-0.5 whitespace-pre-line",
                      DECODE_STATUS_CLASS[decode.status],
                    )}
                  >
                    {(decode.messages.length
                      ? decode.messages.slice(0, SHOWN_DECODE_MESSAGES)
                      : [t("SettingsVideo.EdidForm.CheckExitStatus", { code: decode.exitCode })]
                    ).map((message, index) => (
                      <li key={index}>{message}</li>
                    ))}
                    {decode.messages.length > SHOWN_DECODE_MESSAGES && (
                      <li>
                        {t("SettingsVideo.EdidForm.DecodeMore", {
                          count: decode.messages.length - SHOWN_DECODE_MESSAGES,
                        })}
                      </li>
                    )}
                  </ul>
                )}
              </div>
            )}
          </section>
        )}

        {kind === "auto" ? (
          <div className="space-y-4">
            {error && <FieldError error={error} />}
            <div className="flex flex-wrap items-center gap-x-2 gap-y-2">
              <Button
                size="SM"
                theme="primary"
                text={t("SettingsVideo.EdidForm.Save")}
                loading={busy === "save"}
                onClick={() => save()}
              />
              {editing && (
                <Button
                  size="SM"
                  theme="light"
                  text={t("SettingsVideo.EdidForm.SaveAsCopy")}
                  loading={busy === "copy"}
                  onClick={() => saveAsCopy()}
                />
              )}
              <Button
                size="SM"
                theme="light"
                text={t("SettingsVideo.EdidForm.Cancel")}
                onClick={onCancel}
              />
            </div>
          </div>
        ) : (
          <section className="space-y-4">
            {error && <FieldError error={error} />}
            {srgbWarning && (
              <div className="flex items-center gap-2 text-sm font-medium text-slate-900 dark:text-white">
                <span className="h-2 w-2 rounded-full bg-yellow-500 dark:bg-yellow-400" />
                {t("SettingsVideo.EdidForm.ColorWarning")}
              </div>
            )}
            {depthWarning && (
              <div className="flex items-center gap-2 text-sm font-medium text-slate-900 dark:text-white">
                <span className="h-2 w-2 rounded-full bg-yellow-500 dark:bg-yellow-400" />
                {t("SettingsVideo.EdidForm.ColorDepthWarning")}
              </div>
            )}
            <div className="flex flex-wrap items-center gap-x-2 gap-y-2">
              <Button
                size="SM"
                theme="primary"
                text={t("SettingsVideo.EdidForm.Save")}
                loading={busy === "save"}
                onClick={() => save()}
              />
              <Button
                size="SM"
                theme="light"
                text={t("SettingsVideo.EdidForm.Cancel")}
                onClick={onCancel}
              />
            </div>
          </section>
        )}
      </Fieldset>

      {kind === "hex" && (
        <Modal open={decodeDetailsOpen} onClose={() => setDecodeDetailsOpen(false)}>
          <div className="mx-auto max-w-3xl px-4">
            <div className="pointer-events-auto relative w-full overflow-hidden rounded-lg bg-white p-6 text-left shadow-xl dark:bg-slate-800">
              <ModalCloseButton onClick={() => setDecodeDetailsOpen(false)} />
              <h2 className="pr-6 text-lg leading-tight font-bold text-black dark:text-white">
                {t("SettingsVideo.EdidForm.CheckOutput")}
              </h2>
              <pre className="mt-4 max-h-[60vh] overflow-auto rounded-md bg-slate-100 p-3 font-mono text-xs whitespace-pre text-slate-800 dark:bg-slate-900 dark:text-slate-200">
                {decode !== null && decode !== "pending" ? decode.output : ""}
              </pre>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}
