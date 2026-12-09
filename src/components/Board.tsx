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
import { DEFAULT_AGENT_PROMPT } from "../api";
import { t, type MessageKey } from "../i18n";
import type { BoardDto, TaskDto, TaskStatus } from "../types";
import { cn } from "../utils";
import { CheckIcon, PlusIcon, RobotIcon } from "./Icons";

const COLUMNS: Array<{ status: TaskStatus; labelKey: MessageKey }> = [
  { status: "backlog", labelKey: "column.backlog" },
  { status: "todo", labelKey: "column.todo" },
  { status: "in_progress", labelKey: "column.inProgress" },
  { status: "done", labelKey: "column.done" },
];

function columnTasks(board: BoardDto, status: TaskStatus): TaskDto[] {
  switch (status) {
    case "backlog":
      return board.backlog;
    case "todo":
      return board.todo;
    case "in_progress":
      return board.inProgress;
    case "done":
      return board.done;
  }
}

// Known placeholder keys of the agent prompt template; bracketed text outside
// this set is copied literally.
const AGENT_PLACEHOLDER = /\[(task_id|project_id|title|description|status|project_name)\]/g;

// Renders the agent command for one task: every known key is replaced with the
// task's or project's value, a missing description substitutes an empty string,
// and an empty template falls back to the built-in default. The command is user
// data, so the interface language never enters it.
function renderAgentPrompt(
  template: string,
  task: TaskDto,
  projectName: string,
): string {
  const values: Record<string, string> = {
    "[task_id]": String(task.id),
    "[project_id]": String(task.projectId),
    "[title]": task.title,
    "[description]": task.description ?? "",
    "[status]": task.status,
    "[project_name]": projectName,
  };
  const source = template === "" ? DEFAULT_AGENT_PROMPT : template;
  return source.replaceAll(AGENT_PLACEHOLDER, (match) => values[match]);
}

interface BoardProps {
  board: BoardDto;
  projectName: string;
  agentPrompt: string;
  onAddTask(status?: TaskStatus): void;
  onOpenTask(taskId: number): void;
  onMove(taskId: number, targetStatus: TaskStatus, targetIndex: number): void;
  onMenuDelete(taskId: number): void;
  clampEnabled: boolean;
  clampLines: number;
}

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
interface MenuState {
  status: TaskStatus;
  taskId: number | null;
}

export function Board({
  board,
  projectName,
  agentPrompt,
  onAddTask,
  onOpenTask,
  onMove,
  onMenuDelete,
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

  function copyAgentPrompt(task: TaskDto) {
    const command = renderAgentPrompt(agentPrompt, task, projectName);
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

  function openMenu(e: React.MouseEvent, status: TaskStatus, taskId: number | null) {
    e.preventDefault();
    // Suppress while a card is in flight: menu and drag would fight the pointer.
    if (activeTask !== null) return;
    const anchor = menuAnchorRef.current;
    const popover = menuPopoverRef.current;
    if (!anchor || !popover) return;
    anchor.style.left = `${e.clientX}px`;
    anchor.style.top = `${e.clientY}px`;
    setMenu({ status, taskId });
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

  function guardedOpen(taskId: number) {
    if (suppressClick.current) {
      suppressClick.current = false;
      return;
    }
    onOpenTask(taskId);
  }

  function handleDragStart(e: DragStartEvent) {
    suppressClick.current = true;
    const id = Number(e.active.id);
    const task = COLUMNS.flatMap((c) => columnTasks(board, c.status)).find((x) => x.id === id);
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
    const activeStatus = (active.data.current as { status: TaskStatus }).status;

    let targetStatus: TaskStatus;
    let targetIndex: number;
    if (typeof overId === "string" && overId.startsWith("column:")) {
      targetStatus = overId.slice("column:".length) as TaskStatus;
      targetIndex = columnTasks(board, targetStatus).length;
    } else {
      const overNum = Number(overId);
      if (Number.isNaN(overNum)) return;
      const overTask = COLUMNS.map((c) => columnTasks(board, c.status).find((x) => x.id === overNum))
        .find((x) => x !== undefined);
      if (!overTask) return;
      targetStatus = overTask.status;
      const column = columnTasks(board, targetStatus);
      const activeIndex = column.findIndex((x) => x.id === activeId);
      const overIndex = column.findIndex((x) => x.id === overNum);
      if (targetStatus === activeStatus && activeIndex !== -1 && activeIndex < overIndex) {
        targetIndex = overIndex;
      } else {
        targetIndex = column.filter((x) => x.id !== activeId).findIndex((x) => x.id === overNum);
      }
    }

    if (targetStatus === activeStatus) {
      const current = columnTasks(board, targetStatus).findIndex((x) => x.id === activeId);
      if (current === targetIndex) return;
    }
    // The board moves in this same frame, so hide the card the preview is
    // flying to until the animation cleanup reveals it.
    setLandingId(activeId);
    onMove(activeId, targetStatus, targetIndex);
  }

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
        className="grid min-h-0 flex-1 grid-cols-4 gap-3 p-3"
        // The clamp line count travels as a CSS custom property so every card
        // description picks it up without a class per column; `none` disables.
        style={
          {
            "--card-clamp-lines": clampEnabled ? String(clampLines) : "none",
          } as React.CSSProperties
        }
      >
        {COLUMNS.map(({ status, labelKey }) => (
          <BoardColumn
            key={status}
            status={status}
            label={t(labelKey)}
            tasks={columnTasks(board, status)}
            canAdd={status === "backlog"}
            landingId={landingId}
            copiedTaskId={copiedTaskId}
            onAddTask={onAddTask}
            onOpenTask={guardedOpen}
            onAgentCopy={copyAgentPrompt}
            onColumnMenu={(e) => openMenu(e, status, null)}
            onCardMenu={(e, taskId) => openMenu(e, status, taskId)}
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
          aria-label={t("board.menu.label")}
        >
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
            className="overflow-hidden rounded-xl border border-line bg-raised p-3 text-sm shadow-xl scale-[1.03]"
            // Same clamp var as the board root: the preview must match the
            // landing card, not the CSS fallback.
            style={
              {
                "--card-clamp-lines": clampEnabled ? String(clampLines) : "none",
              } as React.CSSProperties
            }
          >
            <TaskCardSurface task={activeTask} />
          </div>
        )}
      </DragOverlay>
    </DndContext>
  );
}

interface ColumnProps {
  status: TaskStatus;
  label: string;
  tasks: TaskDto[];
  canAdd: boolean;
  landingId: number | null;
  copiedTaskId: number | null;
  onAddTask(status?: TaskStatus): void;
  onOpenTask(taskId: number): void;
  onAgentCopy(task: TaskDto): void;
  onColumnMenu(e: React.MouseEvent): void;
  onCardMenu(e: React.MouseEvent, taskId: number): void;
}

function BoardColumn({
  status,
  label,
  tasks,
  canAdd,
  landingId,
  copiedTaskId,
  onAddTask,
  onOpenTask,
  onAgentCopy,
  onColumnMenu,
  onCardMenu,
}: ColumnProps) {
  const { setNodeRef, isOver } = useDroppable({ id: `column:${status}` });

  return (
    <div
      className="flex min-h-0 min-w-0 flex-col rounded-xl bg-sunken p-2"
      // The column body (including its empty space) opens the column menu;
      // cards stop propagation so their own menu wins.
      onContextMenu={onColumnMenu}
    >
      <header className="flex items-center justify-between px-1 pb-2">
        <h2 className="text-sm font-semibold text-muted">{label}</h2>
        {canAdd && (
          <button
            type="button"
            aria-label={t("column.addTask")}
            onClick={() => onAddTask()}
            className="grid size-7 place-items-center rounded-lg text-muted hover:bg-raised hover:text-ink"
          >
            <PlusIcon className="size-3.5" />
          </button>
        )}
      </header>
      <SortableContext items={tasks.map((task) => task.id)} strategy={verticalListSortingStrategy}>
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
              agentChecked={task.id === copiedTaskId}
              onAgentCopy={() => onAgentCopy(task)}
              onOpen={() => onOpenTask(task.id)}
              onMenu={(e) => onCardMenu(e, task.id)}
            />
          ))}
        </div>
      </SortableContext>
    </div>
  );
}

