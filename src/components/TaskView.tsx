import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "../api";
import { useT } from "../i18n";
import { parseMarkdown } from "../markdown";
import type { TaskDto } from "../types";
import {
  AttachmentStrip,
  type AttachmentStripHandle,
} from "./AttachmentStrip";
import { EditBlock } from "./EditBlock";
import { TrashIcon } from "./Icons";
import { Markdown } from "./Markdown";

interface TaskViewProps {
  task: TaskDto;
  onClose(): void;
  onDelete(): void;
  // Refreshes the board and the week strip after a committed block, so the
  // board card and the strip entry show the new value immediately.
  onDataChanged(): void;
}

type Tab = "description" | "agent";

// The Agent tab's unread counter. It stays hidden at zero; the chat behind
// the tab makes it live with task-agent-chat.
const UNREAD_COUNT = 0;

// Maps a rejected block save to its catalog message: the known validation
// rules name their reason, everything else falls back to the generic line.
function mapSaveError(error: unknown, t: ReturnType<typeof useT>): string {
  const message = error instanceof Error ? error.message : String(error);
  if (/title must not be empty/.test(message)) {
    return t("detail.saveError.emptyTitle");
  }
  if (/description must not be empty/.test(message)) {
    return t("detail.saveError.emptyDescription");
  }
  return t("detail.saveError");
}

// Only the selected tab carries the underline — drawn on a pseudo-element's
// border (forced-colors keeps borders, drops backgrounds), plus the colour
// shift — never the colour alone. Dimensions stay identical between the two
// states.
function tabClass(selected: boolean): string {
  return [
    "relative px-3 py-2 text-sm font-medium",
    selected
      ? "text-ink after:absolute after:inset-x-0 after:bottom-0 after:h-0 after:border-b-2 after:border-accent after:content-['']"
      : "text-muted hover:text-ink",
  ].join(" ");
}

