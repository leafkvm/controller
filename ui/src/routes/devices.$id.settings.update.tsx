import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { LuChevronDown, LuChevronUp } from "react-icons/lu";
import { flexRender } from "@tanstack/react-table";
// TanStack Table v9 renamed the v8 surface; `/legacy` is its drop-in compat layer.
import {
  getCoreRowModel,
  useLegacyTable as useReactTable,
  type LegacyColumnDef as ColumnDef,
} from "@tanstack/react-table/legacy";

import { Button } from "@components/Button";
import notifications from "@/notifications";
import { formatters } from "@/utils";
import { RebootMode } from "@/api/gen/system_pb";
import type { OtaUpdateInfo } from "@/api/gen/ota_pb";
import { request, useSessionGeneration } from "@/hooks/useKvmClient";
import { useProperty } from "@/hooks/useProperty";
import InputField from "@components/InputField";
import { SettingsPageHeader } from "@components/SettingsPageheader";
import { useDeviceStore } from "@/hooks/stores";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@components/ui/collapsible";
import Checkbox from "@components/Checkbox";
import TransferProgress from "@components/TransferProgress";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";

import { SettingsItem } from "./devices.$id.settings";

function getLastNonEmptyLine(content: string): string | null {
  if (!content) {
    return null;
  }

  const lines = content.split("\n");

  // Iterate backwards from the end of the array
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = lines[i];

    // Check if the line is not just whitespace
    if (line.trim() !== "") {
      return line;
    }
  }

  // No non-empty lines were found
  return null;
}

/** What start_ota takes: an update id from the check result (the device
 * resolves the download itself), or a file-store path for a manual
 * update from an image already on the device. */
type OtaSource = { case: "updateId"; value: string } | { case: "path"; value: string };

