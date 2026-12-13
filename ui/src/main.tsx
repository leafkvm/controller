import ReactDOM from "react-dom/client";
import "./index.css";
import {
  createBrowserRouter,
  isRouteErrorResponse,
  Navigate,
  redirect,
  RouterProvider,
  useRouteError,
} from "react-router";
import { ExclamationTriangleIcon } from "@heroicons/react/16/solid";

import { DEVICE_API } from "@/ui.config";
import { deviceStatus } from "@/api/index";
import i18n from "@/i18n";
import Card from "@components/Card";
import EmptyCard from "@components/EmptyCard";
import NotFoundPage from "@components/NotFoundPage";
import DeviceRoute from "@routes/devices.$id";
import SettingsAccessIndexRoute from "@routes/devices.$id.settings.access._index";
import RebootedRoute from "@routes/devices.$id.rebooted";
import Notifications from "@/notifications";
import { installGlobalErrorReporting } from "@/hooks/useKvmClient";
import { applyTransportFromUrl } from "@/lib/transport";
import { installUiScale } from "@/lib/ui-scale";
import SettingsRoute from "@routes/devices.$id.settings";
import SettingsMouseRoute from "@routes/devices.$id.settings.mouse";
import SettingsKeyboardRoute from "@routes/devices.$id.settings.keyboard";
import SettingsAdvancedRoute from "@routes/devices.$id.settings.advanced";
import SettingsHardwareRoute from "@routes/devices.$id.settings.hardware";
import SettingsVideoRoute from "@routes/devices.$id.settings.video";
import SettingsVideoEdidAddRoute from "@routes/devices.$id.settings.video.edid.add";
import SettingsEncodingRoute from "@routes/devices.$id.settings.encoding";
import SettingsOcrRoute from "@routes/devices.$id.settings.ocr";
import SettingsVpnRoute from "@routes/devices.$id.vpn";
import SettingsVpnInstallerRoute from "@routes/devices.$id.vpn.installer";
import SettingsGeneralIndexRoute from "@routes/devices.$id.settings.general._index";
import SettingsNetworkRoute from "@routes/devices.$id.settings.network";
import SettingsNetworkSharingRoute from "@routes/devices.$id.settings.network-sharing";
import SecurityAccessLocalAuthRoute from "@routes/devices.$id.settings.access.local-auth";
import { MacrosSection } from "@/components/MacrosSection";
import SettingsMacrosAddRoute from "@routes/devices.$id.settings.macros.add";
import SettingsMacrosEditRoute from "@routes/devices.$id.settings.macros.edit";
import SettingsWlanRoute from "@routes/devices.$id.settings.wlan";
import SettingsUpdateRoute from "@routes/devices.$id.settings.update";
import SettingsSystemInfoRoute from "@routes/devices.$id.settings.system";
import SettingsLicensesRoute from "@routes/devices.$id.settings.licenses";
// Standalone protocol test/debug panel. Registered at the top level
// so it sits outside the device layout, its loaders and its providers.
import TestUiRoute from "@routes/test-ui";

import MountStorageRoute from "./routes/devices.$id.mount.storage";
import MountUrlRoute from "./routes/devices.$id.mount.url";

applyTransportFromUrl();
installUiScale();

// The device's configured UI language otherwise arrives with the property
// burst, i.e. only once a session is up — which left everything shown
// before sign-in (the auth overlay, the reboot page) in whatever language
// the browser guessed. /api/status carries it without a token, so apply it
// as soon as it answers. Deliberately not awaited: first paint should not
// wait on the network, and i18next re-renders on a language change.
// A null language means "auto", where the browser's detection already
// stands, and the post-session effect in devices.$id.tsx stays the
// authority once the burst lands.
void deviceStatus(DEVICE_API)
  .then(status => {
    if (!status.language || status.language === i18n.resolvedLanguage) return;
    return i18n.changeLanguage(status.language);
  })
  .catch(() => undefined); // an unreachable device is the device route's problem to report

