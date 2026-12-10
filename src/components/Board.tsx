import { useEffect, useId, useRef, useState } from "react";
import {
  DndContext,
  DragOverlay,
  PointerSensor,
  useDroppable,
  useSensor,
  useSensors,
  pointerWithin,
  type CollisionDetection,
  type DragEndEvent,
  type DragStartEvent,
} from "@dnd-kit/core";
import { SortableContext, useSortable, verticalListSortingStrategy } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import { DEFAULT_AGENT_DISPATCH_PROMPT, DEFAULT_AGENT_PROMPT } from "../api";
import { renderAgentPrompt } from "../agentPrompt";
import { hasMessageKey, t } from "../i18n";
import type {
  AgentStatusDto,
  BoardColumnDto,
  BoardDto,
  TaskDto,
} from "../types";
import { cn } from "../utils";
import { AgentIcon, CheckIcon, PlusIcon, StopIcon } from "./Icons";

interface BoardProps {
  board: BoardDto;
  projectName: string;
  agentPrompt: string;
  agentDispatchPrompt: string;
  // The stored integration preference: off keeps the robot button with a
  // Copy-only menu and omits the interrupt control — running sessions are
  // not tracked while off.
  agentIntegrationEnabled: boolean;
  // The resolved agent state of every mapped task, keyed by task id; the
  // cards read their own entry. Fed by `agent_statuses` on board load and
  // kept live by the `agent-event` stream.
  agentStatuses: Record<number, AgentStatusDto>;
  // Transient dispatch/interrupt failures of the current attempt, keyed by
  // task id; the service's own answers replace them.
  agentErrors: Record<number, string>;
  onAddTask(status: string): void;
  onOpenTask(taskId: number): void;
  onMove(taskId: number, targetStatus: string, targetIndex: number): void;
  onMenuDelete(taskId: number): void;
  onAgentDispatch(taskId: number, promptText: string): void;
  onAgentInterrupt(taskId: number): void;
  clampEnabled: boolean;
  clampLines: number;
}

// The busy rule: a running session or pending approvals — dispatch does
// nothing there (spec). A resolution error is not busy: the next attempt is
// the retry. The in-flight guard for the request window itself lives in App.
function agentBusy(status: AgentStatusDto | undefined): boolean {
  if (!status || status.error !== null) return false;
  if (status.permissions.length > 0) return true;
  return status.outcome === null;
}

// The card's execution display, derived from the resolved status; the
// transient command error wins while it stands, then the service's answer.
type AgentViewState =
  | "running"
  | "waiting"
  | "succeeded"
  | "failed"
  | "interrupted"
  | "error";

function agentView(
  status: AgentStatusDto | undefined,
  error: string | undefined,
): { state: AgentViewState; label: string } | null {
  if (error) return { state: "error", label: error };
  if (!status) return null;
  if (status.error !== null) return { state: "error", label: status.error };
  if (status.permissions.length > 0) {
    return { state: "waiting", label: t("agent.status.waiting") };
  }
  switch (status.outcome) {
    case "succeeded":
      return { state: "succeeded", label: t("agent.status.succeeded") };
    case "failed":
      return { state: "failed", label: t("agent.status.failed") };
    case "interrupted":
      return { state: "interrupted", label: t("agent.status.interrupted") };
    // No outcome yet: the session runs. An unknown outcome string stays on
    // the running display rather than inventing a state.
    default:
      return { state: "running", label: t("agent.status.running") };
  }
}

// The status dot tone per state; the label text stays muted except the two
// failure states, which read in the danger tone.
const AGENT_DOT_CLASSES: Record<AgentViewState, string> = {
  running: "bg-accent",
  waiting: "bg-warning",
  succeeded: "bg-success",
  failed: "bg-danger",
  interrupted: "bg-muted",
  error: "bg-danger",
};

