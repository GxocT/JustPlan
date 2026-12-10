import { useMemo } from "react";
import { useI18n } from "../i18n";
import { chipClass } from "../palette";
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

// Explicit descending z-index per stack position (max five circles): the
// leftmost, highest-count circle must stay fully visible even though later
// DOM nodes paint above it by default.
const STACK_Z_INDEX = ["z-[5]", "z-[4]", "z-[3]", "z-[2]", "z-[1]"];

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
  // Collapsed-summary aggregation, per day: every week-view task is a To-Do
  // task, so the day's task count is its total and the per-project counts
  // drive the circle stack. Sort is count-descending with ties in rail order
  // (the project index), capped at five — card moves re-sort it
  // deterministically. The backend attaches all To-Do tasks to today for
  // now, so only the first day has content until tasks carry dates.
  const daySummaries = useMemo(
    () =>
      view.days.map((day) => {
        const counts = new Map<number, number>();
        for (const task of day.tasks) {
          counts.set(task.projectId, (counts.get(task.projectId) ?? 0) + 1);
        }
        const stack = projects
          .map((project, index) => ({
            project,
            index,
            count: counts.get(project.id) ?? 0,
          }))
          .filter((entry) => entry.count > 0)
          .sort((a, b) => b.count - a.count || a.index - b.index)
          .slice(0, 5);
        return { total: day.tasks.length, stack };
      }),
    [view.days, projects],
  );
  return (
    <section className="flex items-start gap-2 px-3 pt-3">
      <div className="grid min-w-0 flex-1 grid-cols-7 gap-2">
        {view.days.map((day, dayIndex) => {
          const date = new Date(`${day.date}T00:00:00`);
          const isWeekend = date.getDay() === 0 || date.getDay() === 6;
          const summary = daySummaries[dayIndex];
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
              {/* Collapsed summary: the day's project-dot stack on the left
                  (the project icon when set, otherwise its palette color),
                  the day's counter on the right of the same row — a small
                  badge (rounded rectangle, no border) with a sunken
                  darker-than-card background so the number stands out
                  quietly. An empty day keeps the area with no content, so
                  every card stays the same height. */}
              {collapsed ? (
                <div className="flex min-h-10 items-center justify-between pl-2 pr-1">
                  {summary.stack.length > 0 && (
                    <div className="flex" aria-hidden="true">
                      {summary.stack.map(({ project }, index) => (
                        <span
                          key={project.id}
                          className={cn(
                            "grid size-5 shrink-0 place-items-center overflow-hidden rounded-full border border-muted",
                            !project.iconImage && chipClass(project.colorIndex),
                            index > 0 && "-ml-1.5",
                            STACK_Z_INDEX[index],
                          )}
                        >
                          {/* Image wins over the palette fill, matching the
                              ProjectAvatar rule; the dot carries no label. */}
                          {project.iconImage && (
                            <img
                              src={project.iconImage}
                              alt=""
                              className="size-full object-cover"
                            />
                          )}
                        </span>
                      ))}
                    </div>
                  )}
                  {summary.total > 0 && (
                    <span
                      aria-label={t("week.summary.toDoCount", String(summary.total))}
                      className="rounded-[5px] bg-[#1a1d23] px-1.5 py-px text-xs font-semibold tabular-nums text-[#b4bac5]"
                    >
                      {summary.total}
                    </span>
                  )}
                </div>
              ) : (
                <div className="h-48 overflow-y-auto px-2 pt-1">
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
                        <span className="truncate -translate-y-px">{task.title}</span>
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
