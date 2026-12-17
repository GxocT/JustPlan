import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  api,
  onAgentAttention,
  onAgentEvent,
  onMcpChanged,
  onServerState,
  SETTINGS_KEYS,
} from "./api";
import { playAttentionChime } from "./chime";
import { AgentApprovalDialog } from "./components/AgentApprovalDialog";
import { Board } from "./components/Board";
import { NameDialog } from "./components/Dialogs";
import { ProjectSettingsDialog } from "./components/ProjectSettingsDialog";
import { Rail } from "./components/Rail";
import { SettingsScreen } from "./components/SettingsScreen";
import { TaskCreate } from "./components/TaskCreate";
import { TaskView } from "./components/TaskView";
import { setLanguage, useI18n, useT, type Language } from "./i18n";
import type {
  AgentAttentionEventPayload,
  AgentConnectionDto,
  AgentEventPayload,
  AgentIntegrationDto,
  AgentStatusDto,
  BoardDto,
  DatabaseInfoDto,
  DetailState,
  ProjectDto,
  ServerStatusDto,
  TaskDto,
} from "./types";

type Theme = "light" | "dark";
type View = "board" | "settings";

function allTasks(board: BoardDto): TaskDto[] {
  return board.columns.flatMap((column) => column.tasks);
}

// The backend sends per-project counts keyed by project id as a JSON object;
// the UI keeps them keyed by number.
function attentionCountsFrom(counts: Record<string, number>): Record<number, number> {
  const next: Record<number, number> = {};
  for (const [key, value] of Object.entries(counts)) {
    const projectId = Number(key);
    if (Number.isInteger(projectId) && value > 0) next[projectId] = value;
  }
  return next;
}

// Local mirror of the backend's move-with-renumbering, so an optimistically
// dropped card is already in its new slot when the DragOverlay animates there.
function applyBoardMove(
  board: BoardDto,
  taskId: number,
  targetStatus: string,
  targetIndex: number,
): BoardDto {
  const columns = board.columns.map((column) => ({
    ...column,
    tasks: [...column.tasks],
  }));
  // An unknown target status is a no-op: the card stays where it is, and the
  // server would reject the move anyway.
  const target = columns.find((column) => column.status === targetStatus);
  if (!target) return board;
  let moved: TaskDto | undefined;
  for (const column of columns) {
    const i = column.tasks.findIndex((t) => t.id === taskId);
    if (i !== -1) moved = column.tasks.splice(i, 1)[0];
  }
  if (!moved) return board;
  target.tasks.splice(Math.max(0, Math.min(targetIndex, target.tasks.length)), 0, moved);
  return {
    columns: columns.map((column) => ({
      ...column,
      tasks: column.tasks.map((t, i) =>
        t.position === i && t.status === column.status
          ? t
          : { ...t, position: i, status: column.status },
      ),
    })),
  };
}

