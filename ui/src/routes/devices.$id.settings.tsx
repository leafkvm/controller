import { NavLink, Outlet, useLocation, useOutletContext } from "react-router";
import {
  LuSettings,
  LuMouse,
  LuKeyboard,
  LuCommand,
  LuVideo,
  LuGauge,
  LuCpu,
  LuShieldCheck,
  LuWrench,
  LuArrowLeft,
  LuNetwork,
  LuShare2,
  LuWifi,
  LuSquareArrowUp,
  LuKeyRound,
  LuInfo,
  LuScanText,
} from "react-icons/lu";
import React, { useEffect, useRef, useState } from "react";
import { useResizeObserver } from "usehooks-ts";
import {
  CheckCircleIcon,
  ExclamationTriangleIcon,
  InformationCircleIcon,
} from "@heroicons/react/20/solid";
import { useTranslation } from "react-i18next";

import Card from "@/components/Card";
import { LinkButton } from "@/components/Button";
import { FeatureFlag } from "@/components/FeatureFlag";
import LoadingSpinner from "@/components/LoadingSpinner";
import { useUiStore } from "@/hooks/stores";
import { cx } from "@/tv";

import type { DeviceRouteOutletContext } from "./devices.$id";

/* TODO: Migrate to using URLs instead of the global state. To simplify the refactoring, we'll keep the global state for now. */
export default function SettingsRoute() {
  const location = useLocation();
  const { setDisableVideoFocusTrap } = useUiStore();
  const outletContext = useOutletContext<DeviceRouteOutletContext>();
  const scrollContainerRef = useRef<HTMLDivElement>(null);
  const [showLeftGradient, setShowLeftGradient] = useState(false);
  const [showRightGradient, setShowRightGradient] = useState(false);
  const { width = 0 } = useResizeObserver({
    ref: scrollContainerRef as React.RefObject<HTMLDivElement>,
  });
  const { t } = useTranslation();

  // Handle scroll position to show/hide gradients
  const handleScroll = () => {
    if (scrollContainerRef.current) {
      const { scrollLeft, scrollWidth, clientWidth } = scrollContainerRef.current;
      // Show left gradient only if scrolled to the right
      setShowLeftGradient(scrollLeft > 0);
      // Show right gradient only if there's more content to scroll to the right
      setShowRightGradient(scrollLeft < scrollWidth - clientWidth - 1); // -1 for rounding errors
    }
  };

  useEffect(() => {
    // Check initial scroll position
    handleScroll();

    // Add scroll event listener to the container
    const scrollContainer = scrollContainerRef.current;
    if (scrollContainer) {
      scrollContainer.addEventListener("scroll", handleScroll);
    }

    return () => {
      // Clean up event listener
      if (scrollContainer) {
        scrollContainer.removeEventListener("scroll", handleScroll);
      }
    };
  }, [width]);

  useEffect(() => {
    setTimeout(() => {
      setDisableVideoFocusTrap(true);
    }, 500);

    return () => {
      setDisableVideoFocusTrap(false);
    };
  }, [setDisableVideoFocusTrap]);

  return (
    <div className="pointer-events-auto relative mx-auto max-w-4xl translate-x-0 transform text-left dark:text-white">
      <div className="h-full">
        <div className="w-full space-y-4 gap-x-8 gap-y-4 md:grid md:grid-cols-8 md:space-y-0">
          <div className="w-full space-y-4 select-none md:col-span-2">
            <Card className="flex w-full gap-x-4 overflow-hidden p-2 md:flex-col dark:bg-slate-800">
              <div className="md:hidden">
                <LinkButton
                  to=".."
                  size="SM"
                  theme="blank"
                  text={t("Back to KVM")}
                  LeadingIcon={LuArrowLeft}
                  textAlign="left"
                />
              </div>
              <div className="hidden md:block">
                <LinkButton
                  to=".."
                  size="SM"
                  theme="blank"
                  text={t("Back to KVM")}
                  LeadingIcon={LuArrowLeft}
                  textAlign="left"
                  fullWidth
                />
              </div>
            </Card>
            <Card className="relative overflow-hidden">
              {/* Gradient overlay for left side - only visible on mobile when scrolled */}
              <div
                className={cx(
                  "pointer-events-none absolute inset-y-0 left-0 z-10 w-8 bg-linear-to-r from-white to-transparent transition-opacity duration-300 ease-in-out md:hidden dark:from-slate-900",
                  {
                    "opacity-0": !showLeftGradient,
                    "opacity-100": showLeftGradient,
                  },
                )}
              ></div>
              {/* Gradient overlay for right side - only visible on mobile when there's more content */}
              <div
                className={cx(
                  "pointer-events-none absolute inset-y-0 right-0 z-10 w-8 bg-linear-to-l from-white to-transparent transition duration-300 ease-in-out md:hidden dark:from-slate-900",
                  {
                    "opacity-0": !showRightGradient,
                    "opacity-100": showRightGradient,
                  },
                )}
              ></div>
              <div
                ref={scrollContainerRef}
                className="hide-scrollbar relative flex w-full gap-x-4 overflow-x-auto p-2 whitespace-nowrap md:flex-col md:overflow-visible md:whitespace-normal dark:bg-slate-800"
              >
                <div className="shrink-0">
                  <NavLink to="general" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuSettings className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("SettingsGeneral.Title")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="mouse" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 dark:hover:bg-slate-700 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuMouse className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("Mouse")}</h1>
                    </div>
                  </NavLink>
                </div>
                <FeatureFlag minAppVersion="0.4.0" name="Paste text">
                  <div className="shrink-0">
                    <NavLink to="keyboard" className={({ isActive }) => (isActive ? "active" : "")}>
                      <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 dark:hover:bg-slate-700 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                        <LuKeyboard className="h-4.5 w-4.5 shrink-0" />
                        <h1>{t("Keyboard")}</h1>
                      </div>
                    </NavLink>
                  </div>
                </FeatureFlag>
                <div className="shrink-0">
                  <NavLink to="macros" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuCommand className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("SettingsMacros.Title")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="video" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuVideo className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("VideoInput")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="encoding" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuGauge className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("Encoding")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="ocr" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuScanText className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("SettingsOcr.Title")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="hardware" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuCpu className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("Hardware")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="access" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuShieldCheck className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("Access")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="network" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuNetwork className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("Network")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="wlan" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuWifi className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("WLAN")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink
                    to="network-sharing"
                    className={({ isActive }) => (isActive ? "active" : "")}
                  >
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuShare2 className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("Network Sharing")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="vpn" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuKeyRound className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("VPN")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="system" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuInfo className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("SettingsSystemInfo.Title")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="update" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuSquareArrowUp className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("SystemUpdate")}</h1>
                    </div>
                  </NavLink>
                </div>
                <div className="shrink-0">
                  <NavLink to="advanced" className={({ isActive }) => (isActive ? "active" : "")}>
                    <div className="flex items-center gap-x-2 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-slate-100 in-[.active]:bg-blue-50 in-[.active]:text-blue-700! md:in-[.active]:bg-transparent dark:hover:bg-slate-700 dark:in-[.active]:bg-blue-900 dark:in-[.active]:text-blue-200! dark:md:in-[.active]:bg-transparent">
                      <LuWrench className="h-4.5 w-4.5 shrink-0" />
                      <h1>{t("Advanced")}</h1>
                    </div>
                  </NavLink>
                </div>
              </div>
            </Card>
          </div>
          <div className="w-full md:col-span-6">
            {/* <AutoHeight> */}
            <Card className="dark:bg-slate-800">
              <div
                className="space-y-4 px-8 py-6"
                style={{ animationDuration: "0.7s" }}
                key={location.pathname} // This is a workaround to force the animation to run when the route changes
              >
                <Outlet context={outletContext} />
              </div>
            </Card>
            {/* </AutoHeight> */}
          </div>
        </div>
      </div>
    </div>
  );
}

