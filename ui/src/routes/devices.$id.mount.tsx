// The frame both mount dialogs share: /mount/url (devices.$id.mount.url)
// and /mount/storage (devices.$id.mount.storage). It also shows a failed
// mount, and asks to turn the mass-storage function on when it is off.
import { type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ExclamationTriangleIcon } from "@heroicons/react/20/solid";
import { LuTrash2 } from "react-icons/lu";
import { useNavigate } from "react-router";

import Card, { GridCard } from "@/components/Card";
import { ModalCloseButton } from "@/components/Modal";
import { Button } from "@components/Button";
import AutoHeight from "@components/AutoHeight";
import ImageCatalog from "@/components/ImageCatalog";
import { InputFieldWithLabel } from "@/components/InputField";
import { IMAGE_CATALOG_URL } from "@/imageCatalog";
import { VirtualMediaMode } from "@/api/gen/storage_pb";
import { request, useKvmAccess } from "@/hooks/useKvmClient";
import { setProperty, useProperty } from "@/hooks/useProperty";

import { cx } from "@/tv";

/**
 * `children` is the page's own views. While `error` is set, or the
 * mass-storage function is off, they are hidden but stay mounted, so
 * "Try again" goes back to them as they were.
 */
export function MountDialog({
  error,
  onRetry,
  wide = false,
  children,
}: {
  /** A failed mount, from the page. */
  error: string | null;
  onRetry: () => void;
  wide?: boolean;
  children: ReactNode;
}) {
  const navigate = useNavigate();
  // The mass-storage gadget function shares `Property.usb_config` with the
  // keyboard/mouse toggles and the USB identity, so this page must never
  // write the message whole (see DisabledView below).
  const disabled = useProperty("usbConfig")?.massStorage === false;
  const covered = disabled || error !== null;

  return (
    <AutoHeight>
      <div
        data-dialog-panel
        className={cx(
          "mx-auto px-4 transition-all duration-300 ease-in-out",
          wide && !covered ? "max-w-2xl" : "max-w-xl",
        )}
      >
        <GridCard cardClassName="relative w-full text-left pointer-events-auto">
          <ModalCloseButton onClick={() => navigate("..")} />
          <div className="p-10">
            <div className="flex flex-col items-start justify-start space-y-4 text-left">
              <div className="w-full" hidden={covered}>
                {children}
              </div>
              {disabled ? (
                <DisabledView />
              ) : (
                error !== null && <ErrorView errorMessage={error} onRetry={onRetry} />
              )}
            </div>
          </div>
        </GridCard>
      </div>
    </AutoHeight>
  );
}

function ErrorView({ errorMessage, onRetry }: { errorMessage: string; onRetry: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="w-full space-y-4">
      <div className="space-y-2">
        <div className="flex items-center space-x-2 text-red-600">
          <ExclamationTriangleIcon className="h-6 w-6" />
          <h2 className="text-lg leading-tight font-bold">{t("VirtualMedia.ErrorView.title")}</h2>
        </div>
        <p className="text-sm leading-snug text-slate-600">
          {t("VirtualMedia.ErrorView.description")}
        </p>
      </div>
      <Card className="border border-red-200 bg-red-50 p-4">
        <p className="text-sm font-medium text-red-800">{errorMessage}</p>
      </Card>
      <div className="flex justify-end">
        <Button
          size="SM"
          theme="primary"
          text={t("VirtualMedia.ErrorView.tryAgain")}
          onClick={onRetry}
        />
      </div>
    </div>
  );
}

function DisabledView() {
  const { canAdmin } = useKvmAccess();
  const { t } = useTranslation();
  const usbConfig = useProperty("usbConfig");

  // HAZARD: `usb_config` also carries the USB identity and the
  // keyboard/mouse toggles, and set_property replaces the whole message.
  // The old code read it back, flipped one flag and re-sent it;
  // `setProperty` does that merge for us. The pushed update then hides
  // this view.
  const handleEnable = () => void setProperty("usbConfig", { massStorage: true });

  return (
    <div className="w-full space-y-4">
      <ViewHeader
        title={t("VirtualMedia.DisabledView.title")}
        description={t("VirtualMedia.DisabledView.description")}
      />
      <Card className="p-4">
        <p className="text-sm text-slate-600 dark:text-slate-400">
          {t("VirtualMedia.DisabledView.enablePrompt")}
        </p>
        <div className="mt-4">
          <Button
            size="MD"
            theme="primary"
            text={t("VirtualMedia.DisabledView.enableButton")}
            disabled={!canAdmin || usbConfig === undefined}
            onClick={handleEnable}
          />
        </div>
      </Card>
    </div>
  );
}

/**
 * A remote image, typed in or picked from the catalog below; `children`
 * (the page's own fields and buttons) go between the two, `footer` under
 * the catalog. Shared by "Mount from URL" and the storage page's download
 * view.
 */
