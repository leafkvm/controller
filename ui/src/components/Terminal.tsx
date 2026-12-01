// Channel-owned web terminal.

import "react-simple-keyboard/build/css/index.css";
import { XMarkIcon } from "@heroicons/react/16/solid";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useXTerm } from "react-xtermjs";
import { FitAddon } from "@xterm/addon-fit";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { WebglAddon } from "@xterm/addon-webgl";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import { ClipboardAddon } from "@xterm/addon-clipboard";

import { cx } from "@/tv";
import { useSettingsStore, useUiStore } from "@/hooks/stores";
import type { TerminalChannel } from "@/api/terminal";
import type { TerminalExit } from "@/api/gen/terminal_pb";
import { useKvmConnection, useIsConnected, useSessionGeneration } from "@/hooks/useKvmClient";

import { Button } from "./Button";

const isWebGl2Supported =
  new URLSearchParams(window.location.search).get("xterm") !== "dom" &&
  !!document.createElement("canvas").getContext("webgl2");

const encoder = new TextEncoder();

// Terminal theme configuration
const SOLARIZED_THEME = {
  background: "#0f172a", // Solarized base03
  foreground: "#839496", // Solarized base0
  cursor: "#93a1a1", // Solarized base1
  cursorAccent: "#002b36", // Solarized base03
  black: "#073642", // Solarized base02
  red: "#dc322f", // Solarized red
  green: "#859900", // Solarized green
  yellow: "#b58900", // Solarized yellow
  blue: "#268bd2", // Solarized blue
  magenta: "#d33682", // Solarized magenta
  cyan: "#2aa198", // Solarized cyan
  white: "#eee8d5", // Solarized base2
  brightBlack: "#002b36", // Solarized base03
  brightRed: "#cb4b16", // Solarized orange
  brightGreen: "#586e75", // Solarized base01
  brightYellow: "#657b83", // Solarized base00
  brightBlue: "#839496", // Solarized base0
  brightMagenta: "#6c71c4", // Solarized violet
  brightCyan: "#93a1a1", // Solarized base1
  brightWhite: "#fdf6e3", // Solarized base3
} as const;

const LIGHT_THEME = {
  ...SOLARIZED_THEME,
  background: "#f8fafc",
  foreground: "#1e293b",
  cursor: "#475569",
  cursorAccent: "#f8fafc",
  selectionBackground: "#3b82f6",
  brightBlack: "#64748b",
  brightGreen: "#15803d",
  brightYellow: "#a16207",
  brightBlue: "#1d4ed8",
  brightCyan: "#0e7490",
  brightWhite: "#475569",
} as const;

const TERMINAL_CONFIG = {
  theme: document.documentElement.classList.contains("dark") ? SOLARIZED_THEME : LIGHT_THEME,
  fontFamily: "'Fira Code', Menlo, Monaco, 'Courier New', monospace",
  fontSize: 13,
  allowProposedApi: true,
  scrollback: 1000,
  cursorBlink: true,
  macOptionIsMeta: true,
  macOptionClickForcesSelection: true,
  convertEol: true,
  linuxMode: false,
  // Add these configurations:
  cursorStyle: "block",
  rendererType: "canvas", // Ensure we're using the canvas renderer
} as const;

const MIN_HEIGHT = 180;
const VIEWPORT_MARGIN = 80;
const DEFAULT_HEIGHT = 500;

function getMaxTerminalHeight(): number {
  return Math.max(0, window.innerHeight - VIEWPORT_MARGIN);
}

function clampTerminalHeight(requestedHeight: number): number {
  const maxHeight = getMaxTerminalHeight();
  if (maxHeight <= 0) return 0;
  const minHeight = Math.min(MIN_HEIGHT, maxHeight);
  return Math.min(maxHeight, Math.max(minHeight, requestedHeight));
}

// Out of the component so the compiler lint does not see a hook result mutated.
function setTerminalFontSize(term: { options: { fontSize?: number } }, fontSize: number) {
  term.options = { fontSize };
}

function setTerminalTheme(term: { options: { theme?: object } }, dark: boolean) {
  term.options = { theme: dark ? SOLARIZED_THEME : LIGHT_THEME };
}