export default function App() {
  const { t, language } = useI18n();
  const [ready, setReady] = useState(false);
  const [projects, setProjects] = useState<ProjectDto[]>([]);
  const [activeProjectId, setActiveProjectId] = useState<number | null>(null);
  const [board, setBoard] = useState<BoardDto | null>(null);
  const [theme, setTheme] = useState<Theme>("light");
  const themeExplicit = useRef(false);
  const [detail, setDetail] = useState<DetailState | null>(null);
  const [scrollToTaskId, setScrollToTaskId] = useState<number | null>(null);
  const [nameDialogOpen, setNameDialogOpen] = useState(false);
  const [settingsProjectId, setSettingsProjectId] = useState<number | null>(null);
  const [view, setView] = useState<View>("board");
  const [dbInfo, setDbInfo] = useState<DatabaseInfoDto | null>(null);
  const [dataEpoch, setDataEpoch] = useState(0);
  // The server connection snapshot: the server-unavailable state renders
  // from it. The backend pushes every change through the `server:state`
  // event; the initial snapshot is read once on mount.
  const [serverStatus, setServerStatus] = useState<ServerStatusDto | null>(null);
  // The startup load failed because the server was away: the reconnect
  // re-runs the full load, because the stored language and theme never
  // reached the UI the first time.
  const startupLoadFailed = useRef(false);
  // The resolved agent state of every mapped task, keyed by task id: the
  // board-load fetch is the baseline, the `agent-event` stream keeps it live.
  const [agentStatuses, setAgentStatuses] = useState<Record<number, AgentStatusDto>>({});
  // Transient dispatch/interrupt failures of the current attempt; a service
  // answer for the task replaces them.
  const [agentErrors, setAgentErrors] = useState<Record<number, string>>({});
  // Permission requests the user dismissed without answering, by request id;
  // they stay closed until the request set changes.
  const [dismissedApprovals, setDismissedApprovals] = useState<Set<string>>(new Set());
  // The tasks with a dispatch request in flight; a second activation is
  // ignored until the first settles, mirroring the backend's single-flight.
  const dispatchInFlight = useRef(new Set<number>());
  // The agent integration preference pair and the most recent connection
  // test result; `testing` is the busy state of the one-shot test. The
  // preference belongs to the active database and reloads with it; the
  // connection result reflects the provider service, not the database.
  const [integration, setIntegration] = useState<AgentIntegrationDto>({
    enabled: false,
    provider: "opencode",
  });
  const [connection, setConnection] = useState<AgentConnectionDto | null>(null);
  const [testing, setTesting] = useState(false);
  const testInFlight = useRef(false);
  // Runtime-only unseen attention counts per project. The taskbar total is
  // their sum; the backend owns the clearing rules.
  const [attentionCounts, setAttentionCounts] = useState<Record<number, number>>({});
  const attentionTotal = useMemo(
    () => Object.values(attentionCounts).reduce((sum, count) => sum + count, 0),
    [attentionCounts],
  );
  // Guards the mount-time snapshot read against an event that arrived first.
  const attentionEventSeq = useRef(0);

  const selectProject = useCallback((id: number) => {
    setActiveProjectId(id);
    setView("board");
    void api.setSetting(SETTINGS_KEYS.lastActiveProject, String(id));
  }, []);

  // The one-shot connection test: a second activation while a test runs is
  // ignored, mirroring the backend's single-flight. The result is the most
  // recent one the settings indicator reflects.
  const runAgentTest = useCallback(() => {
    if (testInFlight.current) return;
    testInFlight.current = true;
    setTesting(true);
    void api
      .agentTestConnection()
      .then((result) => setConnection(result))
      .catch((error: unknown) => {
        // The test command itself rejected (an unimplemented provider): the
        // stale result clears and the indicator stays neutral.
        console.error("agent connection test rejected", error);
        setConnection(null);
      })
      .finally(() => {
        testInFlight.current = false;
        setTesting(false);
      });
  }, []);

  // The integration switch: persists immediately, and turning it on runs the
  // test once so the indicator reflects reality without an extra activation.
  // Turning it off sends no interrupt — sessions already running on the
  // provider keep running untracked — and clears the connection claim.
  const changeIntegrationEnabled = useCallback(
    (enabled: boolean) => {
      // Off clears local attention immediately; the backend resets its
      // tracker and emits a silent snapshot alongside the pipeline stop.
      if (!enabled) setAttentionCounts({});
      void api
        .agentSetIntegrationEnabled(enabled)
        .then((next) => {
          setIntegration(next);
          if (enabled) {
            runAgentTest();
          } else {
            setConnection(null);
          }
        })
        .catch((error: unknown) => {
          console.error("integration toggle rejected", error);
        });
    },
    [runAgentTest],
  );

  // The provider selector persists immediately, like every other setting.
  const changeProvider = useCallback((provider: string) => {
    void api
      .agentSetProvider(provider)
      .then((next) => {
        setIntegration(next);
        // The last result belonged to the previous provider: clearing it
        // drops the indicator to the no-result state. No auto-retest — the
        // spec ties the automatic test to enabling and startup only, and
        // Connect remains available.
        setConnection(null);
      })
      .catch((error: unknown) => {
        console.error("provider change rejected", error);
      });
  }, []);

  // Startup load: the stored language, projects and persisted UI state.
  // Rendering waits behind `ready` so Russian never flashes English.
  // A server outage fails the load as a whole — the shell still renders, the
  // server-unavailable state reports the outage, and the reconnect re-runs
  // the full load (the stored settings never reached the UI).
  useEffect(() => {
    void (async () => {
      try {
        const [
          list,
          lastActive,
          storedLanguage,
          info,
          integrationStored,
        ] = await Promise.all([
          api.listProjects(),
          api.getSetting(SETTINGS_KEYS.lastActiveProject),
          api.getSetting(SETTINGS_KEYS.language),
          api.getDatabaseInfo(),
          api.agentIntegrationStatus(),
        ]);
        if (storedLanguage === "en" || storedLanguage === "ru") {
          setLanguage(storedLanguage);
        }
        setProjects(list);
        setDbInfo(info);
        setIntegration(integrationStored);
        // Starting with the integration on runs the connection test once, so
        // the indicator reflects reality without an extra activation.
        if (integrationStored.enabled) {
          runAgentTest();
        }
        const stored = list.find((p) => p.id === Number(lastActive));
        const initial = stored ?? list[0] ?? null;
        if (initial) setActiveProjectId(initial.id);
        setReady(true);
      } catch (error) {
        // The server was away at startup: the load is atomic, so the
        // defaults stay and the reconnect re-runs it from scratch.
        console.error("startup load failed", error);
        startupLoadFailed.current = true;
        setReady(true);
      }
    })();
  }, [runAgentTest]);

  useEffect(() => {
    document.documentElement.lang = language;
  }, [language]);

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
  }, [activeProjectId, dataEpoch]);

  // The agent statuses ride along with the project selection: the board load
  // is the resync point after a restart or a database switch — the stream is
  // live-only, and the startup push may have landed before the listener —
  // and the event stream keeps the record live afterwards. Off sends no
  // request at all: the backend would refuse it, and the record clears —
  // sessions already running keep running untracked.
  const loadAgentStatuses = useCallback((enabled: boolean) => {
    if (!enabled) {
      setAgentStatuses({});
      return;
    }
    void api.agentStatuses().then(
      (statuses) => {
        setAgentStatuses(Object.fromEntries(statuses.map((s) => [s.taskId, s])));
      },
      (error: unknown) => {
        // No registration or the service is away: nothing resolves. The
        // pipeline's next reconnect resyncs the record.
        console.error("agent statuses unavailable", error);
        setAgentStatuses({});
      },
    );
  }, []);

  const refreshAgentStatuses = useCallback(() => {
    loadAgentStatuses(integration.enabled);
  }, [integration.enabled, loadAgentStatuses]);

  useEffect(() => {
    if (activeProjectId === null) return;
    refreshAgentStatuses();
  }, [activeProjectId, refreshAgentStatuses]);

  // The event stream: status pushes replace the row and clear its transient
  // error; execution frames move the derived state directly; permission
  // frames refetch, because the event data may not carry the full request
  // and the service is the source of truth.
  const handleAgentEvent = useCallback(
    (payload: AgentEventPayload) => {
      // Off stops tracking: while the switch is off no event or status is
      // reflected, even if a provider-side session is still emitting. The
      // backend consumer gate is authoritative; this covers frames already
      // queued in the channel when the toggle landed.
      if (!integration.enabled) return;
      if (payload.kind === "status") {
        const status = payload.status;
        setAgentStatuses((prev) => ({ ...prev, [status.taskId]: status }));
        setAgentErrors((prev) => {
          if (!(status.taskId in prev)) return prev;
          const next = { ...prev };
          delete next[status.taskId];
          return next;
        });
        return;
      }
      const { taskId, event, data } = payload;
      if (event === "permission.asked" || event === "permission.replied") {
        refreshAgentStatuses();
        return;
      }
      if (
        event === "session.execution.started" ||
        event === "session.execution.succeeded" ||
        event === "session.execution.failed" ||
        event === "session.execution.interrupted"
      ) {
        const outcome =
          event === "session.execution.started"
            ? null
            : event.slice("session.execution.".length);
        setAgentStatuses((prev) => {
          const existing = prev[taskId];
          const sessionId =
            existing?.sessionId ??
            (typeof data.sessionID === "string" ? data.sessionID : "");
          return {
            ...prev,
            [taskId]: {
              taskId,
              sessionId,
              outcome,
              permissions: existing?.permissions ?? [],
              // The pending ask is database state: the frame keeps the last
              // resolved value, the next resync refreshes it.
              pendingQuestion: existing?.pendingQuestion ?? false,
              error: null,
            },
          };
        });
        setAgentErrors((prev) => {
          if (!(taskId in prev)) return prev;
          const next = { ...prev };
          delete next[taskId];
          return next;
        });
      }
      // session.text.* and anything else: the card has no display for them.
    },
    [integration.enabled, refreshAgentStatuses],
  );

  useEffect(() => onAgentEvent(handleAgentEvent), [handleAgentEvent]);

  // The runtime attention stream: every event replaces the per-project map;
  // a qualifying transition plays the built-in chime even when no count
  // changed (the focused active board is seen immediately). While the
  // integration is off events are ignored and local counts stay cleared.
  const handleAgentAttention = useCallback(
    (payload: AgentAttentionEventPayload) => {
      attentionEventSeq.current += 1;
      if (!integration.enabled) return;
      setAttentionCounts(attentionCountsFrom(payload.counts));
      if (payload.chime) playAttentionChime();
    },
    [integration.enabled],
  );

  useEffect(() => onAgentAttention(handleAgentAttention), [handleAgentAttention]);

  // Subscribe first, then read the initial runtime snapshot; an event that
  // arrived before the read resolves makes the stale snapshot a no-op.
  useEffect(() => {
    const seq = attentionEventSeq.current;
    void api
      .agentAttentionState()
      .then((snapshot) => {
        if (attentionEventSeq.current !== seq) return;
        setAttentionCounts(attentionCountsFrom(snapshot.counts));
      })
      .catch((error: unknown) => {
        console.error("agent attention state unavailable", error);
      });
  }, []);

  // Every active-project or view change reports to the backend, which owns
  // the focus-aware clearing decision.
  useEffect(() => {
    void api
      .agentAttentionSetView(activeProjectId, view === "board")
      .catch((error: unknown) => {
        console.error("agent attention view update failed", error);
      });
  }, [activeProjectId, view]);

  // The taskbar overlay gets the summed total and its localized accessible
  // description whenever the total or the UI language changes.
  useEffect(() => {
    const description =
      attentionTotal > 0 ? t("taskbar.attentionBadge", String(attentionTotal)) : "";
    void api
      .agentAttentionSetTaskbarBadge(attentionTotal, description)
      .catch((error: unknown) => {
        console.error("taskbar badge update failed", error);
      });
  }, [attentionTotal, language, t]);

  // The card's dispatch button: render the dispatch template (Board owns the
  // template and the project name) and send it; a second activation while
  // the request is in flight is ignored.
  const dispatchTask = useCallback(async (taskId: number, promptText: string) => {
    if (dispatchInFlight.current.has(taskId)) return;
    dispatchInFlight.current.add(taskId);
    try {
      await api.agentDispatch(taskId, promptText);
      // The started event and the status push follow; a stale error goes.
      setAgentErrors((prev) => {
        if (!(taskId in prev)) return prev;
        const next = { ...prev };
        delete next[taskId];
        return next;
      });
      // A successful dispatch closes any abandoned question: refresh the
      // card's status right away instead of waiting for the next event.
      refreshAgentStatuses();
    } catch (error) {
      console.error("agent dispatch rejected", error);
      setAgentErrors((prev) => ({
        ...prev,
        [taskId]: error instanceof Error ? error.message : String(error),
      }));
    } finally {
      dispatchInFlight.current.delete(taskId);
    }
  }, [refreshAgentStatuses]);

  const interruptTask = useCallback(async (taskId: number) => {
    try {
      await api.agentInterrupt(taskId);
      // A successful interrupt resolves pending questions: refresh now.
      refreshAgentStatuses();
    } catch (error) {
      console.error("agent interrupt rejected", error);
      setAgentErrors((prev) => ({
        ...prev,
        [taskId]: error instanceof Error ? error.message : String(error),
      }));
    }
  }, [refreshAgentStatuses]);

  // The approval overlay's decision. Applied and stale both resolve as
  // success — the resync closes the overlay and updates the card; a failed
  // reply keeps the overlay open for a retry.
  const replyPermission = useCallback(
    async (taskId: number, requestId: string, allow: boolean): Promise<boolean> => {
      try {
        await api.agentReplyPermission(taskId, requestId, allow);
        refreshAgentStatuses();
        return true;
      } catch (error) {
        console.error("permission reply rejected", error);
        return false;
      }
    },
    [refreshAgentStatuses],
  );

  // The approval target: the first waiting task whose first request the user
  // has not dismissed, in task-id order — one request presented at a time.
  const approvalStatus = useMemo(() => {
    const waiting = Object.values(agentStatuses)
      .filter((s) => s.permissions.length > 0)
      .toSorted((a, b) => a.taskId - b.taskId);
    return waiting.find((s) => !dismissedApprovals.has(s.permissions[0].id)) ?? null;
  }, [agentStatuses, dismissedApprovals]);

  const dismissApproval = useCallback(() => {
    if (!approvalStatus) return;
    const requestId = approvalStatus.permissions[0].id;
    setDismissedApprovals((prev) => new Set(prev).add(requestId));
  }, [approvalStatus]);

  const refreshBoard = useCallback(() => {
    if (activeProjectId === null) return;
    void api.getBoard(activeProjectId).then(setBoard);
  }, [activeProjectId]);

  // An agent mutated data: the event only invalidates, everything is re-read
  // from the backend. A deleted active project falls back like deleteProject.
  // The agent statuses re-resolve with them: an `agent_ask` mutation lands
  // here, and the card's waiting-for-answer state rides the same resync.
  const handleMcpChanged = useCallback(() => {
    void (async () => {
      const list = await api.listProjects();
      setProjects(list);
      if (activeProjectId === null || !list.some((p) => p.id === activeProjectId)) {
        const fallback = list[0]?.id ?? null;
        setActiveProjectId(fallback);
        void api.setSetting(
          SETTINGS_KEYS.lastActiveProject,
          fallback === null ? "" : String(fallback),
        );
      }
      setDataEpoch((epoch) => epoch + 1);
      refreshAgentStatuses();
    })();
  }, [activeProjectId, refreshAgentStatuses]);

  useEffect(() => onMcpChanged(handleMcpChanged), [handleMcpChanged]);

  async function toggleTheme() {
    const next: Theme = theme === "dark" ? "light" : "dark";
    themeExplicit.current = true;
    setTheme(next);
    await api.setSetting(SETTINGS_KEYS.theme, next);
  }

  function changeLanguage(next: Language) {
    setLanguage(next);
    void api.setSetting(SETTINGS_KEYS.language, next);
  }

  // Single reload path after a database switch: every piece of persisted state
  // comes from the newly active database, and `dataEpoch` refetches the board
  // even when project ids overlap between the two databases.
  const reloadAll = useCallback(async () => {
    const [
      info,
      list,
      lastActive,
      storedLanguage,
      storedTheme,
      integrationStored,
    ] = await Promise.all([
      api.getDatabaseInfo(),
      api.listProjects(),
      api.getSetting(SETTINGS_KEYS.lastActiveProject),
      api.getSetting(SETTINGS_KEYS.language),
      api.getSetting(SETTINGS_KEYS.theme),
      api.agentIntegrationStatus(),
    ]);
    setDbInfo(info);
    setProjects(list);
    // The integration choice belongs to the database just loaded: the new
    // one's stored preference replaces the old, and the indicator follows —
    // on runs the test once like startup does, off clears the stale claim.
    setIntegration(integrationStored);
    if (integrationStored.enabled) {
      runAgentTest();
    } else {
      setConnection(null);
    }
    if (storedLanguage === "en" || storedLanguage === "ru") {
      setLanguage(storedLanguage);
    }
    if (storedTheme === "light" || storedTheme === "dark") {
      themeExplicit.current = true;
      setTheme(storedTheme);
    } else {
      themeExplicit.current = false;
      setTheme(matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light");
    }
    // Runtime attention state belongs to the database just left: reset the
    // backend tracker and local counts before the new active project lands.
    try {
      await api.agentAttentionReset();
    } catch (error) {
      console.error("agent attention reset failed", error);
    }
    setAttentionCounts({});
    const stored = list.find((p) => p.id === Number(lastActive));
    const initial = stored ?? list[0] ?? null;
    setActiveProjectId(initial ? initial.id : null);
    setDataEpoch((epoch) => epoch + 1);
    // The agent record belongs to the database just left — task ids could
    // overlap with the new one — so it clears and re-resolves from the
    // newly active database, gated by the new database's stored preference.
    setAgentStatuses({});
    setAgentErrors({});
    loadAgentStatuses(integrationStored.enabled);
  }, [loadAgentStatuses, runAgentTest]);

  // The server connection is a live surface: the backend pushes every
  // change (`server:state` event) and the initial snapshot is read once.
  // A reconnect after a failed startup re-runs the full load — the stored
  // language and theme never reached the UI the first time. An ordinary
  // reconnect while the data is up is already covered by the
  // `mcp:changed` invalidation the revision poll emits.
  useEffect(() => {
    void api.serverStatus().then(setServerStatus);
    return onServerState((status) => {
      setServerStatus(status);
      if (status.connected && startupLoadFailed.current) {
        startupLoadFailed.current = false;
        void reloadAll().catch((error: unknown) => {
          console.error("reconnect reload failed", error);
          startupLoadFailed.current = true;
        });
      }
    });
  }, [reloadAll]);

  async function submitNameDialog(name: string) {
    try {
      const created = await api.addProject(name);
      // Idempotent append: React dev StrictMode re-invokes updater functions.
      setProjects((prev) => (prev.some((p) => p.id === created.id) ? prev : [...prev, created]));
      selectProject(created.id);
    } catch (error) {
      console.error("project name rejected", error);
    }
  }

  async function saveProject(
    id: number,
    name: string,
    colorIndex: number,
    iconImage: string | null,
    workdir: string,
  ): Promise<boolean> {
    try {
      const updated = await api.updateProject(id, name, colorIndex, iconImage, workdir);
      setProjects((prev) => prev.map((p) => (p.id === updated.id ? updated : p)));
      return true;
    } catch (error) {
      console.error("project save rejected", error);
      return false;
    }
  }

  async function deleteProject(id: number) {
    await api.deleteProject(id);
    const remaining = projects.filter((p) => p.id !== id);
    setProjects(remaining);
    if (activeProjectId === id) {
      const next = remaining[0] ?? null;
      setActiveProjectId(next ? next.id : null);
      void api.setSetting(SETTINGS_KEYS.lastActiveProject, next ? String(next.id) : "");
    }
  }

  // A created card scrolls only its own column's container, by hand: the
  // board viewport never moves on its own (spec), and `scrollIntoView` would
  // resolve the inline axis too, dragging an off-screen column's viewport
  // along. A card already fully visible causes no scroll movement.
  useEffect(() => {
    if (scrollToTaskId === null) return;
    const el = document.getElementById(`task-card-${scrollToTaskId}`);
    const scroller = el?.closest<HTMLElement>("[data-column-scroll]");
    if (!el || !scroller) return;
    const card = el.getBoundingClientRect();
    const box = scroller.getBoundingClientRect();
    if (card.bottom > box.bottom) scroller.scrollTop += card.bottom - box.bottom;
    else if (card.top < box.top) scroller.scrollTop -= box.top - card.top;
    setScrollToTaskId(null);
  }, [scrollToTaskId, board]);

  // Resolves with null on success; otherwise the rejection's message, which
  // the detail view renders below its image strip. A creation refused for a
  // rejected image keeps the view open with its fields and pending images.
  async function createTask(
    title: string,
    description: string,
    status: string,
    images: string[],
  ): Promise<string | null> {
    if (activeProjectId === null) return "task creation rejected";
    try {
      // New work enters through the column the "+" or the context menu named;
      // the create mode's image batch commits together with the task.
      const created = await api.addTask(activeProjectId, status, title, description, images);
      refreshBoard();
      // The effect above waits for the board commit that renders the new card.
      setScrollToTaskId(created.id);
      return null;
    } catch (error) {
      console.error("task creation rejected", error);
      return error instanceof Error ? error.message : String(error);
    }
  }

  async function moveTask(taskId: number, targetStatus: string, targetIndex: number) {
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
  }

  async function moveProject(projectId: number, targetIndex: number) {
    // Optimistic reorder of the rail: the drop frame shows the new chip order,
    // so the local list is updated synchronously first and the API call lands
    // in the background. The refetch below replaces the optimistic state with
    // server truth; a rejected command is therefore rolled back by the same
    // path as moveTask.
    setProjects((prev) => {
      const current = prev.findIndex((p) => p.id === projectId);
      if (current === -1) return prev;
      const next = [...prev];
      const [moved] = next.splice(current, 1);
      next.splice(Math.max(0, Math.min(targetIndex, next.length)), 0, moved);
      return next;
    });
    try {
      await api.moveProject(projectId, targetIndex);
    } catch (error) {
      console.error("project move rejected", error);
    }
    void api.listProjects().then(setProjects);
  }

  function openTaskFromBoard(taskId: number) {
    if (!board) return;
    const task = allTasks(board).find((x) => x.id === taskId);
    if (task) setDetail({ mode: "view", task });
  }

  // A successful creation closes the card; a rejected one stays open and its
  // message travels to the view to render below the image strip. The view
  // card's blocks commit through the api themselves.
  async function saveDetail(
    title: string,
    description: string,
    images: string[],
  ): Promise<string | null> {
    if (!detail || detail.mode !== "create") return null;
    // A successful creation closes the overlay; a refused one keeps the view
    // open with its fields and pending images.
    const failure = await createTask(title, description, detail.targetStatus, images);
    if (failure === null) setDetail(null);
    return failure;
  }

  // The view card's committed blocks refresh the board, so the card shows the
  // new value immediately.
  const onDataChanged = useCallback(() => {
    refreshBoard();
  }, [refreshBoard]);

  function deleteDetailTask() {
    if (detail?.mode !== "view") return;
    void api.deleteTask(detail.task.id);
    setDetail(null);
    refreshBoard();
  }

  // The dialog is looked up from the live list so it closes if the project is
  // deleted; a stale id simply renders nothing.
  const settingsProject = projects.find((p) => p.id === settingsProjectId) ?? null;

  // The approval dialog names the task when the visible board holds it; a
  // task of another project still gets its decision without a title.
  const approvalTaskTitle = useMemo(() => {
    if (!approvalStatus || !board) return null;
    const task = allTasks(board).find((x) => x.id === approvalStatus.taskId);
    return task ? task.title : null;
  }, [approvalStatus, board]);

  // The active project's name feeds the [project_name] placeholder of the
  // agent command; the board always shows the active project's tasks.
  const activeProjectName = projects.find((p) => p.id === activeProjectId)?.name ?? "";

  // Neutral shell: no localized text can flash before the stored language and
  // first data resolve.
  if (!ready) {
    return <div className="size-full bg-surface" />;
  }

  return (
    <div className="flex size-full overflow-hidden bg-surface text-ink">
      <Rail
        projects={projects}
        activeProjectId={activeProjectId}
        attentionCounts={attentionCounts}
        theme={theme}
        settingsActive={view === "settings"}
        onSelectProject={selectProject}
        onAddProject={() => setNameDialogOpen(true)}
        onOpenProjectSettings={setSettingsProjectId}
        onOpenSettings={() => setView("settings")}
        onToggleTheme={toggleTheme}
        onMoveProject={moveProject}
      />

      <main className="flex min-w-0 flex-1 flex-col">
        {serverStatus && !serverStatus.connected && (
          <ServerUnavailable status={serverStatus} />
        )}
        {view === "settings" ? (
          <SettingsScreen
            language={language}
            onLanguageChange={changeLanguage}
            databasePath={dbInfo?.path ?? ""}
            serverStatus={serverStatus}
            integration={integration}
            connection={connection}
            testing={testing}
            onIntegrationToggle={changeIntegrationEnabled}
            onProviderChange={changeProvider}
            onTestConnection={runAgentTest}
          />
        ) : (
          <>
            {board ? (
              <Board
                board={board}
                projectName={activeProjectName}
                agentIntegrationEnabled={integration.enabled}
                agentStatuses={agentStatuses}
                agentErrors={agentErrors}
                onAddTask={(status) => setDetail({ mode: "create", targetStatus: status })}
                onOpenTask={openTaskFromBoard}
                onMove={moveTask}
                onMenuDelete={(taskId) => {
                  // The card menu deletes immediately (no confirmation, by
                  // design); the detail dialog keeps its confirmed path.
                  void api.deleteTask(taskId);
                  refreshBoard();
                }}
                onAgentDispatch={dispatchTask}
                onAgentInterrupt={interruptTask}
              />
            ) : (
              <EmptyState />
            )}
          </>
        )}
      </main>

      {nameDialogOpen && (
        <NameDialog onClose={() => setNameDialogOpen(false)} onSubmit={submitNameDialog} />
      )}
      {settingsProject && (
        <ProjectSettingsDialog
          key={settingsProject.id}
          project={settingsProject}
          onClose={() => setSettingsProjectId(null)}
          onSave={(name, colorIndex, iconImage, workdir) =>
            saveProject(settingsProject.id, name, colorIndex, iconImage, workdir)
          }
          onDelete={() => {
            void deleteProject(settingsProject.id);
            setSettingsProjectId(null);
          }}
        />
      )}
      {detail && (detail.mode === "create" ? (
        <TaskCreate
          key="create"
          onClose={() => setDetail(null)}
          onSave={saveDetail}
        />
      ) : (
        <TaskView
          key={detail.task.id}
          task={detail.task}
          onClose={() => setDetail(null)}
          onDelete={deleteDetailTask}
          onDataChanged={onDataChanged}
          agentStatus={agentStatuses[detail.task.id]}
          onStatusRefresh={refreshAgentStatuses}
        />
      ))}
      {/* Off omits the approval control: no session is tracked, so no request
          can be presented. */}
      {integration.enabled && approvalStatus && (
        <AgentApprovalDialog
          // One request at a time: the key remounts the dialog when the
          // target moves to the next request, resetting its focus.
          key={approvalStatus.permissions[0].id}
          status={approvalStatus}
          taskTitle={approvalTaskTitle}
          onReply={(allow) =>
            replyPermission(approvalStatus.taskId, approvalStatus.permissions[0].id, allow)
          }
          onClose={dismissApproval}
        />
      )}
    </div>
  );
}

