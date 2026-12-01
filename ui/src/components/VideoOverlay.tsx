import React from "react";
import { useTranslation } from "react-i18next";
import { ExclamationTriangleIcon } from "@heroicons/react/24/solid";
import { ArrowPathIcon, ArrowRightIcon } from "@heroicons/react/16/solid";
import { motion, AnimatePresence } from "framer-motion";
import { LuPlay } from "react-icons/lu";
import { BsMouseFill } from "react-icons/bs";

import { Button, LinkButton } from "@components/Button";
import LoadingSpinner from "@components/LoadingSpinner";
import Card, { GridCard } from "@components/Card";
import ConnectionTransportSelector from "@/components/ConnectionTransportSelector";
import { cx } from "@/tv";
import { useProperty } from "@/hooks/useProperty";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { inputStatusText } from "@/lib/videoDiagnostics";

interface OverlayContentProps {
  readonly children: React.ReactNode;
  readonly cardClassName?: string;
  readonly contentClassName?: string;
}
function OverlayContent({ children, cardClassName, contentClassName }: OverlayContentProps) {
  return (
    <GridCard cardClassName={cx("pointer-events-auto max-h-full outline-hidden!", cardClassName)}>
      <div
        className={cx(
          "flex h-full min-h-0 w-full flex-col items-center justify-center rounded-md border border-slate-800/30 dark:border-slate-300/20",
          contentClassName,
        )}
      >
        {children}
      </div>
    </GridCard>
  );
}

interface GoldenOverlayPanelProps {
  readonly children: React.ReactNode;
  readonly actionSlot?: React.ReactNode;
  readonly className?: string;
}

function GoldenOverlayPanel({ children, actionSlot, className }: GoldenOverlayPanelProps) {
  return (
    <div className={cx("w-full max-w-md", className)}>
      <div className="rounded-2xl border border-yellow-200/80 bg-white/95 px-5 py-5 text-center shadow-sm backdrop-blur-xs dark:border-yellow-700/50 dark:bg-slate-900/80">
        {children}
      </div>
      {actionSlot ? (
        <div className="mt-4 flex flex-wrap items-center justify-center gap-2">{actionSlot}</div>
      ) : null}
    </div>
  );
}

interface ConnectionIssueContentProps {
  readonly actionSlot: React.ReactNode;
}

function ConnectionIssueContent({ actionSlot }: ConnectionIssueContentProps) {
  const { t } = useTranslation();

  return (
    <OverlayContent cardClassName="h-full w-full" contentClassName="justify-center">
      <div className="flex h-full min-h-0 w-full items-center justify-center overflow-y-auto px-4 py-4 sm:px-6 sm:py-6">
        <GoldenOverlayPanel
          className="max-w-xl"
          actionSlot={
            <>
              {actionSlot}
              <ConnectionTransportSelector variant="switch" />
            </>
          }
        >
          <div className="flex flex-col items-center gap-3">
            <ExclamationTriangleIcon className="h-10 w-10 shrink-0 text-yellow-500 sm:h-12 sm:w-12" />
            <div className="space-y-3 text-sm text-slate-700 dark:text-slate-300">
              <div className="space-y-2 text-black dark:text-white">
                <h2 className="text-lg font-bold sm:text-xl">{t("Connection Issue Detected")}</h2>
                <ul className="mx-auto list-disc space-y-1.5 pl-4 text-left">
                  <li>{t("Verify that the device is powered on and properly connected")}</li>
                  <li>{t("Check all cable connections for any loose or damaged wires")}</li>
                  <li>{t("Ensure your network connection is stable and active")}</li>
                  <li>{t("Try restarting both the device and your computer")}</li>
                </ul>
              </div>
            </div>
          </div>
        </GoldenOverlayPanel>
      </div>
    </OverlayContent>
  );
}

interface LoadingOverlayProps {
  readonly show: boolean;
}

export function LoadingVideoOverlay({ show }: LoadingOverlayProps) {
  const { t } = useTranslation();

  return (
    <AnimatePresence>
      {show && (
        <motion.div
          className="aspect-video h-full w-full"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{
            duration: show ? 0.3 : 0.1,
            ease: "easeInOut",
          }}
        >
          <OverlayContent>
            <div className="flex flex-col items-center justify-center gap-y-1">
              <div className="animate flex h-12 w-12 items-center justify-center">
                <LoadingSpinner className="h-8 w-8 text-blue-800 dark:text-blue-200" />
              </div>
              <p className="text-center text-sm text-slate-700 dark:text-slate-300">
                {t("Loading video stream...")}
              </p>
            </div>
          </OverlayContent>
        </motion.div>
      )}
    </AnimatePresence>
  );
}