// Column slot styles: one palette slot per stored status position, so a column
// takes its color from where it sits, not from which status it holds. The
// statuses table caps at five rows, so the ten slots never wrap. Complete class
// strings only — Tailwind's source scan must see every utility literally.
const COLUMN_DOT_CLASSES = [
  "bg-col-1",
  "bg-col-2",
  "bg-col-3",
  "bg-col-4",
  "bg-col-5",
  "bg-col-6",
  "bg-col-7",
  "bg-col-8",
  "bg-col-9",
  "bg-col-10",
];

// Slot 1's header line is fainter (25%) than the rest (30%).
const COLUMN_LINE_CLASSES = [
  "border-col-1/25",
  "border-col-2/30",
  "border-col-3/30",
  "border-col-4/30",
  "border-col-5/30",
  "border-col-6/30",
  "border-col-7/30",
  "border-col-8/30",
  "border-col-9/30",
  "border-col-10/30",
];

// The dot glow doubles as the glow flag: a non-null entry is a glowing slot
// carrying its own palette token, null leaves the dot flat (slots 1 and 4).
const COLUMN_GLOW_VARS: (string | null)[] = [
  null,
  "var(--color-col-2)",
  "var(--color-col-3)",
  null,
  "var(--color-col-5)",
  "var(--color-col-6)",
  "var(--color-col-7)",
  "var(--color-col-8)",
  "var(--color-col-9)",
  "var(--color-col-10)",
];

// Pointer-based collisions for cross-column drops: prefer the card under the
// pointer, otherwise the column; the dragged card itself never wins.
const collisionDetection: CollisionDetection = (args) => {
  const hits = pointerWithin(args).filter((c) => c.id !== args.active.id);
  const cards = hits.filter((c) => typeof c.id !== "string" || !c.id.startsWith("column:"));
  if (cards.length > 0) return [cards[0]];
  if (hits.length > 0) return [hits[0]];
  return pointerWithin(args);
};

// The open board context menu: which column it belongs to and, for the card
// variant, which card. Null while closed; the popover itself stays mounted.
// `agent` marks the card robot-button variant: one popover, two item sets —
// Copy/Execute for the agent menu, Create/Delete for the right-click menu.
interface MenuState {
  status: string;
  taskId: number | null;
  agent: boolean;
}