type Variant = "danger" | "success" | "warning" | "info";

const variantConfig = {
  danger: {
    icon: ExclamationTriangleIcon,
    iconClass: "text-red-600 dark:text-red-400",
    textClass: "text-red-600 dark:text-red-400",
  },
  success: {
    icon: CheckCircleIcon,
    iconClass: "text-green-600 dark:text-green-400",
    textClass: "text-green-700 dark:text-green-400",
  },
  warning: {
    icon: ExclamationTriangleIcon,
    iconClass: "text-yellow-600 dark:text-yellow-300",
    textClass: "text-yellow-700 dark:text-yellow-300",
  },
  info: {
    icon: InformationCircleIcon,
    iconClass: "text-blue-500 dark:text-blue-300",
    textClass: "text-blue-600 dark:text-blue-300",
  },
} as Record<
  Variant,
  {
    icon: React.ElementType;
    iconClass: string;
    textClass: string;
  }
>;

interface SettingsItemProps {
  readonly title: string;
  /** Shown before the title. */
  readonly leadingIcon?: React.ElementType;
  /** Shown after the title. */
  readonly status?: React.ReactNode;
  readonly description: string | React.ReactNode;
  readonly badge?: string;
  readonly className?: string;
  readonly loading?: boolean;
  readonly children?: React.ReactNode;
  readonly variant?: Variant;
}
export function SettingsItem(props: SettingsItemProps) {
  const { title, description, badge, children, className, loading, variant } = props;
  const LeadingIcon = props.leadingIcon;

  // const { icon: Icon, iconClass, iconBgClass, buttonTheme } = (variant && variantConfig[variant]) || {};
  /*
  const icon = variant ? (

  ) : null;
   */
  let icon = null;
  let titleClass = "";
  if (variant) {
    const { icon: Icon, iconClass, textClass } = variantConfig[variant];
    icon = <Icon aria-hidden="true" className={cx("size-5", iconClass)} />;
    titleClass = textClass;
  }

  return (
    <div className={cx("flex items-center justify-between gap-x-8 rounded select-none", className)}>
      <div className="space-y-0.5">
        <div className="flex items-center gap-x-2">
          <div className="flex items-center text-base font-semibold text-black dark:text-white">
            {LeadingIcon && (
              <LeadingIcon
                aria-hidden="true"
                className="mr-2 size-5 shrink-0 text-slate-600 dark:text-slate-300"
              />
            )}
            <span className={titleClass}>{title}</span>
            {props.status}
            {badge && (
              <span className="ml-2 rounded-full bg-red-500 px-2 py-1 text-[0.625rem] leading-none font-medium text-white dark:border dark:border-red-700 dark:bg-red-800 dark:text-red-50">
                {badge}
              </span>
            )}
          </div>
          {icon}
          {loading && <LoadingSpinner className="h-4 w-4 text-blue-500" />}
        </div>
        <div className="text-sm text-slate-700 dark:text-slate-300">{description}</div>
      </div>
      {children ? <div>{children}</div> : null}
    </div>
  );
}
