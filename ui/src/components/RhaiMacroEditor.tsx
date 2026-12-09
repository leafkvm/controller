import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import {
  acceptCompletion,
  autocompletion,
  completeFromList,
  completionKeymap,
  snippetCompletion,
} from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { defaultHighlightStyle, StreamLanguage, syntaxHighlighting } from "@codemirror/language";
import { rust } from "@codemirror/legacy-modes/mode/rust";
import { setDiagnostics } from "@codemirror/lint";
import {
  closeSearchPanel,
  openSearchPanel,
  searchKeymap,
  searchPanelOpen,
} from "@codemirror/search";
import { Compartment, EditorState } from "@codemirror/state";
import {
  drawSelection,
  EditorView,
  highlightActiveLine,
  keymap,
  lineNumbers,
} from "@codemirror/view";

import type { MacroValidation } from "@/hooks/useMacroValidation";
import { keyConstantName } from "@/lib/visualMacro";
import { keys } from "@/keyboardMappings";

const MACRO_DOCS_URL = "https://kvm.rs/guide/advanced/macros/";

interface Props {
  value: string;
  onChange: (value: string) => void;
  validation: MacroValidation;
}

const completions = completeFromList([
  snippetCompletion("keyboard::set_tap_speed(${down_ms}, ${up_ms});", {
    label: "keyboard::set_tap_speed",
    type: "function",
  }),
  snippetCompletion("keyboard::press([${keys}]);", { label: "keyboard::press", type: "function" }),
  snippetCompletion("keyboard::release([${keys}]);", {
    label: "keyboard::release",
    type: "function",
  }),
  snippetCompletion("keyboard::tap([${keys}]);", { label: "keyboard::tap", type: "function" }),
  { label: "keyboard::release_all();", type: "function", apply: "keyboard::release_all();" },
  snippetCompletion('keyboard::type("${text}");', {
    label: "keyboard::type",
    type: "function",
    detail: "type text with the guest's keyboard layout",
  }),
  snippetCompletion('keyboard::shortcut("${ctrl+c}");', {
    label: "keyboard::shortcut",
    type: "function",
    detail: 'e.g. "ctrl+shift+t", "alt+f4", "enter"',
  }),
  snippetCompletion('keyboard::unsupported("${text}")', {
    label: "keyboard::unsupported",
    type: "function",
    detail: "characters the layout cannot type",
  }),
  snippetCompletion('keyboard::set_layout("${layout}");', {
    label: "keyboard::set_layout",
    type: "function",
    detail: 'guest layout for this macro, e.g. "de-DE"',
  }),
  snippetCompletion("keyboard::set_type_delay(${milliseconds});", {
    label: "keyboard::set_type_delay",
    type: "function",
    detail: "wait after each key of keyboard::type (default 50)",
  }),
  snippetCompletion("wait_ms(${milliseconds});", { label: "wait_ms", type: "function" }),
  snippetCompletion("wait_s(${seconds});", { label: "wait_s", type: "function" }),
  snippetCompletion('print("${message}");', { label: "print", type: "function" }),
  snippetCompletion("mouse::set_click_speed(${down_ms}, ${up_ms});", {
    label: "mouse::set_click_speed",
    type: "function",
  }),
  snippetCompletion("mouse::move_to(${x}, ${y});", { label: "mouse::move_to", type: "function" }),
  snippetCompletion("mouse::move_by(${dx}, ${dy});", { label: "mouse::move_by", type: "function" }),
  snippetCompletion("mouse::press([${buttons}]);", { label: "mouse::press", type: "function" }),
  snippetCompletion("mouse::release([${buttons}]);", { label: "mouse::release", type: "function" }),
  snippetCompletion("mouse::click([${buttons}]);", { label: "mouse::click", type: "function" }),
  { label: "mouse::release_all()", apply: "mouse::release_all();", type: "function" },
  snippetCompletion("mouse::scroll(${x}, ${y});", { label: "mouse::scroll", type: "function" }),
  ...["LEFT", "RIGHT", "MIDDLE"].map(name => ({
    label: `Mouse::${name}`,
    type: "constant" as const,
  })),
  ...[...new Set(Object.keys(keys).map(name => `Key::${keyConstantName(name)}`))].map(label => ({
    label,
    type: "constant" as const,
  })),
]);

const editorCompletionKeymap = [
  { key: "Tab", run: acceptCompletion },
  ...completionKeymap.filter(binding => binding.key !== "Enter"),
];