export function Board({
  board,
  projectName,
  agentPrompt,
  agentDispatchPrompt,
  agentIntegrationEnabled,
  agentStatuses,
  agentErrors,
  onAddTask,
  onOpenTask,
  onMove,
  onMenuDelete,
  onAgentDispatch,
  onAgentInterrupt,
  clampEnabled,
  clampLines,
}: BoardProps) {
  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
  );
  // A finished drag must not also register as a card click that opens the detail.
  const suppressClick = useRef(false);
  // The dragged card's own rect collides with itself in multi-container mode,
  // so remember the last real target seen during the drag.
  const lastOverRef = useRef<string | number | null>(null);
  // The card whose preview the DragOverlay follows; purely visual, never a
  // droppable target, so collision detection is unaffected.
  const [activeTask, setActiveTask] = useState<TaskDto | null>(null);
  // The optimistically-moved card renders invisible while the preview flies to
  // its slot, so only one copy is visible mid-flight. The node must stay in the
  // DOM: dnd-kit measures its rect as the drop animation's landing point.
  const [landingId, setLandingId] = useState<number | null>(null);
  // Board context menu: one popover instance, anchored at the cursor like the
  // rail chip menu (zero-size fixed anchor + showPopover({ source })).
  const menuId = useId();
  const menuAnchorRef = useRef<HTMLSpanElement>(null);
  const menuPopoverRef = useRef<HTMLDivElement>(null);
  const [menu, setMenu] = useState<MenuState | null>(null);
  // The card whose agent button shows its check-mark confirmation; one
  // board-level timer means a repeated copy restarts the window instead of
  // stacking timers.
  const [copiedTaskId, setCopiedTaskId] = useState<number | null>(null);
  const copyTimer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(copyTimer.current), []);
  // Session-only expansion: every card starts collapsed, so the set holds the
  // expanded ids. Task ids are globally unique, and the set dies with the
  // board component — leaving for the settings screen or restarting collapses
  // everything again. Nothing is persisted; a stale id after a delete is
  // simply never rendered.
  const [expandedIds, setExpandedIds] = useState<Set<number>>(() => new Set());

  function copyAgentPrompt(task: TaskDto) {
    const command = renderAgentPrompt(agentPrompt, DEFAULT_AGENT_PROMPT, task, projectName);
    navigator.clipboard.writeText(command).then(
      () => {
        window.clearTimeout(copyTimer.current);
        setCopiedTaskId(task.id);
        copyTimer.current = window.setTimeout(() => setCopiedTaskId(null), 1000);
      },
      (error: unknown) => {
        // The check-mark confirms success only; a denied write stays in the log.
        console.error("agent prompt copy rejected", error);
      },
    );
  }

  // The Execute menu item's activation: a busy session ignores it (spec),
  // and the in-flight guard for the request window itself lives in App. The
  // prompt renders from the dispatch template by the same rule as the copy.
  function dispatchAgent(task: TaskDto) {
    if (agentBusy(agentStatuses[task.id])) return;
    const promptText = renderAgentPrompt(
      agentDispatchPrompt,
      DEFAULT_AGENT_DISPATCH_PROMPT,
      task,
      projectName,
    );
    onAgentDispatch(task.id, promptText);
  }

  // The task the open menu points to; undefined while the menu is closed or
  // the card is gone from the board.
  function findMenuTask(menu: MenuState | null): TaskDto | undefined {
    if (menu?.taskId == null) return undefined;
    return board.columns
      .flatMap((column) => column.tasks)
      .find((task) => task.id === menu.taskId);
  }

  function openMenu(
    e: React.MouseEvent,
    status: string,
    taskId: number | null,
    agent = false,
  ) {
    e.preventDefault();
    // Suppress while a card is in flight: menu and drag would fight the pointer.
    if (activeTask !== null) return;
    const anchor = menuAnchorRef.current;
    const popover = menuPopoverRef.current;
    if (!anchor || !popover) return;
    // Keyboard activation (the context-menu key or Shift+F10) carries no
    // pointer position; the menu then anchors under the focused element, so it
    // opens where the user is looking instead of at the window corner.
    if (e.clientX === 0 && e.clientY === 0) {
      const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
      anchor.style.left = `${rect.left + 8}px`;
      anchor.style.top = `${rect.bottom}px`;
    } else {
      anchor.style.left = `${e.clientX}px`;
      anchor.style.top = `${e.clientY}px`;
    }
    setMenu({ status, taskId, agent });
    if (popover.matches(":popover-open")) popover.hidePopover();
    popover.showPopover({ source: anchor });
  }

  function closeMenu() {
    menuPopoverRef.current?.hidePopover();
    setMenu(null);
  }

  // Keyboard parity with the rail menu: once the open commit lands, focus the
  // first item so the focusgroup can take over arrow navigation.
  useEffect(() => {
    if (menu === null) return;
    const popover = menuPopoverRef.current;
    if (popover && popover.matches(":popover-open")) {
      popover.querySelector<HTMLButtonElement>("[role=menuitem]")?.focus();
    }
  }, [menu]);

  function toggleExpanded(taskId: number) {
    setExpandedIds((prev) => {
      const next = new Set(prev);
      if (!next.delete(taskId)) next.add(taskId);
      return next;
    });
  }

  // A tap toggles expansion. The click a finished drag leaves behind is
  // consumed without toggling — the drag already moved the card.
  function guardedToggle(taskId: number) {
    if (suppressClick.current) {
      suppressClick.current = false;
      return;
    }
    toggleExpanded(taskId);
  }

  function handleDragStart(e: DragStartEvent) {
    suppressClick.current = true;
    const id = Number(e.active.id);
    const task = board.columns
      .flatMap((column) => column.tasks)
      .find((x) => x.id === id);
    setActiveTask(task ?? null);
  }

  function handleDragEnd(e: DragEndEvent) {
    // The overlay is deliberately NOT cleared here: it stays mounted until the
    // drop animation ends (DragOverlay dropAnimation.sideEffects cleanup below),
    // so the preview flies from the release point into the landing slot. The
    // local board changes in the same frame (App.moveTask is optimistic), so the
    // landing slot is the card's real new position; the card sitting in it is
    // held invisible (landingId) until the preview lands.
    // A drag that ends under the pointer may still produce one click on a card;
    // let that click pass through guardedOpen, then restore normal clicks.
    setTimeout(() => {
      suppressClick.current = false;
    }, 0);
    const { active } = e;
    const overId =
      e.over && e.over.id !== active.id ? e.over.id : lastOverRef.current;
    lastOverRef.current = null;
    if (overId == null) return;
    const activeId = Number(active.id);
    const activeStatus = (active.data.current as { status: string }).status;

    const columns = board.columns;
    let target: BoardColumnDto;
    let targetIndex: number;
    if (typeof overId === "string" && overId.startsWith("column:")) {
      const column = columns.find((c) => c.status === overId.slice("column:".length));
      if (!column) return;
      target = column;
      targetIndex = column.tasks.length;
    } else {
      const overNum = Number(overId);
      if (Number.isNaN(overNum)) return;
      const column = columns.find((c) => c.tasks.some((x) => x.id === overNum));
      if (!column) return;
      target = column;
      const activeIndex = column.tasks.findIndex((x) => x.id === activeId);
      const overIndex = column.tasks.findIndex((x) => x.id === overNum);
      if (target.status === activeStatus && activeIndex !== -1 && activeIndex < overIndex) {
        targetIndex = overIndex;
      } else {
        targetIndex = column.tasks
          .filter((x) => x.id !== activeId)
          .findIndex((x) => x.id === overNum);
      }
    }

    if (target.status === activeStatus) {
      const current = target.tasks.findIndex((x) => x.id === activeId);
      if (current === targetIndex) return;
    }
    // The board moves in this same frame, so hide the card the preview is
    // flying to until the animation cleanup reveals it.
    setLandingId(activeId);
    onMove(activeId, target.status, targetIndex);
  }

  // The drag preview mirrors the dragged card's expansion state.
  const activeExpanded = activeTask !== null && expandedIds.has(activeTask.id);

  return (
    <DndContext
      sensors={sensors}
      collisionDetection={collisionDetection}
      onDragStart={handleDragStart}
      onDragOver={(e) => {
        if (e.over && e.over.id !== e.active.id) lastOverRef.current = e.over.id;
      }}
      onDragEnd={handleDragEnd}
      onDragCancel={() => {
        suppressClick.current = false;
        setActiveTask(null);
        setLandingId(null);
      }}    >
      <div
        className="grid min-h-0 flex-1 gap-3 p-3"
        // One equal-width track per status row, so every column the table can
        // hold stays side by side in a single row. The clamp line count
        // travels as a CSS custom property so every card description picks it
        // up without a class per column; `none` disables.
        style={
          {
            gridTemplateColumns: `repeat(${board.columns.length}, minmax(0, 1fr))`,
            "--card-clamp-lines": clampEnabled ? String(clampLines) : "none",
          } as React.CSSProperties
        }
      >
        {board.columns.map((column, index) => (
          <BoardColumn
            key={column.status}
            status={column.status}
            slot={index}
            // The label key names a catalog entry when the row carries one;
            // a foreign key falls back to the raw status key, in either
            // language.
            label={hasMessageKey(column.labelKey) ? t(column.labelKey) : column.status}
            tasks={column.tasks}
            canAdd={index === 0}
            landingId={landingId}
            copiedTaskId={copiedTaskId}
            agentStatuses={agentStatuses}
            agentErrors={agentErrors}
            onAddTask={onAddTask}
            expandedIds={expandedIds}
            onToggleTask={guardedToggle}
            onAgentMenu={(task, e) => openMenu(e, task.status, task.id, true)}
            // Off omits the interrupt control: the record is cleared, so no
            // session is tracked, and the control must not appear either.
            onAgentInterrupt={agentIntegrationEnabled ? onAgentInterrupt : undefined}
            onColumnMenu={(e) => openMenu(e, column.status, null)}
            onCardMenu={(e, taskId) => openMenu(e, column.status, taskId)}
          />
        ))}
      </div>
      <span className="chip-anchor" ref={menuAnchorRef} />
      <div
        popover="auto"
        id={menuId}
        ref={menuPopoverRef}
        className="chip-menu rounded-xl border border-line bg-raised p-1 shadow-lg"
      >
        <div
          {...({ focusgroup: "menu nomemory" } as object)}
          role="menu"
          aria-label={t(menu?.agent ? "board.agent.menu.label" : "board.menu.label")}
        >
          {menu?.agent ? (
            <>
              {/* The agent menu: Copy first, Execute second, on the same
                  popover machinery as the right-click menu. The click closes
                  the menu before the action runs; a busy session ignores
                  Execute inside the handler. */}
              <button
                type="button"
                role="menuitem"
                className="block w-full rounded-lg px-3 py-1.5 text-left text-sm text-ink hover:bg-sunken"
                onClick={() => {
                  const task = findMenuTask(menu);
                  closeMenu();
                  if (task) copyAgentPrompt(task);
                }}
              >
                {t("board.agent.menu.copy")}
              </button>
              {/* Off hides Execute: Copy stays available without the
                  integration, dispatch does not. */}
              {agentIntegrationEnabled && (
                <button
                  type="button"
                  role="menuitem"
                  className="block w-full rounded-lg px-3 py-1.5 text-left text-sm text-ink hover:bg-sunken"
                  onClick={() => {
                    const task = findMenuTask(menu);
                    closeMenu();
                    if (task) dispatchAgent(task);
                  }}
                >
                  {t("board.agent.menu.execute")}
                </button>
              )}
            </>
          ) : (
            <>
              {/* A card's menu opens its detail first: the card tap now
                  toggles expansion, so editing moved here. Column menus keep
                  Create only. */}
              {menu?.taskId != null && (
                <button
                  type="button"
                  role="menuitem"
                  className="block w-full rounded-lg px-3 py-1.5 text-left text-sm text-ink hover:bg-sunken"
                  onClick={() => {
                    const taskId = menu.taskId;
                    closeMenu();
                    if (taskId != null) onOpenTask(taskId);
                  }}
                >
                  {t("board.menu.edit")}
                </button>
              )}
              <button
                type="button"
                role="menuitem"
                className="block w-full rounded-lg px-3 py-1.5 text-left text-sm text-ink hover:bg-sunken"
                onClick={() => {
                  if (!menu) return;
                  closeMenu();
                  onAddTask(menu.status);
                }}
              >
                {t("board.menu.create")}
              </button>
              {menu?.taskId != null && (
                <button
                  type="button"
                  role="menuitem"
                  className="block w-full rounded-lg px-3 py-1.5 text-left text-sm font-medium text-danger hover:bg-sunken"
                  onClick={() => {
                    closeMenu();
                    onMenuDelete(menu.taskId as number);
                  }}
                >
                  {t("board.menu.delete")}
                </button>
              )}
            </>
          )}
        </div>
      </div>
      <DragOverlay
        // dnd-kit's default drop timing. sideEffects runs at animation start;
        // the cleanup it returns runs when the animation finishes — that is
        // where the preview and the invisible landing card are cleared (cancel
        // clears both immediately).
        dropAnimation={{
          duration: 250,
          easing: "cubic-bezier(0.18, 0.67, 0.6, 1.22)",
          sideEffects: () => () => {
            setActiveTask(null);
            setLandingId(null);
          },
        }}
      >
        {activeTask && (
          <div
            className={cn(
              "overflow-hidden rounded-xl border border-line bg-raised p-3 text-sm shadow-xl scale-[1.03]",
              // The preview's bottom band follows the dragged card's state:
              // collapsed cards end on the strip, expanded ones keep the
              // normal bottom padding under the description.
              activeExpanded ? "pb-1.5" : "pb-0",
            )}
            // Same clamp var as the board root: the preview must match the
            // landing card, not the CSS fallback.
            style={
              {
                "--card-clamp-lines": clampEnabled ? String(clampLines) : "none",
              } as React.CSSProperties
            }
          >
            {/* The preview carries the status display for visual parity; its
                buttons render inert because the handlers are omitted. */}
            <TaskCardSurface
              task={activeTask}
              expanded={activeExpanded}
              agentStatus={agentStatuses[activeTask.id]}
              agentError={agentErrors[activeTask.id]}
            />
          </div>
        )}
      </DragOverlay>
    </DndContext>
  );
}