interface CardProps {
  task: TaskDto;
  // Hidden (but still laid out) while the drag preview flies into its slot.
  isLanding?: boolean;
  agentChecked: boolean;
  onAgentCopy(): void;
  onOpen(): void;
  onMenu(e: React.MouseEvent): void;
}

// Presentational card body, shared by the sortable card and the drag preview.
// The title sits in a sunken header band; when a description follows, a 1px
// divider in the card's border tone separates the two. The description keeps
// the line breaks the user entered.
interface TaskCardSurfaceProps {
  task: TaskDto;
  // Agent button wiring; the drag preview copy omits both, so its button
  // renders for visual parity but stays inert.
  agentChecked?: boolean;
  onAgentCopy?(): void;
}

function TaskCardSurface({ task, agentChecked = false, onAgentCopy }: TaskCardSurfaceProps) {
  return (
    <>
      <div
        className={cn(
          "-mx-3 -mt-3 flex items-start gap-2 bg-sunken px-3 py-2 text-sm font-semibold text-ink",
          task.description && "border-b border-line",
        )}
      >
        <span className="min-w-0 flex-1 break-words">{task.title}</span>
        <button
          type="button"
          aria-label={t("board.agent.copy")}
          // The pointer press must not reach the card's drag listeners, and the
          // click must not open the task detail.
          onPointerDown={(e) => e.stopPropagation()}
          onClick={(e) => {
            e.stopPropagation();
            onAgentCopy?.();
          }}
          className="grid size-6 shrink-0 cursor-pointer place-items-center rounded-lg text-muted hover:bg-raised hover:text-ink"
        >
          {agentChecked ? (
            <CheckIcon className="size-3.5" />
          ) : (
            <RobotIcon className="size-3.5" />
          )}
        </button>
      </div>
      {task.description && (
        <div className="card-clamp px-3 pt-2 pb-3 text-xs whitespace-pre-wrap break-words text-muted">
          {task.description}
        </div>
      )}
    </>
  );
}

function TaskCard({
  task,
  isLanding = false,
  agentChecked,
  onAgentCopy,
  onOpen,
  onMenu,
}: CardProps) {
  const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
    id: task.id,
    data: { status: task.status },
  });

  return (
    <article
      id={`task-card-${task.id}`}
      ref={setNodeRef}
      style={{ transform: CSS.Transform.toString(transform), transition }}
      {...attributes}
      {...listeners}
      onClick={onOpen}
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
        isDragging && "opacity-40",
        // Invisible, not removed: dnd-kit still measures this rect as the drop
        // animation's landing point, but only the preview should be visible.
        isLanding && "opacity-0",
      )}
    >
      <TaskCardSurface task={task} agentChecked={agentChecked} onAgentCopy={onAgentCopy} />
    </article>
  );
}