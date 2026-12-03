import { useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import { isValidProjectName } from "../utils";

interface NameDialogProps {
  mode: "add" | "rename";
  initialName?: string;
  onClose(): void;
  onSubmit(name: string): void;
}

// Project add/rename: an invalid name keeps the dialog open for correction.
export function NameDialog({ mode, initialName, onClose, onSubmit }: NameDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const submitted = useRef(false);
  const [name, setName] = useState(initialName ?? "");
  const [error, setError] = useState("");

  useEffect(() => {
    dialogRef.current?.showModal();
  }, []);

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (submitted.current) return;
    if (!isValidProjectName(name)) {
      setError(t("dialog.name.tooShort"));
      return;
    }
    submitted.current = true;
    onSubmit(name.trim());
    onClose();
  }

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      aria-labelledby="name-dialog-title"
      className="m-auto w-80 rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      <h1 id="name-dialog-title" className="mb-3 text-base font-semibold">
        {t(mode === "add" ? "dialog.addProject.title" : "dialog.renameProject.title")}
      </h1>
      <form onSubmit={handleSubmit}>
        <input
          autoFocus
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder={t("dialog.name.placeholder")}
          aria-label={t("dialog.name.placeholder")}
          className="w-full rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
        />
        <p id="name-dialog-error" aria-live="polite" className={cnError(error)}>
          {error}
        </p>
        <div className="mt-3 flex justify-end gap-2">
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg border border-line px-3 py-1.5 text-sm"
          >
            {t("dialog.action.cancel")}
          </button>
          <button
            type="submit"
            className="rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-white"
          >
            {t("dialog.action.save")}
          </button>
        </div>
      </form>
    </dialog>
  );
}

function cnError(error: string): string {
  return error ? "mt-1 text-xs text-danger" : "invisible mt-1 text-xs";
}

interface ConfirmDialogProps {
  titleKey: "dialog.deleteProject.title" | "dialog.deleteTask.title";
  bodyKey: "dialog.deleteProject.body" | "dialog.deleteTask.body";
  confirmKey: "dialog.deleteProject.confirm" | "dialog.deleteTask.confirm";
  onClose(): void;
  onConfirm(): void;
}

// Destructive confirmations: autofocus stays on the safe action (Cancel).
export function ConfirmDialog({ titleKey, bodyKey, confirmKey, onClose, onConfirm }: ConfirmDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const confirmed = useRef(false);

  useEffect(() => {
    dialogRef.current?.showModal();
  }, []);

  function confirm() {
    if (confirmed.current) return;
    confirmed.current = true;
    onConfirm();
    onClose();
  }

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      aria-labelledby="confirm-dialog-title"
      className="m-auto w-96 rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      <h1 id="confirm-dialog-title" className="mb-2 text-base font-semibold">
        {t(titleKey)}
      </h1>
      <p className="text-sm text-muted">{t(bodyKey)}</p>
      <div className="mt-4 flex justify-end gap-2">
        <button
          type="button"
          autoFocus
          onClick={onClose}
          className="rounded-lg border border-line px-3 py-1.5 text-sm"
        >
          {t("dialog.action.cancel")}
        </button>
        <button
          type="button"
          onClick={confirm}
          className="rounded-lg bg-danger px-3 py-1.5 text-sm font-medium text-white"
        >
          {t(confirmKey)}
        </button>
      </div>
    </dialog>
  );
}
