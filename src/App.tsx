import { useCallback, useEffect, useRef, useState } from "react";
import { api, SETTINGS_KEYS } from "./api";
import { Board } from "./components/Board";
import { ConfirmDialog, NameDialog } from "./components/Dialogs";
import { Rail } from "./components/Rail";
import { TaskDetail, type DetailState } from "./components/TaskDetail";
import { WeekStrip } from "./components/WeekStrip";
import { t } from "./i18n";
import type { BoardDto, ProjectDto, TaskDto, TaskStatus, WeekViewDto } from "./types";

type Theme = "light" | "dark";

interface NameDialogState {
  mode: "add" | "rename";
  projectId?: number;
  initialName?: string;
}

function allTasks(board: BoardDto): TaskDto[] {
  return [...board.backlog, ...board.todo, ...board.inProgress, ...board.done];
}

// Local mirror of the backend's move-with-renumbering, so an optimistically
// dropped card is already in its new slot when the DragOverlay animates there.
function applyBoardMove(
  board: BoardDto,
  taskId: number,
  targetStatus: TaskStatus,
  targetIndex: number,
): BoardDto {
  const keys = ["backlog", "todo", "inProgress", "done"] as const;
  const statusOf: Record<(typeof keys)[number], TaskStatus> = {
    backlog: "backlog",
    todo: "todo",
    inProgress: "in_progress",
    done: "done",
  };
  const cols: Record<(typeof keys)[number], TaskDto[]> = {
    backlog: [...board.backlog],
    todo: [...board.todo],
    inProgress: [...board.inProgress],
    done: [...board.done],
  };
  let moved: TaskDto | undefined;
  for (const key of keys) {
    const i = cols[key].findIndex((t) => t.id === taskId);
    if (i !== -1) moved = cols[key].splice(i, 1)[0];
  }
  if (!moved) return board;
  const targetKey = keys.find((k) => statusOf[k] === targetStatus) ?? "backlog";
  const target = cols[targetKey];
  target.splice(Math.max(0, Math.min(targetIndex, target.length)), 0, moved);
  const next: BoardDto = { backlog: [], todo: [], inProgress: [], done: [] };
  for (const key of keys) {
    next[key] = cols[key].map((t, i) =>
      t.position === i && t.status === statusOf[key] ? t : { ...t, position: i, status: statusOf[key] },
    );
  }
  return next;
}