const router = createBrowserRouter([
  {
    path: "/rebooted",
    element: <RebootedRoute mode="reboot" />,
  },
  {
    path: "/test-ui",
    element: <TestUiRoute />,
  },
  {
    path: "/reset",
    element: <RebootedRoute mode="reset" />,
  },
  {
    path: "/boot-menu",
    element: <RebootedRoute mode="menu" />,
  },
  {
    path: "/",
    errorElement: <ErrorBoundary />,
    element: <DeviceRoute />,
    HydrateFallback: () => <div className="p-4">Loading...</div>,
    children: [
      { path: "mount", element: <Navigate to="url" replace /> },
      {
        path: "mount/url",
        element: <MountUrlRoute />,
      },
      ...(ONBOARD_STORAGE_EMULATION_ENABLED
        ? [{ path: "mount/storage", element: <MountStorageRoute /> }]
        : []),
      {
        path: "settings",
        element: <SettingsRoute />,
        children: [
          {
            index: true,
            loader: () => redirect("/settings/general"),
          },
          {
            path: "general",
            element: <SettingsGeneralIndexRoute />,
          },
          {
            path: "mouse",
            element: <SettingsMouseRoute />,
          },
          {
            path: "keyboard",
            element: <SettingsKeyboardRoute />,
          },
          {
            path: "macros",
            children: [
              { index: true, element: <MacrosSection /> },
              { path: "add", element: <SettingsMacrosAddRoute /> },
              { path: ":macroId/edit", element: <SettingsMacrosEditRoute /> },
            ],
          },
          {
            path: "advanced",
            element: <SettingsAdvancedRoute />,
          },
          {
            path: "licenses",
            element: <SettingsLicensesRoute />,
          },
          {
            path: "hardware",
            element: <SettingsHardwareRoute />,
          },
          {
            path: "ocr",
            element: <SettingsOcrRoute />,
          },
          {
            path: "network",
            element: <SettingsNetworkRoute />,
          },
          {
            path: "network-sharing",
            element: <SettingsNetworkSharingRoute />,
          },
          {
            path: "wlan",
            element: <SettingsWlanRoute />,
          },
          {
            path: "system",
            element: <SettingsSystemInfoRoute />,
          },
          {
            path: "update",
            element: <SettingsUpdateRoute />,
          },
          {
            path: "vpn",
            children: [
              {
                index: true,
                element: <SettingsVpnRoute />,
              },
              {
                path: "install-tailscale",
                element: <SettingsVpnInstallerRoute type="tailscale" />,
              },
            ],
          },
          {
            path: "access",
            children: [
              {
                index: true,
                element: <SettingsAccessIndexRoute />,
              },
              {
                path: "local-auth",
                element: <SecurityAccessLocalAuthRoute />,
              },
            ],
          },
          {
            path: "video",
            children: [
              {
                index: true,
                element: <SettingsVideoRoute />,
              },
              {
                path: "edid/add",
                element: <SettingsVideoEdidAddRoute />,
              },
            ],
          },
          {
            path: "encoding",
            element: <SettingsEncodingRoute />,
          },
        ],
      },
    ],
  },
]);

document.addEventListener("DOMContentLoaded", () => {
  installGlobalErrorReporting();
  ReactDOM.createRoot(document.getElementById("root")!).render(
    <>
      <RouterProvider router={router} />
      <Notifications
        toastOptions={{
          className:
            "rounded-sm border-none bg-white text-black shadow-sm outline-1 outline-slate-800/30",
        }}
        max={2}
      />
    </>,
  );
});

// eslint-disable-next-line react-refresh/only-export-components
function ErrorBoundary() {
  const error = useRouteError();

  // eslint-disable-next-line @typescript-eslint/ban-ts-comment
  // @ts-expect-error
  const errorMessage = error?.data?.error?.message || error?.message;
  if (isRouteErrorResponse(error)) {
    if (error.status === 404) return <NotFoundPage />;
  }

  return (
    <div className="h-full w-full">
      <div className="flex h-full items-center justify-center">
        <div className="w-full max-w-2xl">
          <EmptyCard
            IconElm={ExclamationTriangleIcon}
            headline="Oh no!"
            description="Something went wrong. Please try again later or contact support"
            BtnElm={
              errorMessage && (
                <Card>
                  <div className="flex items-center font-mono">
                    <div className="flex p-2 text-black dark:text-white">
                      <span className="text-sm">{errorMessage}</span>
                    </div>
                  </div>
                </Card>
              )
            }
          />
        </div>
      </div>
    </div>
  );
}
