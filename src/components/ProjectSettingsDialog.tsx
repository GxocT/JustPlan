import { useEffect, useRef, useState } from "react";
import { api } from "../api";
import { useT } from "../i18n";
import { CHIP_CLASSES } from "../palette";
import type { ProjectDto } from "../types";
import { chipLabel, cn, isValidProjectName } from "../utils";
import { CloseIcon } from "./Icons";
import { ProjectAvatar } from "./ProjectAvatar";

interface ProjectSettingsDialogProps {
  project: ProjectDto;
  onClose(): void;
  // Returns false when the backend rejects the save; the dialog stays open.
  onSave(
    name: string,
    colorIndex: number,
    iconImage: string | null,
    workdir: string,
  ): Promise<boolean>;
  onDelete(): void;
}

// One modal for name, working directory, palette, image and delete. Every
// field is a local draft: nothing reaches the project until Save, and Escape,
// Cancel or a backdrop click unmounts the dialog and drops the draft.
export function ProjectSettingsDialog({
  project,
  onClose,
  onSave,
  onDelete,
}: ProjectSettingsDialogProps) {
  const t = useT();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const [name, setName] = useState(project.name);
  const [workdir, setWorkdir] = useState(project.workdir ?? "");
  const [colorIndex, setColorIndex] = useState(project.colorIndex);
  const [iconImage, setIconImage] = useState<string | null>(project.iconImage);
  const [imageError, setImageError] = useState("");
  const [saveError, setSaveError] = useState("");
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    dialogRef.current?.showModal();
  }, []);

  const canSave = isValidProjectName(name) && !saving;

  async function handlePickImage() {
    setImageError("");
    try {
      const picked = await api.pickProjectImage();
      if (picked) setIconImage(picked);
    } catch (error) {
      console.error("project image rejected", error);
      setImageError(t("projectSettings.imageError"));
    }
  }

  async function handlePickDirectory() {
    try {
      const picked = await api.pickDirectory();
      // A cancelled picker leaves the draft untouched.
      if (picked) setWorkdir(picked);
    } catch (error) {
      console.error("folder picker failed", error);
    }
  }

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (confirmDelete || !canSave) return;
    setSaving(true);
    setSaveError("");
    const saved = await onSave(name.trim(), colorIndex, iconImage, workdir);
    setSaving(false);
    if (saved) {
      onClose();
    } else {
      setSaveError(t("projectSettings.saveError"));
    }
  }

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      // Light dismiss: a backdrop click closes the dialog and drops the draft.
      {...({ closedby: "any" } as object)}
      aria-labelledby="project-settings-title"
      className="m-auto w-[26rem] rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      <h1 id="project-settings-title" className="mb-3 text-base font-semibold">
        {t("projectSettings.title")}
      </h1>
      <form onSubmit={handleSubmit}>
        <div className="mb-3 flex items-center gap-3">
          {/* The remove control lives on the preview itself: an X at the
              top-right corner, shown only while the draft has an image. It is
              a sibling of the avatar (which is aria-hidden), not a child. */}
          <div className="relative shrink-0">
            <ProjectAvatar
              project={{ label: chipLabel(name), colorIndex, iconImage }}
              className="size-14 text-base"
            />
            {iconImage && (
              <button
                type="button"
                disabled={saving}
                onClick={() => setIconImage(null)}
                aria-label={t("projectSettings.imageRemove")}
                className="absolute -top-1.5 -right-1.5 grid size-5 place-items-center rounded-full border border-line bg-raised text-muted hover:bg-sunken hover:text-ink disabled:cursor-not-allowed disabled:opacity-50"
              >
                <CloseIcon className="size-3" />
              </button>
            )}
          </div>
          <div className="min-w-0 flex-1">
            <label
              htmlFor="project-settings-name"
              className="mb-1 block text-xs font-medium text-muted"
            >
              {t("projectSettings.nameLabel")}
            </label>
            <input
              id="project-settings-name"
              autoFocus
              value={name}
              onChange={(e) => setName(e.target.value)}
              className="w-full rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
            />
          </div>
        </div>

        {/* Working directory: the draft feeds dispatch, the backend validates
            the path when a task is dispatched. An empty field means unset. */}
        <div className="mb-3">
          <label
            htmlFor="project-settings-workdir"
            className="mb-1 block text-xs font-medium text-muted"
          >
            {t("projectSettings.workdirLabel")}
          </label>
          <div className="flex gap-2">
            <input
              id="project-settings-workdir"
              value={workdir}
              onChange={(e) => setWorkdir(e.target.value)}
              spellCheck={false}
              className="min-w-0 flex-1 rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
            />
            <button
              type="button"
              disabled={saving}
              onClick={handlePickDirectory}
              className="shrink-0 rounded-lg border border-line px-3 py-1.5 text-sm hover:bg-sunken disabled:cursor-not-allowed disabled:opacity-50"
            >
              {t("projectSettings.workdirChoose")}
            </button>
          </div>
          <p className="mt-1 text-xs text-muted">{t("projectSettings.workdirHint")}</p>
        </div>

        <fieldset>
          <legend className="mb-1 block text-xs font-medium text-muted">
            {t("projectSettings.colorLabel")}
          </legend>
          <div className="grid grid-cols-8 gap-2">
            {CHIP_CLASSES.map((chip, index) => (
              <label key={chip} className="relative block">
                <input
                  type="radio"
                  name="project-color"
                  value={index}
                  checked={colorIndex === index}
                  onChange={() => setColorIndex(index)}
                  aria-label={`${t("projectSettings.colorLabel")} ${index + 1}`}
                  className="peer sr-only"
                />
                <span
                  className={cn(
                    "block size-7 cursor-pointer rounded-full peer-checked:ring-2 peer-checked:ring-ink peer-checked:ring-offset-2 peer-checked:ring-offset-raised peer-focus-visible:outline-2 peer-focus-visible:outline-offset-2 peer-focus-visible:outline-accent",
                    chip,
                  )}
                />
              </label>
            ))}
          </div>
        </fieldset>

        <div className="mt-3">
          <span className="mb-1 block text-xs font-medium text-muted">
            {t("projectSettings.imageLabel")}
          </span>
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              disabled={saving}
              onClick={handlePickImage}
              className="rounded-lg border border-line px-3 py-1.5 text-sm hover:bg-sunken disabled:cursor-not-allowed disabled:opacity-50"
            >
              {t("projectSettings.imageChoose")}
            </button>
          </div>
          {imageError && (
            <p role="alert" className="mt-1 text-xs text-danger">
              {imageError}
            </p>
          )}
        </div>

        {saveError && (
          <p role="alert" className="mt-2 text-xs text-danger">
            {saveError}
          </p>
        )}

        <div className="mt-4">
          {confirmDelete ? (
            <div className="flex flex-col gap-2">
              <p className="text-sm font-medium">{t("dialog.deleteProject.title")}</p>
              <p className="text-sm text-muted">{t("dialog.deleteProject.body")}</p>
              <div className="flex justify-end gap-2">
                <button
                  type="button"
                  autoFocus
                  onClick={() => setConfirmDelete(false)}
                  className="rounded-lg border border-line px-3 py-1.5 text-sm"
                >
                  {t("dialog.action.cancel")}
                </button>
                <button
                  type="button"
                  onClick={onDelete}
                  className="rounded-lg bg-danger px-3 py-1.5 text-sm font-medium text-white"
                >
                  {t("dialog.deleteProject.confirm")}
                </button>
              </div>
            </div>
          ) : (
            <div className="flex items-center justify-between gap-2">
              <button
                type="button"
                onClick={() => setConfirmDelete(true)}
                className="rounded-lg border border-danger px-3 py-1.5 text-sm font-medium text-danger hover:bg-sunken"
              >
                {t("projectSettings.delete")}
              </button>
              <div className="flex gap-2">
                <button
                  type="button"
                  onClick={onClose}
                  className="rounded-lg border border-line px-3 py-1.5 text-sm"
                >
                  {t("dialog.action.cancel")}
                </button>
                <button
                  type="submit"
                  disabled={!canSave}
                  className="rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-on-accent disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {t("dialog.action.save")}
                </button>
              </div>
            </div>
          )}
        </div>
      </form>
    </dialog>
  );
}