export function UrlImageForm({
  title,
  description,
  url,
  onUrlChange,
  children,
  footer,
}: {
  title: string;
  description: string;
  url: string;
  onUrlChange: (url: string) => void;
  children: ReactNode;
  footer?: ReactNode;
}) {
  const { t } = useTranslation();
  return (
    <div className="w-full space-y-4">
      <ViewHeader title={title} description={description} />
      <div className="animate-fadeIn opacity-0" style={{ animationDuration: "0.7s" }}>
        <InputFieldWithLabel
          placeholder="https://example.com/image.iso"
          type="url"
          label={t("VirtualMedia.UrlView.imageUrlLabel")}
          value={url}
          onChange={e => onUrlChange(e.target.value)}
        />
        <RecentUrls onSelect={onUrlChange} />
      </div>
      <div
        className="animate-fadeIn opacity-0"
        style={{ animationDuration: "0.7s", animationDelay: "0.1s" }}
      >
        {children}
      </div>
      {IMAGE_CATALOG_URL && (
        <>
          <hr className="border-slate-800/30 dark:border-slate-300/20" />
          <div
            className="animate-fadeIn opacity-0"
            style={{ animationDuration: "0.7s", animationDelay: "0.2s" }}
          >
            <h2 className="mb-2 text-sm font-semibold text-black dark:text-white">
              {t("VirtualMedia.UrlView.popularImages")}
            </h2>
            <ImageCatalog onSelect={onUrlChange} />
          </div>
        </>
      )}
      {footer}
    </div>
  );
}

/** A URL as its site and file name, the path between left out:
 * `https://mirrors.mit.edu` and `ubuntu-24.04-desktop-amd64.iso`, shown
 * as "ubuntu-24.04-desktop-amd64.iso (https://mirrors.mit.edu)". */
function siteAndFile(url: string): { site: string; file: string } {
  try {
    const parsed = new URL(url);
    const last = parsed.pathname.split("/").pop() ?? "";
    let file = last;
    try {
      file = decodeURIComponent(last);
    } catch {
      // Not valid percent-encoding: show it as it is.
    }
    return { site: parsed.origin, file };
  } catch {
    return { site: "", file: url };
  }
}

/** The URLs of the latest HTTP mounts (`http_media_history`), each a
 * button that fills in the URL field; the full URL is its tooltip. The
 * trash button empties the list (the pushed update then hides it). */
function RecentUrls({ onSelect }: { onSelect: (url: string) => void }) {
  const { t } = useTranslation();
  const { canControl } = useKvmAccess();
  const entries = useProperty("httpMediaHistory")?.entries ?? [];
  if (entries.length === 0) return null;

  const handleClear = () => void request({ case: "clearHttpMediaHistory", value: {} });

  return (
    <div className="mt-2 space-y-1">
      <div className="flex items-center justify-between">
        <h3 className="text-xs font-semibold text-slate-600 dark:text-slate-400">
          {t("VirtualMedia.UrlView.recentUrls")}
        </h3>
        {canControl && (
          <span title={t("VirtualMedia.UrlView.clearRecentUrls")}>
            <Button size="XS" theme="blank" LeadingIcon={LuTrash2} onClick={handleClear} />
          </span>
        )}
      </div>
      <ul className="space-y-0.5">
        {entries.map(({ url }) => {
          const { site, file } = siteAndFile(url);
          return (
            <li key={url}>
              <button
                type="button"
                title={url}
                onClick={() => onSelect(url)}
                className="flex w-full min-w-0 items-baseline gap-x-1 rounded px-1 py-0.5 text-left text-sm hover:bg-slate-100 dark:hover:bg-slate-800/60"
              >
                <span className="truncate font-medium text-black dark:text-white">
                  {file || site}
                </span>
                {file && site && (
                  <span className="shrink-0 text-xs text-slate-500 dark:text-slate-400">
                    ({site})
                  </span>
                )}
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

export function ViewHeader({ title, description }: { title: string; description: string }) {
  return (
    <div className="space-y-0">
      <h2 className="text-lg leading-tight font-bold text-black dark:text-white">{title}</h2>
      <div className="text-sm leading-snug text-slate-600 dark:text-slate-400">{description}</div>
    </div>
  );
}

export function UsbModeSelector({
  usbMode,
  setUsbMode,
  allowReadWrite,
}: {
  usbMode: VirtualMediaMode;
  setUsbMode: (mode: VirtualMediaMode) => void;
  allowReadWrite: boolean;
}) {
  const { t } = useTranslation();
  const options = [
    { id: "cdrom", mode: VirtualMediaMode.CDROM, label: t("VirtualMedia.UsbModeSelector.cdDvd") },
    {
      id: "disk-ro",
      mode: VirtualMediaMode.DISK_RO,
      label: t("VirtualMedia.UsbModeSelector.diskReadOnly"),
    },
    ...(allowReadWrite
      ? [
          {
            id: "disk-rw",
            mode: VirtualMediaMode.DISK_RW,
            label: t("VirtualMedia.UsbModeSelector.diskReadWrite"),
          },
        ]
      : []),
  ];
  return (
    <div className="flex flex-col items-start space-y-1 select-none">
      <label className="text-sm font-semibold text-black dark:text-white">
        {t("VirtualMedia.UsbModeSelector.label")}
      </label>
      <div className="flex flex-wrap gap-x-4 gap-y-1">
        {options.map(({ id, mode, label }) => (
          <label key={id} htmlFor={id} className="flex items-center">
            <input
              type="radio"
              id={id}
              name="mountType"
              onChange={() => setUsbMode(mode)}
              checked={usbMode === mode}
              className="h-3 w-3 rounded-full transition-opacity disabled:opacity-30"
            />
            <span className="ml-2 text-sm font-medium text-slate-900 dark:text-white">{label}</span>
          </label>
        ))}
      </div>
    </div>
  );
}
