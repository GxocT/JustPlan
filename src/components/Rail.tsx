import { useId, useRef } from "react";
import { t } from "../i18n";
import type { ProjectDto } from "../types";
import { cn } from "../utils";
import { GearIcon, MoonIcon, PlusIcon, SunIcon } from "./Icons";

// Literal classes so the Tailwind scanner keeps them in the build.
const CHIP_CLASSES = [
  "bg-chip-0",
  "bg-chip-1",
  "bg-chip-2",
  "bg-chip-3",
  "bg-chip-4",
  "bg-chip-5",
  "bg-chip-6",
  "bg-chip-7",
  "bg-chip-8",
  "bg-chip-9",
  "bg-chip-10",
  "bg-chip-11",
] as const;

interface RailProps {
  projects: ProjectDto[];
  activeProjectId: number | null;
  theme: "light" | "dark";
  onSelectProject(id: number): void;
  onAddProject(): void;
  onRenameProject(id: number): void;
  onDeleteProject(id: number): void;
  onToggleTheme(): void;
}

export function Rail({
  projects,
  activeProjectId,
  theme,
  onSelectProject,
  onAddProject,
  onRenameProject,
  onDeleteProject,
  onToggleTheme,
}: RailProps) {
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

      <ul className="chip-list flex w-full flex-1 flex-col items-center gap-2 overflow-y-auto">
        {projects.map((project) => (
          <ProjectChip
            key={project.id}
            project={project}
            active={project.id === activeProjectId}
            onSelect={() => onSelectProject(project.id)}
            onRename={() => onRenameProject(project.id)}
            onDelete={() => onDeleteProject(project.id)}
          />
        ))}
      </ul>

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
          className="grid size-10 place-items-center rounded-xl border border-line bg-raised text-ink"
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
  onSelect(): void;
  onRename(): void;
  onDelete(): void;
}

function ProjectChip({ project, active, onSelect, onRename, onDelete }: ChipProps) {
  const menuId = useId();
  const anchorRef = useRef<HTMLSpanElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);
  const renameRef = useRef<HTMLButtonElement>(null);

  function openMenu(e: React.MouseEvent) {
    const anchor = anchorRef.current!;
    const popover = popoverRef.current!;
    anchor.style.left = `${e.clientX}px`;
    anchor.style.top = `${e.clientY}px`;
    if (popover.matches(":popover-open")) popover.hidePopover();
    popover.showPopover({ source: anchor });
    renameRef.current?.focus();
  }

  function closeMenu() {
    popoverRef.current?.hidePopover();
  }

  return (
    <li className="relative">
      <span className="chip-anchor" ref={anchorRef} />
      <button
        type="button"
        title={project.name}
        onClick={onSelect}
        onContextMenu={(e) => {
          e.preventDefault();
          openMenu(e);
        }}
        className={cn(
          "grid size-11 cursor-pointer place-items-center rounded-full text-sm font-semibold text-ink",
          CHIP_CLASSES[project.colorIndex % CHIP_CLASSES.length],
          // Inset indicator: the active marker must stay inside the 44px chip
          // box so it can never cross the rail edge or clip in the scroll list.
          active && "ring-2 ring-inset ring-accent",
        )}
      >
        {project.label}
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
            ref={renameRef}
            type="button"
            role="menuitem"
            className="block w-full rounded-lg px-3 py-1.5 text-left text-sm text-ink hover:bg-sunken"
            onClick={() => {
              closeMenu();
              onRename();
            }}
          >
            {t("chip.menu.rename")}
          </button>
          <button
            type="button"
            role="menuitem"
            className="block w-full rounded-lg px-3 py-1.5 text-left text-sm text-danger hover:bg-sunken"
            onClick={() => {
              closeMenu();
              onDelete();
            }}
          >
            {t("chip.menu.delete")}
          </button>
        </div>
      </div>
    </li>
  );
}
