import { useState } from "react";
import { useTranslation } from "react-i18next";
import { LuKeyRound, LuPlus, LuTrash2 } from "react-icons/lu";

import { setProperty, useProperty } from "@/hooks/useProperty";
import { SettingsItem } from "@/routes/devices.$id.settings";
import { Button } from "@/components/Button";
import Card from "@/components/Card";
import { InputFieldWithLabel } from "@/components/InputField";
import Modal, { ModalCloseButton } from "@/components/Modal";
import { TextAreaWithLabel } from "@/components/TextArea";
import notifications from "@/notifications";
import { cx } from "@/tv";

const KEY_TYPE = /^(ssh-|ecdsa-sha2-|sk-)/;

interface SshKey {
  type: string;
  /** End of the key data in the line, where the comment starts. */
  dataEnd: number;
  comment: string;
}

/** An authorized_keys line: `[options] type data [comment]`. */
function parseKey(line: string): SshKey | null {
  const tokens = [...line.matchAll(/\S+/g)];
  const i = tokens.findIndex(m => KEY_TYPE.test(m[0]));
  const data = tokens[i + 1];
  if (i < 0 || !data) return null;
  return {
    type: tokens[i][0],
    dataEnd: data.index + data[0].length,
    comment: line.slice(data.index + data[0].length).trim(),
  };
}

const RedTrash = ({ className }: { className: string | undefined }) => (
  <LuTrash2 className={cx(className, "text-red-600 dark:text-red-400")} />
);

/** authorized_keys as a list of keys: each shown by its comment, removed
 * by its line. Other lines (comments, blanks) are kept as they are. */
export function SshKeysEditor() {
  const { t } = useTranslation();
  // File-watched: a shell editing authorized_keys is pushed here too.
  const sshKeys = useProperty("sshKeys");
  const text = sshKeys?.authorizedKeys ?? "";
  const lines = text.split("\n");
  const keys = lines.flatMap((line, index) => {
    const key = parseKey(line);
    return key ? [{ ...key, index }] : [];
  });

  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  // Until typed into, the name follows the pasted key's comment.
  const [nameEdited, setNameEdited] = useState(false);
  const [keyText, setKeyText] = useState("");
  const [error, setError] = useState<string | null>(null);

  const closeForm = () => {
    setAdding(false);
    setName("");
    setNameEdited(false);
    setKeyText("");
    setError(null);
  };

  const save = async (next: string, message: string) => {
    const outcome = await setProperty("sshKeys", { authorizedKeys: next });
    if (!outcome.ok) return false;
    notifications.success(message);
    return true;
  };

  const handleRemove = async (index: number, label: string) => {
    if (!confirm(t("SettingsAdvanced.SshAccess.RemoveConfirm", { name: label }))) return;
    await save(
      lines.filter((_, i) => i !== index).join("\n"),
      t("SettingsAdvanced.SshAccess.Removed"),
    );
  };

  const handleAdd = async () => {
    const line = keyText.trim();
    const key = line.includes("\n") ? null : parseKey(line);
    if (!key) {
      setError(t("SettingsAdvanced.SshAccess.Invalid"));
      return;
    }
    const title = name.trim();
    const entry = title ? `${line.slice(0, key.dataEnd)} ${title}` : line.slice(0, key.dataEnd);
    const base = text === "" || text.endsWith("\n") ? text : `${text}\n`;
    if (await save(`${base}${entry}\n`, t("SettingsAdvanced.SshAccess.Added"))) closeForm();
  };

  return (
    <div className="space-y-4">
      <SettingsItem
        title={t("SettingsAdvanced.SshAccess.Title")}
        description={t("SettingsAdvanced.SshAccess.Description")}
      >
        <Button
          size="SM"
          theme="light"
          LeadingIcon={LuPlus}
          text={t("SettingsAdvanced.SshAccess.New")}
          disabled={sshKeys === undefined}
          onClick={() => setAdding(true)}
        />
      </SettingsItem>
      <Card>
        <div className="divide-y divide-slate-800/10 dark:divide-slate-300/20">
          {keys.length === 0 && (
            <p className="p-3 text-sm text-slate-600 dark:text-slate-400">
              {t("SettingsAdvanced.SshAccess.Empty")}
            </p>
          )}
          {keys.map(key => {
            const label = key.comment || key.type;
            return (
              <div key={key.index} className="flex items-center gap-x-3 p-3">
                <LuKeyRound className="h-5 w-5 shrink-0 text-slate-500 dark:text-slate-400" />
                <div className="min-w-0 flex-1 space-y-0.5">
                  <p className="truncate text-sm font-semibold text-slate-900 dark:text-slate-100">
                    {label}
                  </p>
                  <p className="truncate text-xs text-slate-600 dark:text-slate-400">{key.type}</p>
                </div>
                <Button
                  size="XS"
                  theme="blank"
                  LeadingIcon={RedTrash}
                  aria-label={t("SettingsAdvanced.SshAccess.Remove")}
                  onClick={() => handleRemove(key.index, label)}
                />
              </div>
            );
          })}
        </div>
      </Card>

      <Modal open={adding} onClose={closeForm}>
        <div className="mx-auto max-w-xl px-4">
          <div className="pointer-events-auto relative w-full space-y-4 rounded-lg bg-white p-6 text-left shadow-xl dark:bg-slate-800">
            <ModalCloseButton onClick={closeForm} />
            <h2 className="text-lg leading-tight font-bold text-black dark:text-white">
              {t("SettingsAdvanced.SshAccess.New")}
            </h2>
            <TextAreaWithLabel
              label={t("SettingsAdvanced.SshAccess.Key")}
              placeholder={t("SettingsAdvanced.SshAccess.KeyPlaceholder")}
              rows={3}
              value={keyText}
              error={error}
              onChange={e => {
                setKeyText(e.target.value);
                setError(null);
                if (!nameEdited) setName(parseKey(e.target.value.trim())?.comment ?? "");
              }}
            />
            <InputFieldWithLabel
              size="SM"
              label={t("SettingsAdvanced.SshAccess.Name")}
              placeholder={t("SettingsAdvanced.SshAccess.NamePlaceholder")}
              value={name}
              onChange={e => {
                setName(e.target.value);
                setNameEdited(true);
              }}
            />
            <div className="flex justify-end">
              <Button
                size="SM"
                theme="primary"
                text={t("SettingsAdvanced.SshAccess.Add")}
                disabled={keyText.trim() === ""}
                onClick={handleAdd}
              />
            </div>
          </div>
        </div>
      </Modal>
    </div>
  );
}