interface LoadingConnectionOverlayProps {
  readonly show: boolean;
  readonly text: string;
}
export function LoadingConnectionOverlay({ show, text }: LoadingConnectionOverlayProps) {
  return (
    <AnimatePresence>
      {show && (
        <motion.div
          className="flex h-full w-full items-center justify-center p-2 sm:p-4"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0, transition: { duration: 0 } }}
          transition={{
            duration: 0.4,
            ease: "easeInOut",
          }}
        >
          <GoldenOverlayPanel>
            <div className="flex flex-col items-center justify-center gap-y-1">
              <div className="animate flex h-12 w-12 items-center justify-center">
                <LoadingSpinner className="h-8 w-8 text-blue-800 dark:text-blue-200" />
              </div>
              <p className="text-center text-sm text-slate-700 dark:text-slate-300">{text}</p>
            </div>
          </GoldenOverlayPanel>
        </motion.div>
      )}
    </AnimatePresence>
  );
}

interface ConnectionErrorOverlayProps {
  readonly show: boolean;
  readonly setupPeerConnection: () => Promise<void>;
}

export function ConnectionFailedOverlay({
  show,
  setupPeerConnection,
}: ConnectionErrorOverlayProps) {
  const { t } = useTranslation();

  return (
    <AnimatePresence>
      {show && (
        <motion.div
          className="flex h-full w-full items-center justify-center p-2 sm:p-4"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0, transition: { duration: 0 } }}
          transition={{
            duration: 0.4,
            ease: "easeInOut",
          }}
        >
          <ConnectionIssueContent
            actionSlot={
              <>
                <LinkButton
                  to={"https://kvm.rs/guide/start/troubleshooting/"}
                  theme="primary"
                  text={t("Troubleshooting Guide")}
                  TrailingIcon={ArrowRightIcon}
                  size="SM"
                />
                <Button
                  onClick={() => setupPeerConnection()}
                  LeadingIcon={ArrowPathIcon}
                  text={t("Try again")}
                  size="SM"
                  theme="light"
                />
              </>
            }
          />
        </motion.div>
      )}
    </AnimatePresence>
  );
}

interface PeerConnectionDisconnectedOverlay {
  readonly show: boolean;
}

export function PeerConnectionDisconnectedOverlay({ show }: PeerConnectionDisconnectedOverlay) {
  const { t } = useTranslation();

  return (
    <AnimatePresence>
      {show && (
        <motion.div
          className="flex h-full w-full items-center justify-center p-2 sm:p-4"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0, transition: { duration: 0 } }}
          transition={{
            duration: 0.4,
            ease: "easeInOut",
          }}
        >
          <ConnectionIssueContent
            actionSlot={
              <Card className="w-full sm:w-auto">
                <div className="flex items-center gap-x-2 p-4">
                  <LoadingSpinner className="h-4 w-4 text-blue-800 dark:text-blue-200" />
                  <p className="text-sm text-slate-700 dark:text-slate-300">
                    {t("Retrying connection...")}
                  </p>
                </div>
              </Card>
            }
          />
        </motion.div>
      )}
    </AnimatePresence>
  );
}

interface HDMIErrorOverlayProps {
  readonly show: boolean;
  readonly hdmiState: string;
}

function HDMIErrorContent({
  title,
  summary,
  items,
  actionSlot,
}: {
  readonly title: string;
  /** How far the receiver got, from `video_input_state`. */
  readonly summary?: string;
  readonly items: string[];
  readonly actionSlot?: React.ReactNode;
}) {
  return (
    <OverlayContent cardClassName="h-full w-full" contentClassName="justify-center">
      <div className="flex h-full min-h-0 w-full items-center justify-center overflow-y-auto px-4 py-4 sm:px-6 sm:py-6">
        <GoldenOverlayPanel actionSlot={actionSlot}>
          <div className="flex flex-col items-center gap-4">
            <ExclamationTriangleIcon className="h-10 w-10 shrink-0 text-yellow-500 sm:h-12 sm:w-12" />
            <div className="space-y-4 text-left text-sm text-slate-700 dark:text-slate-300">
              <div className="space-y-2 text-black dark:text-white">
                <h2 className="text-lg font-bold sm:text-xl">{title}</h2>
                {summary && <p className="text-sm text-red-800 dark:text-red-400">{summary}</p>}
                <ul className="list-disc space-y-1.5 pl-4 text-left">
                  {items.map(item => (
                    <li key={item}>{item}</li>
                  ))}
                </ul>
              </div>
            </div>
          </div>
        </GoldenOverlayPanel>
      </div>
    </OverlayContent>
  );
}

