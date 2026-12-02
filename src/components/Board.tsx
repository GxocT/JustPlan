import { useState, useRef } from "react";
import {
  DndContext,
  PointerSensor,
  useDroppable,
  useSensor,
  useSensors,
  pointerWithin,
  type CollisionDetection,
  type DragEndEvent,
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
  onQuickAdd(status: TaskStatus, title: string): void;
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

export function Board({ board, onQuickAdd, onOpenTask, onMove }: BoardProps) {
  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
  );
  // A finished drag must not also register as a card click that opens the detail.
  const suppressClick = useRef(false);
  // The dragged card's own rect collides with itself in multi-container mode,
  // so remember the last real target seen during the drag.
  const lastOverRef = useRef<string | number | null>(null);

  function guardedOpen(taskId: number) {
    if (suppressClick.current) {
      suppressClick.current = false;
      return;
    }
    onOpenTask(taskId);
  }

  function handleDragEnd(e: DragEndEvent) {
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
      onDragStart={() => {
        suppressClick.current = true;
      }}
      onDragOver={(e) => {
        if (e.over && e.over.id !== e.active.id) lastOverRef.current = e.over.id;
      }}
      onDragEnd={handleDragEnd}
      onDragCancel={() => {
        suppressClick.current = false;
      }}    >
      <div className="grid min-h-0 flex-1 grid-cols-4 gap-3 p-3">
        {COLUMNS.map(({ status, labelKey }) => (
          <BoardColumn
            key={status}
            status={status}
            label={t(labelKey)}
            tasks={columnTasks(board, status)}
            onQuickAdd={(title) => onQuickAdd(status, title)}
            onOpenTask={guardedOpen}
          />
        ))}
      </div>
    </DndContext>
  );
}

interface ColumnProps {
  status: TaskStatus;
  label: string;
  tasks: TaskDto[];
  onQuickAdd(title: string): void;
  onOpenTask(taskId: number): void;
}

function BoardColumn({ status, label, tasks, onQuickAdd, onOpenTask }: ColumnProps) {
  const [adding, setAdding] = useState(false);
  const [title, setTitle] = useState("");
  const { setNodeRef, isOver } = useDroppable({ id: `column:${status}` });

  function submit(e: React.FormEvent) {
    e.preventDefault();
    const trimmed = title.trim();
    if (trimmed === "") return; // an empty title creates nothing
    onQuickAdd(trimmed);
    setTitle("");
  }

  return (
    <div className="flex min-h-0 min-w-0 flex-col rounded-xl bg-sunken p-2">
      <header className="flex items-center justify-between px-1 pb-2">
        <h2 className="text-sm font-semibold text-muted">{label}</h2>
        <button
          type="button"
          aria-label={t("column.addTask")}
          onClick={() => setAdding(true)}
          className="grid size-7 place-items-center rounded-lg text-muted hover:bg-raised hover:text-ink"
        >
          <PlusIcon className="size-3.5" />
        </button>
      </header>
      {adding && (
        <form onSubmit={submit} className="mb-2">
          <input
            autoFocus
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            onKeyDown={(e) => e.key === "Escape" && setAdding(false)}
            onBlur={() => setAdding(false)}
            placeholder={t("column.quickAdd.placeholder")}
            className="w-full rounded-lg border border-line bg-input px-2 py-1.5 text-sm text-ink"
          />
        </form>
      )}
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
        isDragging && "opacity-60",
      )}
    >
      <div className="font-medium break-words text-ink">{task.title}</div>
      {task.description && <div className="mt-1 text-xs break-words text-muted">{task.description}</div>}
    </article>
  );
}