interface ColumnProps {
  status: string;
  // Stored position: picks the status color and glow slot.
  slot: number;
  label: string;
  tasks: TaskDto[];
  canAdd: boolean;
  landingId: number | null;
  copiedTaskId: number | null;
  agentStatuses: Record<number, AgentStatusDto>;
  agentErrors: Record<number, string>;
  onAddTask(status: string): void;
  // The board's session-scoped expansion set; each card reads its own id.
  expandedIds: Set<number>;
  onToggleTask(taskId: number): void;
  onAgentMenu(task: TaskDto, e: React.MouseEvent): void;
  // Omitted while the integration is off — no session is tracked.
  onAgentInterrupt?: (taskId: number) => void;
  onColumnMenu(e: React.MouseEvent): void;
  onCardMenu(e: React.MouseEvent, taskId: number): void;
}

function BoardColumn({
  status,
  slot,
  label,
  tasks,
  canAdd,
  landingId,
  copiedTaskId,
  agentStatuses,
  agentErrors,
  onAddTask,
  expandedIds,
  onToggleTask,
  onAgentMenu,
  onAgentInterrupt,
  onColumnMenu,
  onCardMenu,
}: ColumnProps) {
  const { setNodeRef, isOver } = useDroppable({ id: `column:${status}` });
  const glow = COLUMN_GLOW_VARS[slot];

  return (
    <div
      className="flex min-h-0 min-w-0 flex-col rounded-xl bg-sunken"
      // The column body (including its empty space) opens the column menu;
      // cards stop propagation so their own menu wins.
      onContextMenu={onColumnMenu}
    >
      <header
        className={cn(
          "flex items-center justify-between border-b px-3 py-2.5",
          COLUMN_LINE_CLASSES[slot],
        )}
      >
        <div className="flex min-w-0 items-center gap-2">
          <span
            aria-hidden="true"
            className={cn(
              "size-2 shrink-0 rounded-full",
              COLUMN_DOT_CLASSES[slot],
              glow && "col-glow",
            )}
            style={glow ? ({ "--col-glow": glow } as React.CSSProperties) : undefined}
          />
          <h2 className="text-sm font-semibold uppercase tracking-[0.06em] text-ink">
            {label}
          </h2>
          <span className="rounded bg-count-bg px-1.5 py-0.5 text-[11px] text-muted">
            {tasks.length}
          </span>
        </div>
        {canAdd && (
          <button
            type="button"
            aria-label={t("column.addTask")}
            onClick={() => onAddTask(status)}
            // The 28px control keeps its hit area but borrows the header's
            // vertical padding (negative margins), so the first column's
            // header is exactly as tall as every other header; it stays
            // vertically centered. The right margin halves the header's 12px
            // inset, bringing the control 6px from the column edge.
            className="grid size-7 -my-1 -mr-1.5 shrink-0 place-items-center rounded-lg text-muted hover:bg-raised hover:text-ink"
          >
            <PlusIcon className="size-3.5" strokeWidth={1.5} />
          </button>
        )}
      </header>
      <SortableContext items={tasks.map((task) => task.id)} strategy={verticalListSortingStrategy}>
        {/* The card body keeps the gutters the column wrapper used to provide,
            now that the header line runs full-bleed. */}
        <div className="flex min-h-0 flex-1 flex-col p-2">
          <div
            ref={setNodeRef}
            className={cn(
              "flex min-h-16 flex-1 flex-col gap-2 overflow-y-auto rounded-lg p-0.5",
              isOver && "bg-raised",
            )}
          >
            {tasks.map((task) => (
              <TaskCard
                key={task.id}
                task={task}
                isLanding={task.id === landingId}
                expanded={expandedIds.has(task.id)}
                agentChecked={task.id === copiedTaskId}
                agentStatus={agentStatuses[task.id]}
                agentError={agentErrors[task.id]}
                onAgentMenu={(e) => onAgentMenu(task, e)}
                onAgentInterrupt={onAgentInterrupt}
                onToggle={() => onToggleTask(task.id)}
                onMenu={(e) => onCardMenu(e, task.id)}
              />
            ))}
          </div>
        </div>
      </SortableContext>
    </div>
  );
}

