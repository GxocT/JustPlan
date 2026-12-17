import {
  DndContext,
  PointerSensor,
  useSensor,
  useSensors,
  type DragEndEvent,
} from "@dnd-kit/core";
import { SortableContext, useSortable, verticalListSortingStrategy } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import { useId, useRef } from "react";
import { useT } from "../i18n";
import type { ProjectDto } from "../types";
import { cn } from "../utils";
import { GearIcon, MoonIcon, PlusIcon, SunIcon } from "./Icons";
import { ProjectAvatar } from "./ProjectAvatar";

interface RailProps {
  projects: ProjectDto[];
  activeProjectId: number | null;
  attentionCounts: Record<number, number>;
  theme: "light" | "dark";
  settingsActive: boolean;
  onSelectProject(id: number): void;
  onAddProject(): void;
  onOpenProjectSettings(id: number): void;
  onOpenSettings(): void;
  onToggleTheme(): void;
  onMoveProject(id: number, targetIndex: number): void;
}

export function Rail({
  projects,
  activeProjectId,
  attentionCounts,
  theme,
  settingsActive,
  onSelectProject,
  onAddProject,
  onOpenProjectSettings,
  onOpenSettings,
  onToggleTheme,
  onMoveProject,
}: RailProps) {
  const t = useT();
  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
  );
  // A finished drag must not also register as a chip click that selects the
  // project — the drag already moved it. The PointerSensor activates on the
  // primary button only, so a right-click always reaches the context menu.
  const suppressClick = useRef(false);

  function handleDragStart() {
    suppressClick.current = true;
  }

  function handleDragEnd(e: DragEndEvent) {
    // A drag that ends under the pointer may still produce one click on the
    // chip; let that click pass through the guard, then restore normal clicks.
    setTimeout(() => {
      suppressClick.current = false;
    }, 0);
    const { active, over } = e;
    if (!over || over.id === active.id) return;
    const activeId = Number(active.id);
    const overId = Number(over.id);
    const activeIndex = projects.findIndex((p) => p.id === activeId);
    const overIndex = projects.findIndex((p) => p.id === overId);
    if (activeIndex === -1 || overIndex === -1) return;
    // Drop below the active chip → the index in the full list; otherwise the
    // index excluding self — the board's handleDragEnd arithmetic.
    const targetIndex =
      activeIndex < overIndex
        ? overIndex
        : projects.filter((p) => p.id !== activeId).findIndex((p) => p.id === overId);
    if (targetIndex === activeIndex) return;
    onMoveProject(activeId, targetIndex);
  }

  return (
    <aside className="flex w-16 shrink-0 flex-col items-center gap-3 border-r border-line bg-surface py-3">
      <button
        type="button"
        aria-label={t("rail.addProject")}
        onClick={onAddProject}
        className="grid size-10 place-items-center rounded-xl border border-line bg-raised text-ink hover:bg-sunken"
      >
        <PlusIcon className="size-4" />
      </button>

      <DndContext
        sensors={sensors}
        onDragStart={handleDragStart}
        onDragEnd={handleDragEnd}
        onDragCancel={() => {
          suppressClick.current = false;
        }}
      >
        <ul className="chip-list flex w-full flex-1 flex-col items-center gap-2 overflow-y-auto">
          <SortableContext
            items={projects.map((project) => project.id)}
            strategy={verticalListSortingStrategy}
          >
            {projects.map((project) => (
              <ProjectChip
                key={project.id}
                project={project}
                active={project.id === activeProjectId}
                attentionCount={attentionCounts[project.id] ?? 0}
                onSelect={() => {
                  // The click a finished drag leaves behind is consumed here;
                  // a plain click still selects the project.
                  if (suppressClick.current) {
                    suppressClick.current = false;
                    return;
                  }
                  onSelectProject(project.id);
                }}
                onOpenSettings={() => onOpenProjectSettings(project.id)}
              />
            ))}
          </SortableContext>
        </ul>
      </DndContext>

      <div className="flex flex-col items-center gap-2">
        <button
          type="button"
          aria-label={t("rail.themeToggle")}
          onClick={onToggleTheme}
          className="grid size-10 place-items-center rounded-xl border border-line bg-raised text-ink hover:bg-sunken"
        >
          {theme === "dark" ? <MoonIcon className="size-5" /> : <SunIcon className="size-5" />}
        </button>
        <button
          type="button"
          aria-label={t("rail.settings")}
          aria-pressed={settingsActive}
          onClick={onOpenSettings}
          // No pressed ring: the active project chip is the rail's only accent
          // indicator; the settings screen is self-evident while open.
          className="grid size-10 place-items-center rounded-xl border border-line bg-raised text-ink hover:bg-sunken"
        >
          <GearIcon className="size-5" />
        </button>
      </div>
    </aside>
  );
}

