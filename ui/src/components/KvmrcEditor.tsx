import { useEffect, useRef, useState } from "react";
import { DialogTitle } from "@headlessui/react";
import { useTranslation } from "react-i18next";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { defaultHighlightStyle, StreamLanguage, syntaxHighlighting } from "@codemirror/language";
import { shell } from "@codemirror/legacy-modes/mode/shell";
import { searchKeymap } from "@codemirror/search";
import { Compartment, EditorState } from "@codemirror/state";
import {
  drawSelection,
  EditorView,
  highlightActiveLine,
  keymap,
  lineNumbers,
} from "@codemirror/view";

import { inlineRead, inlineUpload } from "@/api/files";
import { Button } from "@/components/Button";
import Modal, { ModalCloseButton } from "@/components/Modal";
import { getSession, useKvmConnection } from "@/hooks/useKvmClient";
import notifications from "@/notifications";

function ShellEditor({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  const { t } = useTranslation();
  const root = useRef<HTMLDivElement>(null);
  const initialValue = useRef(value);
  const view = useRef<EditorView | null>(null);
  const localization = useRef(new Compartment());

  useEffect(() => {
    if (!root.current) return;
    const editor = new EditorView({
      parent: root.current,
      state: EditorState.create({
        doc: initialValue.current,
        extensions: [
          lineNumbers(),
          history(),
          drawSelection(),
          highlightActiveLine(),
          syntaxHighlighting(defaultHighlightStyle),
          StreamLanguage.define(shell),
          localization.current.of([]),
          keymap.of([...defaultKeymap, ...historyKeymap, ...searchKeymap, indentWithTab]),
          EditorView.updateListener.of(update => {
            if (update.docChanged) onChange(update.state.doc.toString());
          }),
          EditorView.theme(
            {
              "&": { backgroundColor: "transparent", color: "inherit", fontSize: "0.875rem" },
              ".cm-scroller": {
                minHeight: "24rem",
                maxHeight: "55vh",
                overflow: "auto",
                fontFamily: "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
              },
              ".cm-content": { padding: "0.75rem 0", caretColor: "#2563eb" },
              ".cm-cursor, .cm-dropCursor": { borderLeftColor: "#2563eb", borderLeftWidth: "2px" },
              ".cm-gutters": {
                backgroundColor: "transparent",
                borderRight: "1px solid rgb(148 163 184 / 0.25)",
                color: "rgb(100 116 139)",
              },
              ".cm-activeLine, .cm-activeLineGutter": { backgroundColor: "rgb(148 163 184 / 0.1)" },
              "&.cm-focused": { outline: "none" },
            },
            { dark: document.documentElement.classList.contains("dark") },
          ),
        ],
      }),
    });
    view.current = editor;
    return () => {
      view.current = null;
      editor.destroy();
    };
  }, [onChange]);

  useEffect(() => {
    const editor = view.current;
    if (!editor || editor.state.doc.toString() === value) return;
    editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: value } });
  }, [value]);

  useEffect(() => {
    if (!view.current) return;
    view.current.dispatch({
      effects: localization.current.reconfigure([
        EditorState.phrases.of(
          t("SettingsMacros.Editor.Phrases", { returnObjects: true }) as Record<string, string>,
        ),
        EditorView.contentAttributes.of({
          "aria-label": t("SettingsAdvanced.TerminalStartup.Title"),
        }),
      ]),
    });
  }, [t]);

  return (
    <div
      ref={root}
      aria-label={t("SettingsAdvanced.TerminalStartup.Title")}
      className="overflow-hidden rounded border border-slate-300 bg-white text-slate-900 focus-within:border-blue-500 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-100"
    />
  );
}

export function KvmrcEditor({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  const session = useKvmConnection(state => state.client?.session);
  const [script, setScript] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    const abort = new AbortController();
    if (session) {
      void inlineRead(session, ".kvmrc", 64 * 1024, () => undefined, abort.signal)
        .then(result => {
          if (!abort.signal.aborted && result.data)
            setScript(new TextDecoder().decode(result.data));
        })
        .catch(cause => {
          if (!abort.signal.aborted)
            setError(cause instanceof Error ? cause.message : String(cause));
        });
    }
    return () => abort.abort();
  }, [session]);

  const close = () => {
    if (!saving) onClose();
  };
  const save = async () => {
    const current = getSession();
    if (!current || script === null || saving) return;
    setSaving(true);
    setError(null);
    try {
      const result = await inlineUpload(
        current,
        new Blob([script], { type: "text/x-sh" }),
        ".kvmrc",
        64 * 1024,
        true,
        () => undefined,
      );
      if (result.done) {
        notifications.success(t("SettingsAdvanced.TerminalStartup.Saved"));
        onClose();
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal open onClose={close} className="max-w-4xl">
      <div className="pointer-events-auto relative space-y-4 rounded-lg bg-white p-6 text-left shadow-xl dark:bg-slate-800">
        <ModalCloseButton onClick={close} />
        <DialogTitle className="pr-8 text-lg font-bold text-slate-900 dark:text-white">
          {t("SettingsAdvanced.TerminalStartup.EditorTitle")}
        </DialogTitle>
        <p className="text-sm text-slate-600 dark:text-slate-400">
          {t("SettingsAdvanced.TerminalStartup.EditorDescription")}
        </p>
        {script === null ? (
          !error && <p>{t("SettingsAdvanced.TerminalStartup.Loading")}</p>
        ) : (
          <ShellEditor value={script} onChange={setScript} />
        )}
        {error && (
          <p role="alert" className="text-sm text-red-600 dark:text-red-400">
            {error}
          </p>
        )}
        <div className="flex justify-end">
          <Button
            size="SM"
            theme="primary"
            text={t("SettingsAdvanced.TerminalStartup.Save")}
            disabled={!session || script === null || saving}
            onClick={() => void save()}
          />
        </div>
      </div>
    </Modal>
  );
}