export function HDMIErrorOverlay({ show, hdmiState }: HDMIErrorOverlayProps) {
  const { t } = useTranslation();
  const inputState = useProperty("videoInputState");
  const isNoSignal = hdmiState === "no_signal";
  const isOtherError = hdmiState === "no_lock" || hdmiState === "out_of_range";
  const summary = inputState ? inputStatusText(t, inputState) : undefined;

  return (
    <>
      <AnimatePresence>
        {show && isNoSignal && (
          <motion.div
            className="absolute inset-0 aspect-video h-full w-full"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{
              duration: 0.3,
              ease: "easeInOut",
            }}
          >
            <HDMIErrorContent
              title={t("No HD Video signal detected.")}
              summary={summary}
              items={[
                t("Ensure the HD Video cable securely connected at both ends"),
                t("Ensure source device is powered on and outputting a signal"),
                t("If using an adapter, ensure it's compatible and functioning correctly"),
              ]}
            />
          </motion.div>
        )}
      </AnimatePresence>

      <AnimatePresence>
        {show && isOtherError && (
          <motion.div
            className="absolute inset-0 aspect-video h-full w-full"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{
              duration: 0.3,
              ease: "easeInOut",
            }}
          >
            <HDMIErrorContent
              title={t("HD Video signal error detected.")}
              summary={summary}
              items={[
                t("A loose or faulty HD Video connection"),
                t("Incompatible resolution or refresh rate settings"),
                t("Issues with the source device's HD Video output"),
              ]}
              actionSlot={
                <LinkButton
                  to={"https://kvm.rs/guide/start/troubleshooting/"}
                  theme="light"
                  text={t("Learn more")}
                  TrailingIcon={ArrowRightIcon}
                  size="SM"
                />
              }
            />
          </motion.div>
        )}
      </AnimatePresence>
    </>
  );
}

/** Explain a stopped Auto stream or a forced codec this browser cannot decode. */
export function NoCommonCodecOverlay({
  show,
  incompatibleCodec,
}: {
  readonly show: boolean;
  readonly incompatibleCodec?: string | null;
}) {
  const { t } = useTranslation();
  const { navigateTo } = useDeviceUiNavigation();
  return (
    <AnimatePresence>
      {show && (
        <motion.div
          className="absolute inset-0 aspect-video h-full w-full"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.3, ease: "easeInOut" }}
        >
          <HDMIErrorContent
            title={
              incompatibleCodec
                ? t("VideoOverlay.UnsupportedCodec.Title", { codec: incompatibleCodec })
                : t("VideoOverlay.NoCommonCodec.Title")
            }
            items={
              incompatibleCodec
                ? [t("VideoOverlay.UnsupportedCodec.Description")]
                : [t("VideoOverlay.NoCommonCodec.Description")]
            }
            actionSlot={
              <Button
                theme="light"
                size="SM"
                text={t("VideoOverlay.NoCommonCodec.Settings")}
                TrailingIcon={ArrowRightIcon}
                onClick={() => navigateTo("/settings/encoding")}
              />
            }
          />
        </motion.div>
      )}
    </AnimatePresence>
  );
}

interface NoAutoplayPermissionsOverlayProps {
  readonly show: boolean;
  readonly onPlayClick: () => void;
}

export function NoAutoplayPermissionsOverlay({
  show,
  onPlayClick,
}: NoAutoplayPermissionsOverlayProps) {
  const { t } = useTranslation();

  return (
    <AnimatePresence>
      {show && (
        <motion.div
          className="absolute inset-0 z-10 aspect-video h-full w-full"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{
            duration: 0.3,
            ease: "easeInOut",
          }}
        >
          <OverlayContent>
            <div className="space-y-4">
              <h2 className="text-2xl font-extrabold text-black dark:text-white">
                {t("Autoplay permissions required")}
              </h2>

              <div className="space-y-2 text-center">
                <div>
                  <Button
                    size="MD"
                    theme="primary"
                    LeadingIcon={LuPlay}
                    text={t("Manually start stream")}
                    onClick={onPlayClick}
                  />
                </div>

                <div className="text-xs text-slate-600 dark:text-slate-400">
                  {t("Please adjust browser settings to enable autoplay")}
                </div>
              </div>
            </div>
          </OverlayContent>
        </motion.div>
      )}
    </AnimatePresence>
  );
}

interface PointerLockBarProps {
  readonly show: boolean;
}

export function PointerLockBar({ show }: PointerLockBarProps) {
  return (
    <AnimatePresence mode="wait">
      {show ? (
        <motion.div
          className="flex w-full items-center justify-between bg-transparent"
          initial={{ opacity: 0, zIndex: 0 }}
          animate={{ opacity: 1, zIndex: 20 }}
          exit={{ opacity: 0, zIndex: 0 }}
          transition={{ duration: 0.5, ease: "easeInOut", delay: 0.5 }}
        >
          <div>
            <Card className="rounded-b-none shadow-none outline-0!">
              <div className="flex items-center justify-between border border-slate-800/50 px-4 py-2 outline-0 backdrop-blur-xs dark:border-slate-300/20 dark:bg-slate-800">
                <div className="flex items-center space-x-2">
                  <BsMouseFill className="h-4 w-4 text-blue-700 dark:text-blue-500" />
                  <TranslatedPointerLockText />
                </div>
              </div>
            </Card>
          </div>
        </motion.div>
      ) : null}
    </AnimatePresence>
  );
}

function TranslatedPointerLockText() {
  const { t } = useTranslation();
  return (
    <span className="text-sm text-black dark:text-white">
      {t("Click on the video to enable mouse control")}
    </span>
  );
}