interface ChipProps {
  project: ProjectDto;
  active: boolean;
  attentionCount: number;
  onSelect(): void;
  onOpenSettings(): void;
}

function ProjectChip({ project, active, attentionCount, onSelect, onOpenSettings }: ChipProps) {
  const t = useT();
  const chipLabel =
    attentionCount > 0
      ? t("rail.chipAttention", project.name, String(attentionCount))
      : project.name;
  const menuId = useId();
  const anchorRef = useRef<HTMLSpanElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);
  const settingsRef = useRef<HTMLButtonElement>(null);
  const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
    id: project.id,
  });

  function openMenu(e: React.MouseEvent) {
    const anchor = anchorRef.current!;
    const popover = popoverRef.current!;
    anchor.style.left = `${e.clientX}px`;
    anchor.style.top = `${e.clientY}px`;
    if (popover.matches(":popover-open")) popover.hidePopover();
    popover.showPopover({ source: anchor });
    settingsRef.current?.focus();
  }

  function closeMenu() {
    popoverRef.current?.hidePopover();
  }

  return (
    <li
      ref={setNodeRef}
      style={{ transform: CSS.Transform.toString(transform), transition }}
      className="relative"
    >
      <span className="chip-anchor" ref={anchorRef} />
      <button
        type="button"
        title={project.name}
        aria-label={chipLabel}
        {...attributes}
        {...listeners}
        onClick={onSelect}
        onContextMenu={(e) => {
          e.preventDefault();
          openMenu(e);
        }}
        className={cn(
          // The whole chip is the drag source, like the board's card: grab
          // cursors, and no touch scrolling trapped over the 44px chip.
          "relative cursor-grab touch-none rounded-full active:cursor-grabbing",
          isDragging && "opacity-40",
        )}
      >
        <ProjectAvatar
          project={project}
          className={cn(
            // An outline, not a ring: it paints above the chip's own content, so
            // an image filling the circle cannot cover it. The negative offset
            // keeps the stroke inside the 44px chip box, where it can never cross
            // the rail edge or clip in the scroll list.
            active && "outline-2 -outline-offset-2 outline-accent",
          )}
        />
        {attentionCount > 0 && (
          <span
            aria-hidden="true"
            className="pointer-events-none absolute top-0 right-0 z-10 grid h-[18px] min-w-[18px] place-items-center rounded-full bg-attention px-1 text-[10px] font-semibold leading-none text-white tabular-nums"
          >
            {attentionCount}
          </span>
        )}
      </button>
      <div
        // The popover attribute is native in recent Chromium/React 19.
        popover="auto"
        id={menuId}
        ref={popoverRef}
        className="chip-menu rounded-xl border border-line bg-raised p-1 shadow-lg"
      >
        <div
          {...({ focusgroup: "menu nomemory" } as object)}
          role="menu"
          aria-label={t("chip.menu.label", project.name)}
        >
          <button
            ref={settingsRef}
            type="button"
            role="menuitem"
            className="block w-full rounded-lg px-3 py-1.5 text-left text-sm text-ink hover:bg-sunken"
            onClick={() => {
              closeMenu();
              onOpenSettings();
            }}
          >
            {t("chip.menu.settings")}
          </button>
        </div>
      </div>
    </li>
  );
}
