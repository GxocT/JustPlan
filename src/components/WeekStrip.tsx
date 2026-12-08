import { useMemo } from "react";
import { useI18n } from "../i18n";
import type { ProjectDto, WeekViewDto } from "../types";
import { cn } from "../utils";
import { ChevronIcon } from "./Icons";
import { ProjectAvatar } from "./ProjectAvatar";

interface WeekStripProps {
  view: WeekViewDto;
  projects: ProjectDto[];
  collapsed: boolean;
  onToggleCollapse(): void;
  onOpenTask(taskId: number, projectId: number): void;
}

export function WeekStrip({ view, projects, collapsed, onToggleCollapse, onOpenTask }: WeekStripProps) {
  const { t, localeTag } = useI18n();
  // Rebuilt from the active locale so headers change with the language.
  const headerFormat = useMemo(
    () =>
      new Intl.DateTimeFormat(localeTag, {
        weekday: "short",
        day: "numeric",
        month: "short",
      }),
    [localeTag],
  );
  // Client-side join: entry icons resolve against the already-loaded projects
  // list, so no backend/DTO change is needed.
  const projectById = useMemo(
    () => new Map(projects.map((p) => [p.id, p])),
    [projects],
  );
  return (
    <section className="flex items-start gap-2 px-3 pt-3">
      <div className="grid min-w-0 flex-1 grid-cols-7 gap-2">
        {view.days.map((day) => {
          const date = new Date(`${day.date}T00:00:00`);
          const isWeekend = date.getDay() === 0 || date.getDay() === 6;
          return (
            <div
              key={day.date}
              className={cn(
                "overflow-hidden rounded-xl border border-line bg-raised",
                isWeekend && "border-danger/50",
              )}
            >
              {/* Date header band: 1px divider matching the day's own border
                  tone; the date text uses the brightened theme tokens. */}
              <div
                className={cn(
                  "border-b bg-sunken px-2 py-1 text-xs font-semibold",
                  isWeekend ? "border-danger/50 text-date-weekend" : "border-line text-date-weekday",
                )}
              >
                {headerFormat.format(date)}
              </div>
              {!collapsed && (
                <div className="h-24 overflow-y-auto px-2 pt-1">
                  {day.tasks.map((task) => {
                    const project = projectById.get(task.projectId);
                    return (
                      <button
                        key={task.id}
                        type="button"
                        onClick={() => onOpenTask(task.id, task.projectId)}
                        className={cn(
                          "flex w-full items-center gap-1.5 rounded px-1 py-0.5 text-left text-sm hover:bg-sunken",
                          isWeekend ? "text-danger" : "text-ink",
                        )}
                      >
                        {/* Decorative project marker; the task name stays the
                            accessible label. Sized to the task text height;
                            the `!` modifiers win over the avatar's base
                            size/text classes because cn() does not merge. */}
                        {project && (
                          <ProjectAvatar
                            project={project}
                            className="size-5! text-[10px]!"
                          />
                        )}
                        <span className="truncate">{task.title}</span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          );
        })}
      </div>
      <button
        type="button"
        aria-label={t(collapsed ? "week.expand" : "week.collapse")}
        onClick={onToggleCollapse}
        className="grid size-9 shrink-0 place-items-center rounded-lg border border-line bg-raised text-ink hover:bg-sunken"
      >
        <ChevronIcon className="size-4" direction={collapsed ? "down" : "up"} />
      </button>
    </section>
  );
}