export default function SettingsUpdateRoute() {
  const { t } = useTranslation();

  const [advancedMode, _setAdvancedMode] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [customPathEnable, _setCustomPathEnable] = useState(false);
  const [customPath, setCustomPath] = useState("");
  const [customVersionEnable, _setCustomVersionEnable] = useState(false);
  const [chosenUpdateId, setSelectedUpdateId] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);

  function setCustomPathEnable(value: boolean) {
    if (value) {
      _setCustomVersionEnable(false);
    }
    _setCustomPathEnable(value);
  }

  function setCustomVersionEnable(value: boolean) {
    if (value) {
      _setCustomPathEnable(false);
    }
    _setCustomVersionEnable(value);
  }

  // Progress is pushed as `Property.ota_state` — the 300 ms `getOtaState`
  // poll is gone, and so is the "clear the status before starting" trick
  // (the property is the truth, and it re-pushes as soon as OTA starts).
  const status = useProperty("otaState");

  const [isLogOpen, setIsLogOpen] = useState(false);

  const [noSwitchAb, setNoSwitchAb] = useState(false);

  function setAdvancedMode(value: boolean) {
    _setAdvancedMode(value);
    if (!value) {
      setNoSwitchAb(false);
      setCustomPathEnable(false);
      setCustomVersionEnable(false);
    }
  }

  const { navigateTo } = useDeviceUiNavigation();
  const reboot = useCallback(async () => {
    const outcome = await request({ case: "reboot", value: { mode: RebootMode.NORMAL } });
    if (!outcome.ok) return;
    setTimeout(() => {
      navigateTo("/rebooted");
    }, 300);
  }, [navigateTo]);

  const isActive = status?.running ?? false;
  const cancelable = status?.write?.done || status?.running;

  const systemVersion = useDeviceStore(state => state.systemVersion);

  // The update check runs on the device (it queries the prod server
  // itself); this page only asks for one and renders the pushed result.
  const checkState = useProperty("otaUpdateCheckState");
  const updates = useMemo(() => checkState?.updates ?? [], [checkState]);
  const checkError = checkState?.error ?? null;
  // Loading until the device has completed a check in the mode this page
  // is showing — the effect below requests one on mount and on every
  // mode switch.
  const loading =
    !checkError &&
    (!checkState ||
      checkState.checking ||
      checkState.checkedAtMs === undefined ||
      checkState.showAll !== customVersionEnable);

  const generation = useSessionGeneration();
  const checkForUpdates = useCallback(
    (showAll: boolean) =>
      // Ack only; the result arrives as an `ota_update_check_state` push.
      // A failure is shown on the page.
      request({ case: "checkOtaUpdates", value: { showAll } }, { quiet: true }).then(outcome => {
        if (!outcome.ok) setErrorMessage(outcome.error);
      }),
    [],
  );

  useEffect(() => {
    if (generation === 0) return;
    void checkForUpdates(customVersionEnable);
  }, [generation, customVersionEnable, checkForUpdates]);

  // The row picked in the custom version list; the first one until the
  // user picks another, or when the picked one is no longer listed.
  const selectedUpdateId =
    !customVersionEnable || updates.length === 0
      ? null
      : updates.some(update => update.id === chosenUpdateId)
        ? chosenUpdateId
        : updates[0].id;

  const selectedUpdate = useMemo(() => {
    if (selectedUpdateId === null) return null;
    return updates.find(update => update.id === selectedUpdateId) ?? null;
  }, [selectedUpdateId, updates]);

  async function update(source: OtaSource) {
    setStarting(true);
    // A failure is shown on the page.
    const outcome = await request(
      { case: "startOta", value: { source, noSwitchAb } },
      { quiet: true },
    );
    setStarting(false);
    if (!outcome.ok) {
      setErrorMessage(outcome.error);
      return;
    }
    setErrorMessage(null);
    notifications.success(t("SettingsUpdate.UpdateStarted"));
    // Progress arrives as `ota_state` pushes.
  }

  async function cancel() {
    const outcome = await request({ case: "cancelOta", value: {} });
    if (!outcome.ok) return;
    notifications.success(t("SettingsUpdate.Canceled"));
  }

  async function startSimpleModeUpdate() {
    if (isActive) return;
    const targetUpdateId = customVersionEnable ? selectedUpdateId : (updates[0]?.id ?? null);

    if (targetUpdateId === null) {
      setErrorMessage(t("SettingsUpdate.NoFirmwareSelected"));
      return;
    }

    // The device resolves the download URL for this id itself, via the
    // prod-server challenge — no client-side firmware-URL step anymore.
    await update({ case: "updateId", value: targetUpdateId });
  }

  const update_successful = status?.write?.done && status.write.successful;

  let simpleModeWidget;
  if (update_successful) {
    simpleModeWidget = (
      <SettingsItem
        title={t("SettingsUpdate.UpdateSuccessful.Title")}
        description={t("SettingsUpdate.UpdateSuccessful.Description")}
        variant="warning"
      >
        <Button
          size="SM"
          theme="primary"
          text={t("SettingsUpdate.Reboot")}
          onClick={() => reboot()}
        />
      </SettingsItem>
    );
  } else if (isActive) {
    simpleModeWidget = (
      <SettingsItem
        title={t("SettingsUpdate.InProgress.Title")}
        description={t("SettingsUpdate.InProgress.Description")}
        loading={true}
      >
        {cancelable && (
          <Button
            size="MD"
            theme="light"
            text={t("SettingsUpdate.CancelUpdate")}
            onClick={() => cancel()}
          />
        )}
      </SettingsItem>
    );
  } else if (status && status.error) {
    simpleModeWidget = (
      <SettingsItem
        title={t("SettingsUpdate.Failed.Title")}
        description={t("SettingsUpdate.Failed.Description", { error: status.error })}
        variant="danger"
      >
        <Button size="MD" theme="light" text={t("SettingsUpdate.Retry")} onClick={() => cancel()} />
      </SettingsItem>
    );
  } else if (!customPathEnable) {
    if (loading) {
      simpleModeWidget = (
        <SettingsItem
          title={t("SettingsUpdate.Checking.Title")}
          description={t("SettingsUpdate.Checking.Description")}
          loading={true}
        ></SettingsItem>
      );
    } else if (customVersionEnable) {
      simpleModeWidget = (
        <SettingsItem
          title={t("SettingsUpdate.UpdateToCustom.Title")}
          description={selectedUpdate ? undefined : t("SettingsUpdate.UpdateToCustom.NoAdditional")}
        >
          <Button
            size="SM"
            theme="light"
            text={t("SettingsUpdate.StartUpdate")}
            loading={starting}
            disabled={!selectedUpdate || isActive}
            onClick={() => startSimpleModeUpdate()}
          />
        </SettingsItem>
      );
    } else if (updates.length > 0) {
      simpleModeWidget = (
        <SettingsItem
          title={t("SettingsUpdate.UpdateAvailable.Title")}
          description={t("SettingsUpdate.UpdateAvailable.Description", {
            version: updates[0].name ?? String(updates[0].version),
            current: systemVersion,
          })}
          variant="info"
        >
          <Button
            size="SM"
            theme="light"
            text={t("SettingsUpdate.UpdateNow")}
            loading={starting}
            onClick={() => startSimpleModeUpdate()}
          />
        </SettingsItem>
      );
    } else {
      simpleModeWidget = (
        <SettingsItem
          title={t("SettingsUpdate.UpToDate.Title")}
          description={t("SettingsUpdate.UpToDate.Description", { current: systemVersion })}
          variant="success"
        >
          <Button
            size="SM"
            theme="light"
            text={t("SettingsUpdate.CheckAgain")}
            onClick={() => checkForUpdates(customVersionEnable)}
          />
        </SettingsItem>
      );
    }
  } else {
    simpleModeWidget = (
      <div className="mt-2 flex items-center gap-3">
        <div className="flex-grow">
          <InputField
            size="SM"
            type="text"
            placeholder={t("SettingsUpdate.CustomPath.Placeholder")}
            value={customPath}
            onChange={e => setCustomPath(e.target.value)}
          />
        </div>
        <div>
          <Button
            size="SM"
            theme="light"
            text={t("SettingsUpdate.StartUpdate")}
            loading={starting}
            disabled={!customPath || isActive}
            onClick={() => {
              if (!customPath || isActive) return;
              void update({ case: "path", value: customPath });
            }}
          />
        </div>
      </div>
    );
  }

  const updateColumns = useMemo<ColumnDef<OtaUpdateInfo>[]>(
    () => [
      {
        id: "select",
        header: "",
        cell: ({ row }) => (
          <div className="flex justify-center">
            <input
              type="radio"
              name="selected-update"
              className="h-4 w-4"
              checked={row.original.id === selectedUpdateId}
              onChange={() => setSelectedUpdateId(row.original.id)}
            />
          </div>
        ),
        enableHiding: false,
        enableSorting: false,
      },
      {
        accessorKey: "name",
        header: t("SettingsUpdate.Table.Headers.Version"),
        cell: ({ row }) => (
          <div className="flex flex-wrap items-center gap-2 font-medium">
            <span>{row.original.name ?? String(row.original.version)}</span>
            {row.original.channels.map(channel => (
              <span
                key={channel}
                className="rounded-full bg-blue-100 px-2 py-0.5 text-xs font-normal text-blue-800 dark:bg-muted dark:text-muted-foreground"
              >
                {channel}
              </span>
            ))}
          </div>
        ),
      },
      {
        accessorKey: "typ",
        header: t("SettingsUpdate.Table.Headers.Type"),
        cell: ({ row }) => row.original.typ,
      },
      {
        accessorKey: "time",
        header: t("SettingsUpdate.Table.Headers.Published"),
        cell: ({ row }) => {
          const { time } = row.original;
          if (!time) {
            return <span className="text-muted-foreground">—</span>;
          }
          const date = new Date(time);
          if (Number.isNaN(date.valueOf())) {
            return <span className="text-muted-foreground">—</span>;
          }
          return (
            <span className="text-xs">
              {formatters.date(date, { month: "short", day: "numeric", year: "numeric" })}
            </span>
          );
        },
      },
    ],
    [selectedUpdateId, t],
  );

  const updatesTableInstance = useReactTable({
    data: updates,
    columns: updateColumns,
    getCoreRowModel: getCoreRowModel(),
  });

  const updatesTableMarkup = customVersionEnable ? (
    updates.length > 0 ? (
      <div className="space-y-2">
        <div className="overflow-hidden rounded-md border">
          <Table>
            <TableHeader>
              {updatesTableInstance.getHeaderGroups().map(headerGroup => (
                <TableRow key={headerGroup.id}>
                  {headerGroup.headers.map(header => (
                    <TableHead key={header.id}>
                      {header.isPlaceholder
                        ? null
                        : flexRender(header.column.columnDef.header, header.getContext())}
                    </TableHead>
                  ))}
                </TableRow>
              ))}
            </TableHeader>
            <TableBody>
              {updatesTableInstance.getRowModel().rows.length ? (
                updatesTableInstance.getRowModel().rows.map(row => (
                  <TableRow
                    key={row.id}
                    data-state={row.original.id === selectedUpdateId ? "selected" : undefined}
                    className="cursor-pointer hover:bg-muted dark:hover:bg-white/10 dark:data-[state=selected]:bg-white/10 dark:data-[state=selected]:hover:bg-white/10"
                    onClick={() => setSelectedUpdateId(row.original.id)}
                  >
                    {row.getVisibleCells().map(cell => (
                      <TableCell key={cell.id}>
                        {flexRender(cell.column.columnDef.cell, cell.getContext())}
                      </TableCell>
                    ))}
                  </TableRow>
                ))
              ) : (
                <TableRow>
                  <TableCell colSpan={updateColumns.length} className="h-16 text-center text-sm">
                    {t("SettingsUpdate.Table.NoAlternativeVersions")}
                  </TableCell>
                </TableRow>
              )}
            </TableBody>
          </Table>
        </div>
      </div>
    ) : (
      <div className="text-sm text-slate-500">
        {t("SettingsUpdate.Table.NoAlternativeVersions")}
      </div>
    )
  ) : null;

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsUpdate.Title")}
        description={t("SettingsUpdate.Description")}
      />

      {(errorMessage ?? checkError) && (
        <div className="text-sm text-red-500">
          {t("SettingsUpdate.ErrorPrefix")} {errorMessage ?? checkError}
        </div>
      )}

      {simpleModeWidget}

      {!isActive && !update_successful && !starting && updatesTableMarkup}

      <div className="space-y-4"></div>

      <div className="mt-2 flex items-center justify-between gap-x-1">
        <div className="grow">
          {status && (
            <div className="space-y-4">
              {!status.download && !status.write && (
                <div>{t("SettingsUpdate.Status.NotInProgress")}</div>
              )}
              {status.download && !status.write && (
                <div>
                  <div className="mb-1 flex items-center justify-between">
                    <span className="text-sm font-semibold text-slate-700 dark:text-slate-300">
                      {t("SettingsUpdate.Status.Downloading")}
                    </span>
                  </div>
                  <TransferProgress progress={status.download.progress} />
                </div>
              )}

              {status.write && !status.write.done && (
                <div>
                  <div className="mb-1 flex items-center justify-between">
                    <span className="text-sm font-semibold text-slate-700 dark:text-slate-300">
                      {t("SettingsUpdate.Status.Writing")}
                    </span>
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
        <div></div>
      </div>
      {status?.write && (
        <Collapsible open={isLogOpen} onOpenChange={setIsLogOpen} className="flex flex-col gap-2">
          <div className="flex items-center justify-between gap-4">
            <div className="space-y-0.5">
              <div className="text-xs text-slate-200 dark:text-slate-300">
                {t("SettingsUpdate.Log")}
              </div>
              <div className="font-mono text-sm font-semibold">
                {getLastNonEmptyLine(status.write.messages)}
              </div>
            </div>
            <CollapsibleTrigger asChild>
              <Button
                theme="light"
                size="XS"
                TrailingIcon={isLogOpen ? LuChevronUp : LuChevronDown}
              />
            </CollapsibleTrigger>
          </div>
          <CollapsibleContent className="overflow-hidden transition-all data-[state=closed]:animate-collapsible-up data-[state=open]:animate-collapsible-down">
            <div className="mt-2 flex items-center justify-between gap-x-8">
              <pre className="mt-2 text-sm text-wrap text-slate-700 dark:text-slate-300">
                {status.write.messages}
              </pre>
            </div>
          </CollapsibleContent>
        </Collapsible>
      )}
      <div className="h-px w-full bg-slate-800/10 dark:bg-slate-300/20" />

      <Collapsible
        open={advancedMode}
        onOpenChange={setAdvancedMode}
        className="flex flex-col gap-2"
      >
        <div className="flex items-center justify-between gap-4">
          <div className="space-y-0.5">
            <h4 className="font-semibold">{t("SettingsUpdate.Advanced.Title")}</h4>
          </div>
          <CollapsibleTrigger asChild>
            <Button
              theme="light"
              size="XS"
              TrailingIcon={advancedMode ? LuChevronUp : LuChevronDown}
            />
          </CollapsibleTrigger>
        </div>

        <CollapsibleContent className="overflow-hidden transition-all data-[state=closed]:animate-collapsible-up data-[state=open]:animate-collapsible-down">
          <div className="space-y-4 p-2">
            <SettingsItem
              title={t("SettingsUpdate.Advanced.NoSwitch.Title")}
              description={t("SettingsUpdate.Advanced.NoSwitch.Description")}
            >
              <Checkbox checked={noSwitchAb} onChange={e => setNoSwitchAb(e.target.checked)} />
            </SettingsItem>
            <SettingsItem
              title={t("SettingsUpdate.Advanced.CustomImage.Title")}
              description={t("SettingsUpdate.Advanced.CustomImage.Description")}
            >
              <Checkbox
                checked={customPathEnable}
                onChange={e => setCustomPathEnable(e.target.checked)}
              />
            </SettingsItem>
            <SettingsItem
              title={t("SettingsUpdate.Advanced.MoreVersions.Title")}
              description={t("SettingsUpdate.Advanced.MoreVersions.Description")}
            >
              <Checkbox
                checked={customVersionEnable}
                onChange={e => setCustomVersionEnable(e.target.checked)}
              />
            </SettingsItem>
            {update_successful && (
              <SettingsItem
                title={t("SettingsUpdate.Advanced.CancelSuccessful.Title")}
                description=""
              >
                <Button
                  size="MD"
                  theme="light"
                  text={t("SettingsUpdate.Advanced.CancelSuccessful.Button")}
                  onClick={() => cancel()}
                />
              </SettingsItem>
            )}
          </div>
        </CollapsibleContent>
      </Collapsible>
    </div>
  );
}
