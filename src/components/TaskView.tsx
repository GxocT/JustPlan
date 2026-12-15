import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "../api";
import { useT } from "../i18n";
import { parseMarkdown } from "../markdown";
import type { AgentStatusDto, TaskDto } from "../types";
import { AgentChat } from "./AgentChat";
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
  // Refreshes the board after a committed block, so the board card shows the
  // new value immediately.
  onDataChanged(): void;
  // The task's live agent state behind the Agent tab: pending permission
  // requests render as question messages in the thread. Absent while the
  // integration is off or the state has not resolved.
  agentStatus?: AgentStatusDto;
  // Re-resolves the agent statuses after a question's reply was applied.
  onPermissionsChanged(): void;
}

type Tab = "description" | "agent";

// The Agent tab's unread counter. It stays hidden at zero; the chat behind
// the tab carries the counter's place, and the value stays zero until an
// unread source is defined (task-agent-chat migration note).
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

// The footer's Close button keeps the shared button box so future footer
// actions stay equal-sized.
const footerButton =
  "detail-focus w-24 rounded-lg border px-2 py-1.5 text-center text-sm font-medium";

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

// The view card: reading the default, and typing saves itself — a debounce
// collapses a burst of keystrokes into one updateTask call, blur/Enter flushes
// the tail. No Save/Cancel controls: the footer carries Delete and Close, and
// the tabs hold the description and the agent placeholder. The card seeds its
// own title/description state from the task once; the snapshot in App stays a
// seed, because tab content unmounts on switch and the board refreshes from
// the save, not from the card.
export function TaskView({
  task,
  onClose,
  onDelete,
  onDataChanged,
  agentStatus,
  onPermissionsChanged,
}: TaskViewProps) {
  const t = useT();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const confirmRef = useRef<HTMLDialogElement>(null);
  const stripRef = useRef<AttachmentStripHandle>(null);
  const descriptionTabRef = useRef<HTMLButtonElement>(null);
  const agentTabRef = useRef<HTMLButtonElement>(null);

  const [title, setTitle] = useState(task.title);
  const [description, setDescription] = useState(task.description ?? "");
  // Which block is editable, if any: entering one discards the other's
  // draft, and switching tabs cancels the edit with it.
  const [editing, setEditing] = useState<"title" | "description" | null>(null);
  // The draft of the block being edited and the last refused save's message:
  // auto-save owns the commit, the refusal reason stays visible under the
  // footer until the next successful save or a re-entry into the block.
  const [draft, setDraft] = useState("");
  const [saveError, setSaveError] = useState<string | null>(null);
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

  // Typed changes save themselves: a short debounce turns a burst of typing
  // into one updateTask call, and the field's blur flushes the tail before
  // the block leaves edit mode. A blank title never saves; a blank
  // description falls back to the title, as the merged form did.
  async function saveBlock(block: "title" | "description", value: string) {
    const trimmed = value.trim();
    if (block === "title") {
      if (trimmed === "") return;
      try {
        await api.updateTask(task.id, trimmed, description);
        setTitle(trimmed);
        setSaveError(null);
        onDataChanged();
      } catch (error) {
        console.error("task title auto-save rejected", error);
        setSaveError(mapSaveError(error, t));
      }
      return;
    }
    const final = trimmed !== "" ? trimmed : title.trim();
    try {
      await api.updateTask(task.id, title, final);
      setDescription(final);
      setSaveError(null);
      onDataChanged();
    } catch (error) {
      console.error("task description auto-save rejected", error);
      setSaveError(mapSaveError(error, t));
    }
  }

  // The debounce: while a block edits, every keystroke restarts the timer
  // and the last one fires the save. A draft equal to the stored value — or
  // a blank title — has nothing to save. A refused save leaves the stored
  // value untouched and the reason under the footer.
  useEffect(() => {
    if (editing === null) return;
    const block = editing;
    const current = block === "title" ? title : description;
    if (draft === current) return;
    if (block === "title" && draft.trim() === "") return;
    const timer = window.setTimeout(() => void saveBlock(block, draft), 400);
    return () => window.clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draft, editing, title, description]);

  // Leaving a block (click outside the field, blur, Enter): flush any
  // un-debounced keystroke, then return to the read view. The guard keeps a
  // single gesture — pointerdown plus the field's blur — from flushing twice.
  const leavingRef = useRef(false);
  function flushAndLeave() {
    if (leavingRef.current) return;
    leavingRef.current = true;
    if (editing !== null) {
      const block = editing;
      const current = block === "title" ? title : description;
      if (draft !== current && !(block === "title" && draft.trim() === "")) {
        void saveBlock(block, draft);
      }
    }
    setEditing(null);
  }

  // Selection follows focus: the arrow moves focus and selects in one step,
  // Home/End jump to the ends. Switching tabs cancels the edit: the block
  // unmounts and its draft goes with it.
  function selectTab(next: Tab) {
    if (next === tab) return;
    setTab(next);
    setEditing(null);
    setSaveError(null);
  }

  function onTabKeyDown(e: React.KeyboardEvent, current: Tab) {
    let next: Tab;
    if (e.key === "ArrowRight") next = current === "description" ? "agent" : "description";
    else if (e.key === "ArrowLeft") next = current === "agent" ? "description" : "agent";
    else if (e.key === "Home") next = "description";
    else if (e.key === "End") next = "agent";
    else return;
    e.preventDefault();
    selectTab(next);
    (next === "description" ? descriptionTabRef : agentTabRef).current?.focus();
  }

  // Entering a block seeds its draft from the stored value and clears a
  // previous refusal: the block always opens on what is stored.
  function startEdit(block: "title" | "description") {
    leavingRef.current = false;
    setDraft(block === "title" ? title : description);
    setSaveError(null);
    setEditing(block);
  }

  // The title's bare Enter hands off: flush the title draft, then open the
  // description with the caret at its end. Ctrl+Enter (and the checkmark,
  // the outside click, the blur) still leave edit mode outright.
  const caretToEndRef = useRef(false);
  function handoffToDescription() {
    const trimmed = draft.trim();
    if (trimmed !== "" && draft !== title) void saveBlock("title", trimmed);
    caretToEndRef.current = true;
    setDraft(description);
    setSaveError(null);
    setEditing("description");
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
      // draft lives in this component's state, so every dismissal (which
      // unmounts the card) discards it without any interception.
      {...({ closedby: "any" } as object)}
      aria-labelledby="task-view-title-block"
      onPaste={(e) => stripRef.current?.paste(e)}
      // Clicking anywhere outside the active field — the card background,
      // the tabs, the strip — leaves edit mode; the field's own blur covers
      // the keyboard paths. The field itself keeps the edit.
      onPointerDown={(e) => {
        if (editing === null) return;
        const target = e.target;
        if (target instanceof Element && target.closest("[data-autosave-field]")) return;
        flushAndLeave();
      }}
      // The minimum height matches the card's width (a square card), so short
      // tasks do not collapse into a short strip; the footer pins to the
      // bottom via mt-auto in the column flow.
      className="m-auto flex min-h-[39rem] w-[39rem] max-w-[90vw] flex-col rounded-2xl border border-line bg-sunken p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      {/* The title is the card's heading, editable in place and labelled
          nowhere else. */}
      <div id="task-view-title-block">
        <EditBlock
          editing={editing === "title"}
          onEdit={() => startEdit("title")}
          editLabel={t("detail.block.edit")}
          onDone={flushAndLeave}
          doneLabel={t("detail.block.done")}
          read={<h2 className="text-lg font-semibold break-words">{title}</h2>}
          edit={
            <input
              autoFocus
              data-autosave-field
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              // Ctrl+Enter leaves edit mode; a bare Enter hands the draft
              // over to the description, caret at its end.
              onKeyDown={(e) => {
                if (e.key !== "Enter") return;
                e.preventDefault();
                if (e.ctrlKey) flushAndLeave();
                else handoffToDescription();
              }}
              // Blur flushes the tail before the block leaves edit mode.
              onBlur={() => flushAndLeave()}
              className="detail-focus w-full rounded-lg border border-line bg-raised px-3 py-2 text-sm text-ink"
            />
          }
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
          onClick={() => selectTab("description")}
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
          onClick={() => selectTab("agent")}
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
              editing={editing === "description"}
              onEdit={() => startEdit("description")}
              editLabel={t("detail.block.edit")}
              onDone={flushAndLeave}
              doneLabel={t("detail.block.done")}
              read={<Markdown blocks={blocks} />}
              edit={
                <textarea
                  autoFocus
                  data-autosave-field
                  ref={(el) => {
                    // A handoff from the title asks for the caret at the end.
                    if (el && caretToEndRef.current) {
                      caretToEndRef.current = false;
                      el.focus();
                      el.setSelectionRange(el.value.length, el.value.length);
                    }
                  }}
                  value={draft}
                  onChange={(e) => setDraft(e.target.value)}
                  onBlur={() => flushAndLeave()}
                  // Ctrl+Enter leaves the block like the checkmark and the
                  // card background do; a bare Enter stays a newline.
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && e.ctrlKey) {
                      e.preventDefault();
                      flushAndLeave();
                    }
                  }}
                  className="detail-focus block min-h-30 w-full resize-none rounded-lg border border-line bg-raised px-3 py-2 text-sm text-ink field-sizing-content"
                />
              }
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
          // No focusable content while the thread is empty: the panel itself
          // takes the tab stop. The chat brings its own focusables.
          tabIndex={0}
          className="flex min-h-0 flex-1 flex-col"
        >
          <AgentChat
            taskId={task.id}
            agentStatus={agentStatus}
            onPermissionsChanged={onPermissionsChanged}
          />
        </div>
      )}

      <div className="mt-auto flex items-center justify-between pt-4">
        <button
          type="button"
          onClick={() => confirmRef.current?.showModal()}
          aria-label={t("detail.delete")}
          title={t("detail.delete")}
          className="grid size-10 place-items-center rounded-lg border border-line text-danger hover:bg-sunken"
        >
          <TrashIcon className="size-5" />
        </button>
        {/* No Save/Cancel: typed changes save themselves (debounced, flushed
            on blur/Enter), so the footer carries only Close. */}
        <button
          type="button"
          onClick={() => dialogRef.current?.close()}
          className={`${footerButton} border-line hover:bg-raised`}
        >
          {t("detail.close")}
        </button>
      </div>
      {saveError && (
        <p role="alert" className="mt-2 text-right text-xs text-danger">
          {saveError}
        </p>
      )}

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