function Terminal({ title }: { readonly title: string }) {
  const { terminalType, setTerminalType } = useUiStore();
  const { t } = useTranslation();
  const { instance, ref } = useXTerm({ options: TERMINAL_CONFIG });
  const isConnected = useIsConnected();
  const generation = useSessionGeneration();

  const terminalRef = useRef<TerminalChannel | null>(null);
  const [terminalOpen, setTerminalOpen] = useState(false);

  const [stickyCtrl, setStickyCtrl] = useState(false);
  const [stickyAlt, setStickyAlt] = useState(false);
  const [stickyMeta, setStickyMeta] = useState(false);
  const stickyCtrlRef = useRef(false);
  const stickyAltRef = useRef(false);
  const stickyMetaRef = useRef(false);
  useEffect(() => {
    stickyCtrlRef.current = stickyCtrl;
  }, [stickyCtrl]);
  useEffect(() => {
    stickyAltRef.current = stickyAlt;
  }, [stickyAlt]);
  useEffect(() => {
    stickyMetaRef.current = stickyMeta;
  }, [stickyMeta]);

  const isTerminalTypeEnabled = terminalType === "kvm";

  useEffect(() => {
    if (!isTerminalTypeEnabled || !instance) return;
    const frame = requestAnimationFrame(() => instance.focus());
    return () => cancelAnimationFrame(frame);
  }, [instance, isTerminalTypeEnabled]);

  const [fitAddon] = useState(() => new FitAddon());

  const pushSize = useCallback(() => {
    if (instance) terminalRef.current?.resize(instance.rows, instance.cols);
  }, [instance]);

  // xterm sizes its font in px, so follow the UI scale by hand.
  const uiScale = useSettingsStore(state => state.uiScale);
  useEffect(() => {
    if (!instance) return;
    setTerminalFontSize(instance, Math.round((TERMINAL_CONFIG.fontSize * uiScale) / 100));
    fitAddon.fit();
    pushSize();
  }, [instance, uiScale, fitAddon, pushSize]);

  useEffect(() => {
    if (!instance) return;
    const root = document.documentElement;
    const apply = () => setTerminalTheme(instance, root.classList.contains("dark"));
    apply();
    const observer = new MutationObserver(apply);
    observer.observe(root, { attributes: true, attributeFilter: ["class"] });
    return () => observer.disconnect();
  }, [instance]);

  // Hiding, replacing the client, or unmounting closes this channel and PTY.
  useEffect(() => {
    const client = useKvmConnection.getState().client;
    if (!isTerminalTypeEnabled || !instance) return;
    if (!isConnected || !client) {
      instance.writeln("\x1b[0m\r\n\r\nDisconnected from LeafKVM", () => instance.scrollToBottom());
      return;
    }
    // Every channel is a new shell: don't show the previous one's screen.
    instance.reset();
    const lifetime = new AbortController();
    let opened: TerminalChannel | null = null;
    // Abnormal endings stay on screen so the reason is visible.
    const ended = (reason: string) => {
      if (lifetime.signal.aborted) return;
      terminalRef.current = null;
      setTerminalOpen(false);
      instance.writeln(`\r\n\x1b[31m${reason}\x1b[0m`);
    };
    // A shell that exits on its own (`exit`, Ctrl-D) closes the panel.
    const exited = (exit: TerminalExit) => {
      if (exit.error) return ended(exit.error);
      if (lifetime.signal.aborted) return;
      setTerminalType("none");
    };
    void client
      .openTerminal(
        { rows: instance.rows, cols: instance.cols },
        {
          onOutput: data => {
            if (!lifetime.signal.aborted) instance.write(data);
          },
          onExit: exited,
          onClose: ended,
        },
        lifetime.signal,
      )
      .then(terminal => {
        if (lifetime.signal.aborted) {
          terminal.close();
          return;
        }
        opened = terminal;
        terminalRef.current = terminal;
        setTerminalOpen(true);
      })
      .catch(error => ended(error instanceof Error ? error.message : String(error)));
    return () => {
      lifetime.abort();
      opened?.close();
      terminalRef.current = null;
      setTerminalOpen(false);
    };
  }, [isTerminalTypeEnabled, isConnected, instance, generation, setTerminalType]);

  // Keystrokes.
  useEffect(() => {
    if (!instance) return;

    const onDataHandler = instance.onData(data => {
      let payload = data;
      if (stickyCtrlRef.current && data.length === 1) {
        const code = data.charCodeAt(0);
        if (code >= 0x40 && code <= 0x7e) {
          payload = String.fromCharCode(code & 0x1f);
        }
        setStickyCtrl(false);
      }
      if (stickyAltRef.current) {
        payload = "\x1b" + payload;
        setStickyAlt(false);
      }
      if (stickyMetaRef.current) {
        payload = "\x1b" + payload;
        setStickyMeta(false);
      }
      terminalRef.current?.input(encoder.encode(payload));
    });

    // Setup escape key handler
    const onKeyHandler = instance.onKey(e => {
      const { domEvent } = e;
      if (domEvent.key === "Escape") {
        setTerminalType("none");
        domEvent.preventDefault();
      }
    });

    return () => {
      onDataHandler.dispose();
      onKeyHandler.dispose();
    };
  }, [instance, setTerminalType]);

  const storageKey = "terminal:kvm:height";
  const [height, setHeight] = useState<number>(() => {
    const stored = Number(localStorage.getItem(storageKey));
    if (Number.isFinite(stored)) return clampTerminalHeight(stored);
    return clampTerminalHeight(DEFAULT_HEIGHT);
  });
  useEffect(() => {
    localStorage.setItem(storageKey, String(height));
  }, [storageKey, height]);

  useEffect(() => {
    if (!instance) return;
    const id = window.setTimeout(() => {
      try {
        fitAddon.fit();
      } catch {
        /* container not measurable yet */
      }
      pushSize();
    }, 16);
    return () => window.clearTimeout(id);
  }, [height, instance, terminalOpen, fitAddon, pushSize]);

  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startY = e.clientY;
    const startHeight = height;
    const onMove = (ev: MouseEvent) => {
      setHeight(clampTerminalHeight(startHeight + (startY - ev.clientY)));
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      document.body.style.userSelect = "";
    };
    document.body.style.userSelect = "none";
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  useEffect(() => {
    const handleViewportResize = () => {
      setHeight(current => clampTerminalHeight(current));
    };
    window.addEventListener("resize", handleViewportResize);
    return () => {
      window.removeEventListener("resize", handleViewportResize);
    };
  }, []);

  useEffect(() => {
    if (!instance) return;

    instance.loadAddon(fitAddon);
    instance.loadAddon(new ClipboardAddon());
    instance.loadAddon(new Unicode11Addon());
    instance.loadAddon(new WebLinksAddon());
    // xterm exposes its imperative Unicode selection through this setter.
    // eslint-disable-next-line react-hooks/immutability
    instance.unicode.activeVersion = "11";

    if (isWebGl2Supported) {
      const webGl2Addon = new WebglAddon();
      webGl2Addon.onContextLoss(() => webGl2Addon.dispose());
      instance.loadAddon(webGl2Addon);
    }

    const handleResize = () => fitAddon.fit();
    window.addEventListener("resize", handleResize);
    return () => {
      window.removeEventListener("resize", handleResize);
    };
  }, [instance, fitAddon]);

  useEffect(() => {
    if (!instance) return;
    if (!isTerminalTypeEnabled) return;
    const id = window.setTimeout(() => {
      try {
        fitAddon.fit();
      } catch {
        /* container not measurable yet */
      }
      pushSize();
    }, 50);
    return () => window.clearTimeout(id);
  }, [instance, isTerminalTypeEnabled, terminalOpen, fitAddon, pushSize]);

  return (
    <div onKeyDown={e => e.stopPropagation()} onKeyUp={e => e.stopPropagation()}>
      <div>
        <div
          className={cx(
            "fixed bottom-0 z-20 w-full transform transition duration-300 ease-in-out",
            {
              "pointer-events-none opacity-100": !isTerminalTypeEnabled,
              "pointer-events-auto opacity-100": isTerminalTypeEnabled,
            },
          )}
          style={{
            transform: isTerminalTypeEnabled ? "translateY(0)" : `translateY(${height + 4}px)`,
          }}
        >
          <div
            onMouseDown={startResize}
            className="h-1 w-full cursor-ns-resize bg-slate-800/40 hover:bg-blue-500/60 dark:bg-slate-300/20"
            title="Drag to resize"
          />
          <div className="w-full bg-slate-50 dark:bg-[#0f172a]" style={{ height: `${height}px` }}>
            <div className="relative flex items-center justify-center gap-2 border-y border-y-slate-800/30 bg-white px-2 py-1 dark:border-y-slate-300/20 dark:bg-slate-800">
              <h2 className="select-none font-sans text-xs text-slate-700 dark:text-slate-300">
                {title}
              </h2>
              <div className="flex items-center gap-1" onMouseDown={e => e.preventDefault()}>
                <Button
                  size="XS"
                  theme={stickyCtrl ? "primary" : "light"}
                  text="Ctrl"
                  onClick={() => setStickyCtrl(v => !v)}
                />
                <Button
                  size="XS"
                  theme={stickyAlt ? "primary" : "light"}
                  text="Alt"
                  onClick={() => setStickyAlt(v => !v)}
                />
                <Button
                  size="XS"
                  theme={stickyMeta ? "primary" : "light"}
                  text="Meta"
                  onClick={() => setStickyMeta(v => !v)}
                />
              </div>
              <p className="absolute left-2 hidden max-w-[calc(50%-12rem)] truncate select-none font-sans text-xs text-slate-500 lg:block dark:text-slate-400">
                {t("Terminal.CloseNotice")}
              </p>
              <div className="absolute right-2" title={t("Terminal.CloseNotice")}>
                <Button
                  size="XS"
                  theme="light"
                  text={t("Common.Close")}
                  LeadingIcon={XMarkIcon}
                  onClick={() => setTerminalType("none")}
                />
              </div>
            </div>

            <div className="h-[calc(100%-36px)] p-3">
              <div ref={ref} style={{ height: "100%", width: "100%" }} />
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

export default Terminal;
