import { useRef, useState } from "react";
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
import { t, type MessageKey } from "../i18n";
import type { BoardDto, TaskDto, TaskStatus } from "../types";
import { cn } from "../utils";
import { PlusIcon } from "./Icons";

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

interface BoardProps {
  board: BoardDto;
  onAddTask(): void;
  onOpenTask(taskId: number): void;
  onMove(taskId: number, targetStatus: TaskStatus, targetIndex: number): void;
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

export function Board({ board, onAddTask, onOpenTask, onMove }: BoardProps) {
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
    // drop animation completes (DragOverlay dropAnimation.onComplete below), so
    // the preview flies from the release point into the landing slot. The local
    // board changes in the same frame (App.moveTask is optimistic), so the
    // landing slot is the card's real new position.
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
      }}    >
      <div className="grid min-h-0 flex-1 grid-cols-4 gap-3 p-3">
        {COLUMNS.map(({ status, labelKey }) => (
          <BoardColumn
            key={status}
            status={status}
            label={t(labelKey)}
            tasks={columnTasks(board, status)}
            canAdd={status === "backlog"}
            onAddTask={onAddTask}
            onOpenTask={guardedOpen}
          />
        ))}
      </div>
      <DragOverlay
        // dnd-kit's default drop timing. sideEffects runs at animation start;
        // the cleanup it returns runs when the animation finishes — that is
        // where the preview is cleared (cancel clears immediately).
        dropAnimation={{
          duration: 250,
          easing: "cubic-bezier(0.18, 0.67, 0.6, 1.22)",
          sideEffects: () => () => setActiveTask(null),
        }}
      >
        {activeTask && (
          <div className="rounded-xl border border-line bg-raised p-3 text-sm shadow-xl scale-[1.03]">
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
  onAddTask(): void;
  onOpenTask(taskId: number): void;
}

function BoardColumn({ status, label, tasks, canAdd, onAddTask, onOpenTask }: ColumnProps) {
  const { setNodeRef, isOver } = useDroppable({ id: `column:${status}` });

  return (
    <div className="flex min-h-0 min-w-0 flex-col rounded-xl bg-sunken p-2">
      <header className="flex items-center justify-between px-1 pb-2">
        <h2 className="text-sm font-semibold text-muted">{label}</h2>
        {canAdd && (
          <button
            type="button"
            aria-label={t("column.addTask")}
            onClick={onAddTask}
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
            <TaskCard key={task.id} task={task} onOpen={() => onOpenTask(task.id)} />
          ))}
        </div>
      </SortableContext>
    </div>
  );
}

interface CardProps {
  task: TaskDto;
  onOpen(): void;
}

// Presentational card body, shared by the sortable card and the drag preview.
function TaskCardSurface({ task }: { task: TaskDto }) {
  return (
    <>
      <div className="font-medium break-words text-ink">{task.title}</div>
      {task.description && <div className="mt-1 text-xs break-words text-muted">{task.description}</div>}
    </>
  );
}

function TaskCard({ task, onOpen }: CardProps) {
  const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
    id: task.id,
    data: { status: task.status },
  });

  return (
    <article
      ref={setNodeRef}
      style={{ transform: CSS.Transform.toString(transform), transition }}
      {...attributes}
      {...listeners}
      onClick={onOpen}
      className={cn(
        "cursor-grab touch-none rounded-xl border border-line bg-raised p-3 text-sm active:cursor-grabbing",
        isDragging && "opacity-40",
      )}
    >
      <TaskCardSurface task={task} />
    </article>
  );
}