function editorTheme(dark: boolean) {
  return EditorView.theme(
    {
      "&": {
        minHeight: "24rem",
        backgroundColor: "transparent",
        color: "inherit",
        fontSize: "0.875rem",
      },
      ".cm-scroller": {
        minHeight: "24rem",
        fontFamily: "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
      },
      ".cm-content": { padding: "0.75rem 0", caretColor: "#2563eb" },
      ".cm-cursor, .cm-dropCursor": {
        borderLeftColor: "#2563eb",
        borderLeftWidth: "2px",
      },
      ".cm-gutters": {
        backgroundColor: "transparent",
        borderRight: "1px solid rgb(148 163 184 / 0.25)",
        color: "rgb(100 116 139)",
      },
      ".cm-activeLine, .cm-activeLineGutter": {
        backgroundColor: "rgb(148 163 184 / 0.1)",
      },
      ".cm-tooltip": {
        overflow: "hidden",
        border: `1px solid ${dark ? "rgb(51 65 85)" : "rgb(226 232 240)"}`,
        borderRadius: "0.5rem",
        backgroundColor: dark ? "rgb(15 23 42)" : "white",
        color: dark ? "rgb(226 232 240)" : "rgb(15 23 42)",
        boxShadow: "0 10px 25px rgb(15 23 42 / 0.16)",
      },
      ".cm-tooltip-autocomplete > ul": {
        maxHeight: "16rem",
        padding: "0.25rem",
        fontFamily: "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
      },
      ".cm-tooltip-autocomplete > ul > li": {
        margin: "1px 0",
        padding: "0.4rem 0.55rem",
        borderRadius: "0.375rem",
      },
      ".cm-tooltip-autocomplete > ul > li[aria-selected]": {
        backgroundColor: dark ? "rgb(30 64 175)" : "rgb(219 234 254)",
        color: dark ? "white" : "rgb(30 64 175)",
      },
      ".cm-completionIcon": { opacity: "0.55" },
      ".cm-completionLabel": { fontWeight: "500" },
      ".cm-completionMatchedText": {
        color: dark ? "rgb(147 197 253)" : "rgb(37 99 235)",
        textDecoration: "none",
        fontWeight: "700",
      },
      "&.cm-focused": { outline: "none" },
    },
    { dark },
  );
}

export function RhaiMacroEditor({ value, onChange, validation }: Props) {
  const { t } = useTranslation();
  const root = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const initialValue = useRef(value);
  const change = useRef(onChange);
  const localization = useRef(new Compartment());

  useEffect(() => {
    change.current = onChange;
  }, [onChange]);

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
          keymap.of([
            ...editorCompletionKeymap,
            ...defaultKeymap,
            ...historyKeymap,
            ...searchKeymap,
            indentWithTab,
          ]),
          StreamLanguage.define(rust),
          autocompletion({ override: [completions], defaultKeymap: false }),
          localization.current.of([]),
          EditorView.updateListener.of(update => {
            if (update.docChanged) {
              change.current(update.state.doc.toString());
            }
          }),
          editorTheme(document.documentElement.classList.contains("dark")),
        ],
      }),
    });
    view.current = editor;
    return () => {
      view.current = null;
      editor.destroy();
    };
  }, []);

  useEffect(() => {
    const editor = view.current;
    if (!editor) return;
    const searchOpen = searchPanelOpen(editor.state);
    if (searchOpen) closeSearchPanel(editor);
    editor.dispatch({
      effects: localization.current.reconfigure([
        EditorState.phrases.of(
          t("SettingsMacros.Editor.Phrases", { returnObjects: true }) as Record<string, string>,
        ),
        EditorView.contentAttributes.of({ "aria-label": t("SettingsMacros.Editor.SourceLabel") }),
      ]),
    });
    if (searchOpen) openSearchPanel(editor);
  }, [t]);

  useEffect(() => {
    const editor = view.current;
    if (!editor || editor.state.doc.toString() === value) return;
    editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: value } });
  }, [value]);

  useEffect(() => {
    const editor = view.current;
    if (!editor) return;
    const line = editor.state.doc.line(
      Math.min(Math.max(validation.line || 1, 1), editor.state.doc.lines),
    );
    editor.dispatch(
      setDiagnostics(
        editor.state,
        validation.error
          ? [
              {
                from: line.from,
                to: line.to,
                severity: "error",
                message: validation.error,
              },
            ]
          : [],
      ),
    );
  }, [validation]);

  return (
    <div className="relative">
      <div
        ref={root}
        className="overflow-visible rounded border border-slate-300 bg-white text-slate-900 focus-within:border-blue-500 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-100"
      />
      <a
        href={MACRO_DOCS_URL}
        target="_blank"
        rel="noopener noreferrer"
        title={t("SettingsMacros.Editor.DocsLink")}
        aria-label={t("SettingsMacros.Editor.DocsLink")}
        className="absolute top-2 right-2 z-10 flex h-6 w-6 items-center justify-center rounded-full border border-slate-300 bg-white/90 text-xs font-semibold text-slate-500 shadow-xs transition-colors hover:border-blue-500 hover:text-blue-600 focus:outline-hidden focus-visible:ring-2 focus-visible:ring-blue-500 dark:border-slate-600 dark:bg-slate-800/90 dark:text-slate-400 dark:hover:border-blue-400 dark:hover:text-blue-400"
      >
        <span aria-hidden="true">?</span>
      </a>
    </div>
  );
}