interface CardProps {
  task: TaskDto;
  // Hidden (but still laid out) while the drag preview flies into its slot.
  isLanding?: boolean;
  // Session-scoped expansion: collapsed reveals only the title band and the
  // sunken strip; expanded shows the description.
  expanded: boolean;
  agentChecked: boolean;
  agentStatus?: AgentStatusDto;
  agentError?: string;
  onAgentMenu(e: React.MouseEvent): void;
  // Omitted while the integration is off — no session is tracked.
  onAgentInterrupt?: (taskId: number) => void;
  onToggle(): void;
  onMenu(e: React.MouseEvent): void;
}

// Presentational card body, shared by the sortable card and the drag preview.
// The title sits in a sunken header band; when a description follows, a 1px
// divider in the card's border tone separates the two. The description keeps
// the line breaks the user entered.
interface TaskCardSurfaceProps {
  task: TaskDto;
  // Collapsed renders the title band plus the empty sunken strip; expanded
  // renders the description in its place. A task without a description has
  // nothing to reveal, so it keeps the collapsed silhouette either way.
  expanded: boolean;
  // Agent wiring; the drag preview copy omits the handlers, so the button
  // renders for visual parity but stays inert.
  agentChecked?: boolean;
  onAgentMenu?(e: React.MouseEvent): void;
  onAgentInterrupt?(taskId: number): void;
  // The execution display; the preview passes it for parity without handlers.
  agentStatus?: AgentStatusDto;
  agentError?: string;
}