export default function App() {
  const [projects, setProjects] = useState<ProjectDto[]>([]);
  const [activeProjectId, setActiveProjectId] = useState<number | null>(null);
  const [board, setBoard] = useState<BoardDto | null>(null);
  const [weekView, setWeekView] = useState<WeekViewDto | null>(null);
  const [weekCollapsed, setWeekCollapsed] = useState(false);
  const [theme, setTheme] = useState<Theme>("light");
  const themeExplicit = useRef(false);
  const [detail, setDetail] = useState<DetailState | null>(null);
  const [nameDialog, setNameDialog] = useState<NameDialogState | null>(null);
  const [confirmProjectId, setConfirmProjectId] = useState<number | null>(null);

  const selectProject = useCallback((id: number) => {
    setActiveProjectId(id);
    void api.setSetting(SETTINGS_KEYS.lastActiveProject, String(id));
  }, []);

  // Startup load: projects, persisted UI state and the week view.
  useEffect(() => {
    void (async () => {
      const [list, collapsed, lastActive, week] = await Promise.all([
        api.listProjects(),
        api.getSetting(SETTINGS_KEYS.weekCollapsed),
        api.getSetting(SETTINGS_KEYS.lastActiveProject),
        api.getWeekView(),
      ]);
      setProjects(list);
      setWeekCollapsed(collapsed === "1");
      setWeekView(week);
      const stored = list.find((p) => p.id === Number(lastActive));
      const initial = stored ?? list[0] ?? null;
      if (initial) setActiveProjectId(initial.id);
    })();
  }, []);

  // Theme: a stored choice wins; without one the app follows the OS preference
  // and keeps tracking it until the user makes an explicit switch.
  useEffect(() => {
    let cleanup: (() => void) | undefined;
    void (async () => {
      const stored = await api.getSetting(SETTINGS_KEYS.theme);
      if (stored === "light" || stored === "dark") {
        themeExplicit.current = true;
        setTheme(stored);
        return;
      }
      const mq = matchMedia("(prefers-color-scheme: dark)");
      setTheme(mq.matches ? "dark" : "light");
      const onChange = (e: MediaQueryListEvent) => {
        if (!themeExplicit.current) setTheme(e.matches ? "dark" : "light");
      };
      mq.addEventListener("change", onChange);
      cleanup = () => mq.removeEventListener("change", onChange);
    })();
    return () => cleanup?.();
  }, []);

  useEffect(() => {
    document.documentElement.classList.toggle("dark", theme === "dark");
  }, [theme]);

  useEffect(() => {
    if (activeProjectId === null) {
      setBoard(null);
      return;
    }
    let cancelled = false;
    void api.getBoard(activeProjectId).then((b) => {
      if (!cancelled) setBoard(b);
    });
    return () => {
      cancelled = true;
    };
  }, [activeProjectId]);

  const refreshWeek = useCallback(() => {
    void api.getWeekView().then(setWeekView);
  }, []);

  const refreshBoard = useCallback(() => {
    if (activeProjectId === null) return;
    void api.getBoard(activeProjectId).then(setBoard);
  }, [activeProjectId]);

  async function toggleTheme() {
    const next: Theme = theme === "dark" ? "light" : "dark";
    themeExplicit.current = true;
    setTheme(next);
    await api.setSetting(SETTINGS_KEYS.theme, next);
  }

  async function toggleCollapse() {
    const next = !weekCollapsed;
    setWeekCollapsed(next);
    await api.setSetting(SETTINGS_KEYS.weekCollapsed, next ? "1" : "0");
  }

  async function submitNameDialog(name: string) {
    if (!nameDialog) return;
    try {
      if (nameDialog.mode === "add") {
        const created = await api.addProject(name);
        // Idempotent append: React dev StrictMode re-invokes updater functions.
        setProjects((prev) => (prev.some((p) => p.id === created.id) ? prev : [...prev, created]));
        selectProject(created.id);
      } else if (nameDialog.projectId != null) {
        const renamed = await api.renameProject(nameDialog.projectId, name);
        setProjects((prev) => prev.map((p) => (p.id === renamed.id ? renamed : p)));
      }
    } catch (error) {
      console.error("project name rejected", error);
    }
  }

  async function confirmDeleteProject(id: number) {
    await api.deleteProject(id);
    const remaining = projects.filter((p) => p.id !== id);
    setProjects(remaining);
    if (activeProjectId === id) {
      const next = remaining[0] ?? null;
      setActiveProjectId(next ? next.id : null);
      void api.setSetting(SETTINGS_KEYS.lastActiveProject, next ? String(next.id) : "");
    }
    refreshWeek();
  }

  async function createTask(title: string, description: string): Promise<boolean> {
    if (activeProjectId === null) return false;
    try {
      // New work always enters through Backlog.
      await api.addTask(activeProjectId, "backlog", title, description);
      refreshBoard();
      refreshWeek();
      return true;
    } catch (error) {
      console.error("task creation rejected", error);
      return false;
    }
  }

  async function moveTask(taskId: number, targetStatus: TaskStatus, targetIndex: number) {
    // Optimistic reorder: the DragOverlay's drop animation needs the card to be
    // in its new slot in the same frame the drop happens, so the local board is
    // updated synchronously first and the API call lands in the background.
    // The refreshBoard() below replaces the optimistic state with server truth;
    // a rejected command is therefore rolled back by the same path.
    setBoard((prev) => (prev ? applyBoardMove(prev, taskId, targetStatus, targetIndex) : prev));
    try {
      await api.moveTask(taskId, targetStatus, targetIndex);
    } catch (error) {
      console.error("task move rejected", error);
    }
    refreshBoard();
    refreshWeek();
  }

  function openTaskFromBoard(taskId: number) {
    if (!board) return;
    const task = allTasks(board).find((x) => x.id === taskId);
    if (task) setDetail({ mode: "edit", task });
  }

  async function openTaskFromStrip(taskId: number, projectId: number) {
    const boardOfTask = await api.getBoard(projectId);
    const task = allTasks(boardOfTask).find((x) => x.id === taskId);
    if (task) setDetail({ mode: "edit", task });
  }

  // A successful save closes the card; a rejected one leaves it open.
  async function saveDetail(title: string, description: string): Promise<boolean> {
    if (!detail) return false;
    if (detail.mode === "create") {
      const ok = await createTask(title, description);
      if (ok) setDetail(null);
      return ok;
    }
    try {
      await api.updateTask(detail.task.id, title, description);
      refreshBoard();
      refreshWeek();
      setDetail(null);
      return true;
    } catch (error) {
      console.error("task save rejected", error);
      return false;
    }
  }

  function deleteDetailTask() {
    if (detail?.mode !== "edit") return;
    void api.deleteTask(detail.task.id);
    setDetail(null);
    refreshBoard();
    refreshWeek();
  }

  return (
    <div className="flex size-full overflow-hidden bg-surface text-ink">
      <Rail
        projects={projects}
        activeProjectId={activeProjectId}
        theme={theme}
        onSelectProject={selectProject}
        onAddProject={() => setNameDialog({ mode: "add" })}
        onRenameProject={(id) => {
          const project = projects.find((p) => p.id === id);
          if (project) setNameDialog({ mode: "rename", projectId: id, initialName: project.name });
        }}
        onDeleteProject={setConfirmProjectId}
        onToggleTheme={toggleTheme}
      />

      <main className="flex min-w-0 flex-1 flex-col">
        {weekView && (
          <WeekStrip
            view={weekView}
            collapsed={weekCollapsed}
            onToggleCollapse={toggleCollapse}
            onOpenTask={openTaskFromStrip}
          />
        )}
        {board ? (
          <Board
            board={board}
            onAddTask={() => setDetail({ mode: "create" })}
            onOpenTask={openTaskFromBoard}
            onMove={moveTask}
          />
        ) : (
          <EmptyState />
        )}
      </main>

      {nameDialog && (
        <NameDialog
          key={nameDialog.projectId ?? "add"}
          mode={nameDialog.mode}
          initialName={nameDialog.initialName}
          onClose={() => setNameDialog(null)}
          onSubmit={submitNameDialog}
        />
      )}
      {confirmProjectId !== null && (
        <ConfirmDialog
          titleKey="dialog.deleteProject.title"
          bodyKey="dialog.deleteProject.body"
          confirmKey="dialog.deleteProject.confirm"
          onClose={() => setConfirmProjectId(null)}
          onConfirm={() => void confirmDeleteProject(confirmProjectId)}
        />
      )}
      {detail && (
        <TaskDetail
          key={detail.mode === "edit" ? detail.task.id : "create"}
          detail={detail}
          onClose={() => setDetail(null)}
          onSave={saveDetail}
          onDelete={deleteDetailTask}
        />
      )}
    </div>
  );
}

// Placeholder board shown while no project exists; it offers no task controls.
function EmptyState() {
  return (
    <div className="relative min-h-0 flex-1 p-3">
      <div className="grid size-full grid-cols-4 gap-3">
        {[0, 1, 2, 3].map((i) => (
          <div key={i} className="rounded-xl border border-dashed border-line" />
        ))}
      </div>
      <div className="pointer-events-none absolute inset-0 grid place-content-center text-center">
        <h2 className="text-lg font-semibold">{t("empty.title")}</h2>
        <p className="mt-1 text-sm text-muted">{t("empty.hint")}</p>
      </div>
    </div>
  );
}