// The view card: reading the default. No form and no card-level save — the
// title and the description commit through their own blocks, the footer
// carries Delete and Close, and the tabs hold the description and the agent
// placeholder. The card seeds its own title/description state from the task
// once; the snapshot in App stays a seed, because tab content unmounts on
// switch and the board refreshes from the commit, not from the card.
export function TaskView({ task, onClose, onDelete, onDataChanged }: TaskViewProps) {
  const t = useT();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const confirmRef = useRef<HTMLDialogElement>(null);
  const stripRef = useRef<AttachmentStripHandle>(null);
  const descriptionTabRef = useRef<HTMLButtonElement>(null);
  const agentTabRef = useRef<HTMLButtonElement>(null);

  const [title, setTitle] = useState(task.title);
  const [description, setDescription] = useState(task.description ?? "");
  // Which block is editable, if any: entering one discards the other's
  // draft, and switching tabs unmounts the content with it.
  const [editing, setEditing] = useState<"title" | "description" | null>(null);
  // Description is the default on every open: the component mounts fresh per
  // task (App keys it), so the state starts here every time.
  const [tab, setTab] = useState<Tab>("description");
  const [imageError, setImageError] = useState<string | null>(null);

  // Parse once per description: tab switches and unrelated re-renders reuse
  // the tree.
  const blocks = useMemo(() => parseMarkdown(description), [description]);

  useEffect(() => {
    dialogRef.current?.showModal();
  }, []);

  // A committed block sends its new value plus the other field's current
  // value: every updateTask call is a full overwrite, and the stored task
  // never loses data.
  async function commitTitle(next: string): Promise<string | null> {
    const trimmed = next.trim();
    if (trimmed === "") return t("detail.saveError.emptyTitle");
    try {
      await api.updateTask(task.id, trimmed, description);
      setTitle(trimmed);
      setEditing(null);
      onDataChanged();
      return null;
    } catch (error) {
      console.error("task title save rejected", error);
      return mapSaveError(error, t);
    }
  }

  async function commitDescription(next: string): Promise<string | null> {
    const trimmed = next.trim();
    // A blank description falls back to the title, as the merged form did:
    // the stored description stays non-empty.
    const final = trimmed !== "" ? trimmed : title.trim();
    try {
      await api.updateTask(task.id, title, final);
      setDescription(final);
      setEditing(null);
      onDataChanged();
      return null;
    } catch (error) {
      console.error("task description save rejected", error);
      return mapSaveError(error, t);
    }
  }

  // Selection follows focus: the arrow moves focus and selects in one step,
  // Home/End jump to the ends.
  function onTabKeyDown(e: React.KeyboardEvent, current: Tab) {
    let next: Tab;
    if (e.key === "ArrowRight") next = current === "description" ? "agent" : "description";
    else if (e.key === "ArrowLeft") next = current === "agent" ? "description" : "agent";
    else if (e.key === "Home") next = "description";
    else if (e.key === "End") next = "agent";
    else return;
    e.preventDefault();
    setTab(next);
    (next === "description" ? descriptionTabRef : agentTabRef).current?.focus();
  }

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      // The engine delivers the cancel event to every open modal dialog, so
      // while the preview is stacked on top the view refuses it: Escape
      // belongs to the lightbox, and the view stays put underneath.
      onCancel={(e) => {
        if (stripRef.current?.previewOpen()) e.preventDefault();
      }}
      // Light dismiss: backdrop clicks close the dialog natively. The edit
      // drafts live inside the unmounting blocks, so every dismissal
      // discards them without any interception.
      {...({ closedby: "any" } as object)}
      aria-labelledby="task-view-title-block"
      onPaste={(e) => stripRef.current?.paste(e)}
      // The minimum height matches the card's width (a square card), so short
      // tasks do not collapse into a short strip; the footer pins to the
      // bottom via mt-auto in the column flow.
      className="m-auto flex min-h-[39rem] w-[39rem] max-w-[90vw] flex-col rounded-2xl border border-line bg-sunken p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      {/* The title is the card's heading, editable in place and labelled
          nowhere else. */}
      <div id="task-view-title-block">
        <EditBlock
          value={title}
          editing={editing === "title"}
          onEdit={() => setEditing("title")}
          onCancel={() => setEditing(null)}
          onCommit={commitTitle}
          canCommit={(value) => value.trim() !== ""}
          enterCommits
          editLabel={t("detail.block.edit")}
          saveLabel={t("detail.block.save")}
          cancelLabel={t("detail.block.cancel")}
          read={<h2 className="text-lg font-semibold break-words">{title}</h2>}
          editor={({ value, onChange }) => (
            <input
              autoFocus
              value={value}
              onChange={(e) => onChange(e.target.value)}
              className="detail-focus w-full rounded-lg border border-line bg-raised px-3 py-2 text-sm text-ink"
            />
          )}
        />
      </div>

      <div
        role="tablist"
        aria-label={t("detail.tabsLabel")}
        className="mt-3 flex gap-1 border-b border-line"
      >
        <button
          type="button"
          role="tab"
          id="task-view-tab-description"
          aria-selected={tab === "description"}
          aria-controls="task-view-panel-description"
          tabIndex={tab === "description" ? 0 : -1}
          ref={descriptionTabRef}
          onClick={() => setTab("description")}
          onKeyDown={(e) => onTabKeyDown(e, "description")}
          className={tabClass(tab === "description")}
        >
          {t("detail.tab.description")}
        </button>
        <button
          type="button"
          role="tab"
          id="task-view-tab-agent"
          aria-selected={tab === "agent"}
          aria-controls="task-view-panel-agent"
          tabIndex={tab === "agent" ? 0 : -1}
          ref={agentTabRef}
          onClick={() => setTab("agent")}
          onKeyDown={(e) => onTabKeyDown(e, "agent")}
          className={tabClass(tab === "agent")}
        >
          {t("detail.tab.agent")}
          {/* The counter stays hidden at zero. */}
          {UNREAD_COUNT > 0 && (
            <span className="ml-1.5 rounded-full bg-accent px-1.5 py-0.5 text-[10px] font-medium text-on-accent">
              {UNREAD_COUNT}
            </span>
          )}
        </button>
      </div>

      {tab === "description" ? (
        <div
          role="tabpanel"
          id="task-view-panel-description"
          aria-labelledby="task-view-tab-description"
          // The panel fills the space between the tabs and the footer: the
          // scroll view takes the stretch, the strip keeps its natural height.
          className="flex min-h-0 flex-1 flex-col"
        >
          {/* The description scrolls inside this view; the card itself does
              not. The strip sits below it, pinned to the bottom. */}
          <div className="mt-2 min-h-0 flex-1 overflow-y-auto rounded-lg bg-sunken py-0.5 pr-0.5">
            <EditBlock
              value={description}
              editing={editing === "description"}
              onEdit={() => setEditing("description")}
              onCancel={() => setEditing(null)}
              onCommit={commitDescription}
              canCommit={() => true}
              editLabel={t("detail.block.edit")}
              saveLabel={t("detail.block.save")}
              cancelLabel={t("detail.block.cancel")}
              read={<Markdown blocks={blocks} />}
              editor={({ value, onChange }) => (
                <textarea
                  autoFocus
                  value={value}
                  onChange={(e) => onChange(e.target.value)}
                  className="detail-focus block min-h-30 w-full resize-none rounded-lg border border-line bg-raised px-3 py-2 text-sm text-ink field-sizing-content"
                />
              )}
            />
          </div>
          <div className="shrink-0">
            <AttachmentStrip taskId={task.id} onError={setImageError} ref={stripRef} />
          </div>
          {imageError && (
            <p className="mt-2 text-xs text-danger" role="alert">
              {imageError}
            </p>
          )}
        </div>
      ) : (
        <div
          role="tabpanel"
          id="task-view-panel-agent"
          aria-labelledby="task-view-tab-agent"
          // No focusable content: the panel itself takes the tab stop.
          tabIndex={0}
        >
          <p className="py-8 text-center text-sm text-muted">{t("detail.agent.empty")}</p>
        </div>
      )}

      <div className="mt-auto flex items-center justify-between pt-4">
        <button
          type="button"
          onClick={() => confirmRef.current?.showModal()}
          aria-label={t("detail.delete")}
          title={t("detail.delete")}
          className="grid size-10 place-items-center rounded-xl border border-line text-danger hover:bg-sunken"
        >
          <TrashIcon className="size-5" />
        </button>
        <button
          type="button"
          onClick={() => dialogRef.current?.close()}
          className="detail-focus rounded-lg border border-line px-3 py-1.5 text-sm font-medium hover:bg-raised"
        >
          {t("detail.close")}
        </button>
      </div>

      <dialog
        ref={confirmRef}
        // The confirm's close must not travel up to the card's onClose: the
        // dialog close event dispatches along the tree, so without stopping it
        // here, closing the confirm (Escape, Cancel) also closes the card.
        onClose={(e) => e.stopPropagation()}
        aria-labelledby="detail-confirm-title"
        className="m-auto w-80 rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
      >
        <h2 id="detail-confirm-title" className="mb-2 text-base font-semibold">
          {t("dialog.deleteTask.title")}
        </h2>
        <p className="text-sm text-muted">{t("dialog.deleteTask.body")}</p>
        <div className="mt-4 flex justify-end gap-2">
          <button
            type="button"
            autoFocus
            onClick={() => confirmRef.current?.close()}
            className="detail-focus rounded-lg border border-line px-3 py-1.5 text-sm"
          >
            {t("dialog.action.cancel")}
          </button>
          <button
            type="button"
            onClick={() => {
              confirmRef.current?.close();
              onDelete();
            }}
            className="detail-focus rounded-lg bg-danger px-3 py-1.5 text-sm font-medium text-white"
          >
            {t("dialog.deleteTask.confirm")}
          </button>
        </div>
      </dialog>
    </dialog>
  );
}