function TaskCardSurface({
  task,
  expanded,
  agentChecked = false,
  onAgentMenu,
  onAgentInterrupt,
  agentStatus,
  agentError,
}: TaskCardSurfaceProps) {
  const view = agentView(agentStatus, agentError);
  const running = view?.state === "running";
  const showDescription = expanded && task.description !== null;
  return (
    <>
      <div className="-mx-3 -mt-3 flex items-center gap-2 border-b border-line bg-sunken px-3 py-1.5 text-sm font-semibold text-ink">
        <span className="min-w-0 flex-1 break-words">{task.title}</span>
        {/* The one agent control: the agent button opens the board's context
            menu popover with Copy and Execute. The check-mark confirms a
            copy for the same 1000ms window the old copy button used. */}
        <button
          type="button"
          aria-label={t("board.agent.menu.label")}
          // The pointer press must not reach the card's drag listeners, and the
          // click must not open the task detail.
          onPointerDown={(e) => e.stopPropagation()}
          onClick={(e) => {
            e.stopPropagation();
            onAgentMenu?.(e);
          }}
          className="grid size-7 shrink-0 cursor-pointer place-items-center rounded-lg text-muted hover:bg-raised hover:text-ink"
        >
          {agentChecked ? (
            <CheckIcon className="size-5" />
          ) : (
            <AgentIcon className="size-5" />
          )}
        </button>
        {running && onAgentInterrupt && (
          <button
            type="button"
            aria-label={t("board.agent.interrupt")}
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              onAgentInterrupt(task.id);
            }}
            className="grid size-7 shrink-0 cursor-pointer place-items-center rounded-lg text-danger hover:bg-raised"
          >
            <StopIcon className="size-5" />
          </button>
        )}
      </div>
      {view && (
        <div
          className={cn(
            "flex items-center gap-1.5 px-3 pt-1.5 pb-1",
            showDescription && "border-b border-line pb-1.5",
          )}
        >
          <span
            aria-hidden="true"
            className={cn("size-1.5 shrink-0 rounded-full", AGENT_DOT_CLASSES[view.state])}
          />
          <span
            title={view.label}
            className={cn(
              "truncate text-xs",
              view.state === "failed" || view.state === "error"
                ? "text-danger"
                : "text-muted",
            )}
          >
            {view.label}
          </span>
        </div>
      )}
      {showDescription && (
        // The clamp box must stay exactly N × --card-desc-leading tall, so the
        // vertical spacing lives in margins, not padding (see .card-clamp).
        <div className="card-clamp mt-2 mb-1.5 text-[13px] leading-[var(--card-desc-leading)] whitespace-pre-wrap break-words text-muted">
          {task.description}
        </div>
      )}
      {!showDescription && (
        // Collapsed silhouette: the title band's divider (above) plus this
        // full-bleed 5px sunken strip, flush with the card's bottom edge. The
        // card drops its bottom padding in this state so the strip is the
        // bottom; every card gets it, description or not.
        <div aria-hidden="true" className="-mx-3 h-[5px] bg-sunken" />
      )}
    </>
  );
}