// Placeholder board shown while no project exists; it offers no task controls.
function EmptyState() {
  const t = useT();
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

// The server-unavailable state (design D7): shown from any view whenever
// the liveness probe is down. Portable mode reports the probe's reason and
// the client keeps recovering on its own; the installed-service case adds
// the SCM start action instead of ever starting a portable server.
function ServerUnavailable({ status }: { status: ServerStatusDto }) {
  const t = useT();
  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState<string | null>(null);

  function startService() {
    if (starting) return;
    setStarting(true);
    setStartError(null);
    void api
      .startService()
      .catch((error: unknown) => {
        // A declined elevation prompt or a failed launch travels back; the
        // button frees up for another attempt.
        setStartError(error instanceof Error ? error.message : String(error));
      })
      .finally(() => setStarting(false));
  }

  return (
    <div
      role="status"
      className="flex items-center gap-3 border-b border-line bg-warning/15 px-4 py-2 text-sm"
    >
      <div className="min-w-0 flex-1">
        <p className="font-medium">{t("server.unavailable")}</p>
        {status.mode === "service" && (
          <p className="text-muted">{t("server.unavailable.service")}</p>
        )}
        {status.reason && (
          <p className="truncate text-muted" title={status.reason}>
            {status.reason}
          </p>
        )}
        {startError && (
          <p className="truncate text-danger" title={startError}>
            {startError}
          </p>
        )}
      </div>
      {status.mode === "service" && (
        <button
          type="button"
          onClick={startService}
          disabled={starting}
          className="shrink-0 rounded-lg bg-accent px-3 py-1.5 font-medium text-on-accent disabled:opacity-60"
        >
          {starting ? t("server.startService.pending") : t("server.startService")}
        </button>
      )}
    </div>
  );
}