function TaskCard({
  task,
  isLanding = false,
  expanded,
  agentChecked,
  agentStatus,
  agentError,
  onAgentMenu,
  onAgentInterrupt,
  onToggle,
  onMenu,
}: CardProps) {
  const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
    id: task.id,
    data: { status: task.status },
  });
  const showDescription = expanded && task.description !== null;

  return (
    <article
      id={`task-card-${task.id}`}
      ref={setNodeRef}
      style={{ transform: CSS.Transform.toString(transform), transition }}
      {...attributes}
      {...listeners}
      aria-expanded={expanded}
      onClick={onToggle}
      onKeyDown={(e) => {
        // Only the card itself toggles: a key press inside the agent or the
        // interrupt button belongs to that button.
        if (e.target !== e.currentTarget) return;
        if (e.key !== "Enter" && e.key !== " ") return;
        // Space would otherwise scroll the column.
        e.preventDefault();
        onToggle();
      }}
      onContextMenu={(e) => {
        // The card menu wins over the column menu behind it.
        e.stopPropagation();
        onMenu(e);
      }}
      className={cn(
        // shrink-0: the card is a flex item of the column's scroll container;
        // without it the `overflow-hidden` below (which zeroes the automatic
        // min-height) lets flex shrink the card instead of overflowing, killing
        // the column scroll.
        "shrink-0 cursor-grab touch-none overflow-hidden rounded-xl border border-line bg-raised p-3 text-sm active:cursor-grabbing",
        // The collapsed strip is the card's bottom edge, so the bottom padding
        // goes away; expanded keeps the normal band under the description.
        showDescription ? "pb-1.5" : "pb-0",
        isDragging && "opacity-40",
        // Invisible, not removed: dnd-kit still measures this rect as the drop
        // animation's landing point, but only the preview should be visible.
        isLanding && "opacity-0",
      )}
    >
      <TaskCardSurface
        task={task}
        expanded={expanded}
        agentChecked={agentChecked}
        agentStatus={agentStatus}
        agentError={agentError}
        onAgentMenu={onAgentMenu}
        onAgentInterrupt={onAgentInterrupt}
      />
    </article>
  );
}