import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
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
import { renderAgentPrompt } from "../agentPrompt";
import { phaseContract } from "../phaseContracts";
import { hasMessageKey, t } from "../i18n";
import type {
  AgentStatusDto,
  BoardColumnDto,
  BoardDto,
  TaskDto,
} from "../types";
import { cn } from "../utils";
import { ChevronIcon, PlayIcon, PlusIcon, StopIcon } from "./Icons";

interface BoardProps {
  board: BoardDto;
  projectName: string;
  // The stored integration preference: off omits the card agent control and
  // the interrupt control — running sessions are not tracked while off.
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
// A task with no resolved status shows the not-dispatched display: the card
// is never without an agent status.
type AgentViewState =
  | "running"
  | "waiting"
  | "waiting_answer"
  | "succeeded"
  | "failed"
  | "interrupted"
  | "error"
  | "not_dispatched";

function agentView(
  status: AgentStatusDto | undefined,
  error: string | undefined,
): { state: AgentViewState; label: string } {
  if (error) return { state: "error", label: error };
  if (!status) {
    return { state: "not_dispatched", label: t("agent.status.notDispatched") };
  }
  // The pending ask question precedes the session-derived states: the agent
  // ended its turn to wait, and the answer is the user's next move.
  if (status.pendingQuestion) {
    return { state: "waiting_answer", label: t("agent.status.waitingAnswer") };
  }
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

type AgentControl = "play" | "stop";

// The card's single agent control from its status and execution display.
// Running precedes the contract gate: STOP stays available to interrupt a run
// even when the card sits in a contractless status. Integration off removes
// the control in every state.
function resolveAgentControl(
  task: TaskDto,
  agentIntegrationEnabled: boolean,
  agentStatus?: AgentStatusDto,
  agentError?: string,
): AgentControl | null {
  if (!agentIntegrationEnabled) return null;
  if (agentView(agentStatus, agentError).state === "running") return "stop";
  return phaseContract(task.status) !== undefined ? "play" : null;
}

// The status dot tone per state; the label text stays muted except the two
// failure states, which read in the danger tone.
const AGENT_DOT_CLASSES: Record<AgentViewState, string> = {
  running: "bg-accent",
  waiting: "bg-warning",
  waiting_answer: "bg-warning",
  succeeded: "bg-success",
  failed: "bg-danger",
  interrupted: "bg-muted",
  error: "bg-danger",
  not_dispatched: "bg-muted",
};

// Column slot styles: one palette slot per stored status position, so a column
// takes its color from where it sits, not from which status it holds. The
// statuses table caps at seven rows, so the ten slots never wrap. Complete class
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

// SVG fills for the scroll-marker bars, mirroring COLUMN_DOT_CLASSES so the
// Tailwind source scan still sees every palette slot literally.
const COLUMN_FILL_CLASSES = [
  "fill-col-1",
  "fill-col-2",
  "fill-col-3",
  "fill-col-4",
  "fill-col-5",
  "fill-col-6",
  "fill-col-7",
  "fill-col-8",
  "fill-col-9",
  "fill-col-10",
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

// Board carousel geometry and gesture constants. The gap mirrors the column
// track's `gap-3`; five full columns fit the viewport between two peek lanes,
// each a 16px neighbor slice plus the normal column gap. At the board ends the
// outer lane collapses so the edge column sits flush with the viewport.
const BOARD_COLUMN_GAP = 12;
const BOARD_VISIBLE_COLUMNS = 5;
const BOARD_PEEK_SLICE = 16;
const BOARD_VIEWPORT_RESERVE = BOARD_PEEK_SLICE + BOARD_COLUMN_GAP;
const DRAG_ACTIVATION_DISTANCE = 6;
const WHEEL_STEP_THRESHOLD = 40;
const WHEEL_QUIET_MS = 120;
const SCROLL_SETTLE_TIMEOUT_MS = 800;
// Subpixel tolerance for the full-containment test: a column counts as fully
// visible only when its entire box lies within the viewport horizontally.
const FULLY_VISIBLE_COLUMN_EPSILON = 1;
// dnd-kit's own auto-scroll (and its layout-shift compensation) is disabled:
// its edge band and scroll intent moved the whole board while a card was
// merely dragged towards a neighbouring column. The custom loop below scrolls
// the board only while the pointer is inside this narrow band at the
// dashboard's left or right edge.
const CARD_DRAG_AUTOSCROLL = { enabled: false, layoutShiftCompensation: false };
const CARD_EDGE_SCROLL_PX = 56;

// Anything interactive keeps its own pointer sequence; only presses that miss
// every control and card on the board may start a board drag.
const INTERACTIVE_TARGET_SELECTOR = [
  "article",
  "button",
  "a",
  "input",
  "textarea",
  "select",
  "label",
  "summary",
  "[role='button']",
  "[role='menuitem']",
  "[role='menu']",
  "[role='link']",
  "[role='textbox']",
  "[role='option']",
  "[role='tab']",
  "[contenteditable='']",
  "[contenteditable='true']",
  "[contenteditable='plaintext-only']",
].join(", ");

function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), max);
}

interface BoardGeometry {
  pitch: number;
  maxIndex: number;
  maxScrollLeft: number;
}

// Five full columns share the viewport left over after both peek lanes and the
// four inter-column gaps. Shared by the column sizing and the geometry fallback.
function boardColumnWidth(viewportWidth: number): number {
  return (
    (viewportWidth -
      2 * BOARD_VIEWPORT_RESERVE -
      (BOARD_VISIBLE_COLUMNS - 1) * BOARD_COLUMN_GAP) /
    BOARD_VISIBLE_COLUMNS
  );
}

// Measure the live layout rather than recomputing it: the rendered column
// wrappers carry the viewport-derived width the layout effect assigned.
function measureBoardGeometry(scroller: HTMLElement): BoardGeometry {
  const wrappers = Array.from(scroller.children).filter(
    (child): child is HTMLElement =>
      child instanceof HTMLElement && child.hasAttribute("data-board-column"),
  );
  const columnCount = wrappers.length;
  let pitch = 0;
  if (wrappers.length >= 2) {
    pitch =
      wrappers[1].getBoundingClientRect().left -
      wrappers[0].getBoundingClientRect().left;
  }
  if (!(pitch > 0)) {
    pitch =
      wrappers.length > 0
        ? wrappers[0].getBoundingClientRect().width + BOARD_COLUMN_GAP
        : boardColumnWidth(scroller.clientWidth) + BOARD_COLUMN_GAP;
  }
  return {
    pitch,
    maxIndex: Math.max(0, columnCount - BOARD_VISIBLE_COLUMNS),
    maxScrollLeft: Math.max(0, scroller.scrollWidth - scroller.clientWidth),
  };
}

// Interior aligned columns sit one peek lane (16px slice + 12px gap) from the
// scrollport edge; the scroll range clamps both board ends flush so no empty
// gutter is left beside the first or last column. Shared by snap-independent
// measurement, initial/resize anchoring and the wheel/drag/arrow step helpers.
function alignedTargetLeft(geometry: BoardGeometry, index: number): number {
  const targetIndex = clamp(index, 0, geometry.maxIndex);
  return clamp(
    targetIndex * geometry.pitch - BOARD_VIEWPORT_RESERVE,
    0,
    geometry.maxScrollLeft,
  );
}

function alignedIndexFor(scroller: HTMLElement, geometry: BoardGeometry): number {
  let nearestIndex = 0;
  let nearestDistance = Number.POSITIVE_INFINITY;
  for (let index = 0; index <= geometry.maxIndex; index += 1) {
    const distance = Math.abs(
      scroller.scrollLeft - alignedTargetLeft(geometry, index),
    );
    if (distance < nearestDistance) {
      nearestIndex = index;
      nearestDistance = distance;
    }
  }
  return nearestIndex;
}

// One aligned target for drag and wheel steps; explicit behavior overrides the
// CSS smooth-scroll preference when reduced motion is requested.
function scrollToAlignedIndex(
  scroller: HTMLElement,
  index: number,
): { behavior: ScrollBehavior; targetLeft: number } {
  const geometry = measureBoardGeometry(scroller);
  const targetIndex = clamp(index, 0, geometry.maxIndex);
  const targetLeft = alignedTargetLeft(geometry, targetIndex);
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const behavior: ScrollBehavior = reducedMotion ? "instant" : "smooth";
  scroller.scrollTo({ left: targetLeft, behavior });
  return { behavior, targetLeft };
}

// Resolve once the programmatic scroll reports scrollend, with a timeout
// fallback for engines/operations that never emit it.
function waitForScrollSettle(
  scroller: HTMLElement,
  timeoutMs: number,
  onDone: () => void,
): () => void {
  let finished = false;
  let timer: number | undefined;
  const cleanup = () => {
    scroller.removeEventListener("scrollend", handleScrollEnd);
    if (timer !== undefined) window.clearTimeout(timer);
  };
  const finish = () => {
    if (finished) return;
    finished = true;
    cleanup();
    onDone();
  };
  const handleScrollEnd = () => finish();
  scroller.addEventListener("scrollend", handleScrollEnd);
  timer = window.setTimeout(finish, timeoutMs);
  return () => {
    if (finished) return;
    finished = true;
    cleanup();
  };
}

function isInteractiveBoardTarget(target: EventTarget | null, scroller: HTMLElement): boolean {
  if (!(target instanceof Element)) return false;
  const interactive = target.closest(INTERACTIVE_TARGET_SELECTOR);
  return interactive !== null && scroller.contains(interactive);
}

// A vertically overflowing column consumes the wheel before the board steps.
function canConsumeVerticalScroll(
  target: EventTarget | null,
  deltaY: number,
  scroller: HTMLElement,
): boolean {
  if (deltaY === 0 || !(target instanceof Element)) return false;
  let node: Element | null = target;
  while (node && node !== scroller) {
    if (node instanceof HTMLElement) {
      const overflowY = window.getComputedStyle(node).overflowY;
      if (overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay") {
        const maxScrollTop = node.scrollHeight - node.clientHeight;
        if (maxScrollTop > 0) {
          if (deltaY > 0 && node.scrollTop < maxScrollTop - 0.5) return true;
          if (deltaY < 0 && node.scrollTop > 0.5) return true;
        }
      }
    }
    node = node.parentElement;
  }
  return false;
}

interface BoardDragGesture {
  pointerId: number;
  startX: number;
  startY: number;
  startScrollLeft: number;
  startIndex: number;
  maxScrollLeft: number;
  active: boolean;
}

// The open board context menu: which column it belongs to and, for the card
// variant, which card. Null while closed; the popover itself stays mounted.
interface MenuState {
  status: string;
  taskId: number | null;
}

export function Board({
  board,
  projectName,
  agentIntegrationEnabled,
  agentStatuses,
  agentErrors,
  onAddTask,
  onOpenTask,
  onMove,
  onMenuDelete,
  onAgentDispatch,
  onAgentInterrupt,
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
  useEffect(
    () => () => {
      settleRef.current?.();
      settleRef.current = null;
    },
    [],
  );

  // ---- carousel: the fixed-width columns live in one natively scrolling,
  // snap-aligned container; arrows and markers drive it, keys scroll natively
  const scrollerRef = useRef<HTMLDivElement>(null);
  // Last laid-out scroller width and aligned index. The observer compares the
  // width to ignore the browser's transient scroll clamp during a resize, and
  // remembers whether the pre-resize viewport was aligned before relayout.
  const viewportWidthRef = useRef(0);
  const alignedIndexRef = useRef<number | null>(null);
  const columnRefs = useRef(new Map<string, HTMLDivElement>());
  const leftArrowRef = useRef<HTMLButtonElement>(null);
  const rightArrowRef = useRef<HTMLButtonElement>(null);
  // Which end of the board the viewport touches; the arrow on that end hides.
  const [edges, setEdges] = useState({ atStart: true, atEnd: false });
  // Columns whose wrapper currently lies entirely inside the viewport
  // horizontally; the marker bars of this set carry the ring. The key guards
  // against re-rendering on continuous scroll events that do not change the
  // fully visible set.
  const [fullyVisibleColumns, setFullyVisibleColumns] = useState<Set<string>>(
    () => new Set(),
  );
  const fullyVisibleColumnsKeyRef = useRef("");
  // Board drag-scroll state: the armed/active pointer gesture, the pending
  // settle cleanup, and the CSS dragging class flag.
  const cardDragActiveRef = useRef(false);
  const dragRef = useRef<BoardDragGesture | null>(null);
  const settleRef = useRef<(() => void) | null>(null);
  const [boardDragging, setBoardDragging] = useState(false);
  // Card drag edge-scroll: the live pointer, the monitor frame, and the
  // in-flight one-column smooth step (cancelled or completed on drop).
  const dragPointerRef = useRef<{ x: number; y: number } | null>(null);
  const cardScrollFrameRef = useRef<number | null>(null);
  const cardEdgeStepRef = useRef<{ cancel: () => void; targetLeft: number } | null>(
    null,
  );

  useEffect(() => {
    const onPointerMove = (event: PointerEvent) => {
      dragPointerRef.current = { x: event.clientX, y: event.clientY };
    };
    document.addEventListener("pointermove", onPointerMove);
    return () => {
      document.removeEventListener("pointermove", onPointerMove);
      if (cardScrollFrameRef.current !== null) {
        cancelAnimationFrame(cardScrollFrameRef.current);
        cardScrollFrameRef.current = null;
      }
      cardEdgeStepRef.current?.cancel();
      cardEdgeStepRef.current = null;
    };
  }, []);

  function stopCardAutoScroll() {
    if (cardScrollFrameRef.current !== null) {
      cancelAnimationFrame(cardScrollFrameRef.current);
      cardScrollFrameRef.current = null;
    }
  }

  // Near a dashboard edge, step the carousel one aligned column at a time with
  // the same smooth scroll the arrows and wheel use. The next step waits for
  // the previous scroll to settle, so the board glides instead of jumping or
  // stopping between columns.
  function startCardAutoScroll() {
    stopCardAutoScroll();
    const monitor = () => {
      if (!cardDragActiveRef.current) {
        cardScrollFrameRef.current = null;
        return;
      }
      cardScrollFrameRef.current = requestAnimationFrame(monitor);
      if (cardEdgeStepRef.current) return;
      const el = scrollerRef.current;
      const pointer = dragPointerRef.current;
      if (!el || !pointer) return;
      const geometry = measureBoardGeometry(el);
      if (geometry.maxIndex <= 0) return;
      const rect = el.getBoundingClientRect();
      const edge = Math.min(CARD_EDGE_SCROLL_PX, rect.width / 4);
      let direction = 0;
      if (pointer.x >= rect.right - edge) direction = 1;
      else if (pointer.x <= rect.left + edge) direction = -1;
      if (direction === 0) return;
      const currentIndex = alignedIndexFor(el, geometry);
      const targetIndex = clamp(currentIndex + direction, 0, geometry.maxIndex);
      if (targetIndex === currentIndex) return;
      const before = el.scrollLeft;
      const result = scrollToAlignedIndex(el, targetIndex);
      if (result.behavior === "instant" || Math.abs(before - result.targetLeft) < 0.5) {
        return;
      }
      const step = { cancel: () => {}, targetLeft: result.targetLeft };
      step.cancel = waitForScrollSettle(el, SCROLL_SETTLE_TIMEOUT_MS, () => {
        if (cardEdgeStepRef.current === step) cardEdgeStepRef.current = null;
      });
      cardEdgeStepRef.current = step;
    };
    cardScrollFrameRef.current = requestAnimationFrame(monitor);
  }

  function finishCardAutoScroll() {
    stopCardAutoScroll();
    const step = cardEdgeStepRef.current;
    if (step) {
      step.cancel();
      cardEdgeStepRef.current = null;
      // Finish the in-flight column step instantly so the drop animation
      // measures the landing card on an aligned board.
      scrollerRef.current?.scrollTo({ left: step.targetLeft, behavior: "instant" });
    }
  }

  // Arrow visibility derives from the scroll geometry. A focused arrow that
  // is about to hide passes focus to the opposite control before React
  // unmounts it.
  const syncEdges = useCallback(() => {
    const el = scrollerRef.current;
    if (!el) return;
    const atStart = el.scrollLeft <= 0;
    const atEnd = el.scrollLeft >= el.scrollWidth - el.clientWidth - 1;
    if (atEnd && document.activeElement === rightArrowRef.current) {
      leftArrowRef.current?.focus();
    }
    if (atStart && document.activeElement === leftArrowRef.current) {
      rightArrowRef.current?.focus();
    }
    setEdges((prev) =>
      prev.atStart === atStart && prev.atEnd === atEnd ? prev : { atStart, atEnd },
    );
  }, []);

  // Live scroller geometry: a column is fully visible while its wrapper lies
  // entirely within the viewport horizontally (with a subpixel epsilon), so
  // peek slices and partially visible columns stay unringed. Subpixel rounding
  // at an aligned edge therefore cannot keep a just-hidden column ringed.
  const syncFullyVisibleColumns = useCallback(() => {
    const el = scrollerRef.current;
    if (!el) return;
    const viewport = el.getBoundingClientRect();
    const fullyVisible: string[] = [];
    for (const column of board.columns) {
      const node = columnRefs.current.get(column.status);
      if (!node) continue;
      const rect = node.getBoundingClientRect();
      if (
        rect.left >= viewport.left - FULLY_VISIBLE_COLUMN_EPSILON &&
        rect.right <= viewport.right + FULLY_VISIBLE_COLUMN_EPSILON
      ) {
        fullyVisible.push(column.status);
      }
    }
    const key = fullyVisible.join("\n");
    if (key === fullyVisibleColumnsKeyRef.current) return;
    fullyVisibleColumnsKeyRef.current = key;
    setFullyVisibleColumns(new Set(fullyVisible));
  }, [board.columns]);

  // Track whether the resting scroll position matches an aligned target; the
  // ResizeObserver re-anchors only from a known aligned index. Scroll events
  // fired while the viewport width is changing are the browser clamping the
  // old track, so they must not overwrite the remembered index.
  const refreshAlignedIndex = useCallback((el: HTMLElement) => {
    if (viewportWidthRef.current !== el.clientWidth) return;
    const geometry = measureBoardGeometry(el);
    const index = alignedIndexFor(el, geometry);
    const aligned =
      Math.abs(el.scrollLeft - alignedTargetLeft(geometry, index)) <= 1;
    alignedIndexRef.current = aligned ? index : null;
  }, []);

  // The column width is set in px from the scroller's own width: five full
  // columns plus the four 12px gaps (gap-3) fill the space between the two peek
  // lanes, the remaining columns stay off-screen. Assigning it from JS keeps
  // the geometry independent of how percentage resolution behaves inside the
  // scroll container on each platform.
  const layoutColumns = useCallback(() => {
    const el = scrollerRef.current;
    if (!el) return;
    const width = boardColumnWidth(el.clientWidth);
    for (const node of columnRefs.current.values()) {
      node.style.width = `${width}px`;
    }
  }, []);

  // Resize listener: the window (and the content inside it) can change the
  // geometry without a scroll event. A previously aligned viewport re-anchors
  // instantly to the same aligned index under the new pitch; a mid-drag or
  // mid-settle viewport is only relaid out and left to the gesture settle.
  useEffect(() => {
    const el = scrollerRef.current;
    if (!el) return;
    const observer = new ResizeObserver(() => {
      const alignedIndex = alignedIndexRef.current;
      const wasInteracting =
        dragRef.current?.active === true || settleRef.current !== null;
      layoutColumns();
      viewportWidthRef.current = el.clientWidth;
      if (alignedIndex !== null && !wasInteracting) {
        const nextGeometry = measureBoardGeometry(el);
        const targetIndex = clamp(alignedIndex, 0, nextGeometry.maxIndex);
        el.scrollTo({
          left: alignedTargetLeft(nextGeometry, targetIndex),
          behavior: "instant",
        });
        alignedIndexRef.current = targetIndex;
      } else {
        alignedIndexRef.current = null;
      }
      syncEdges();
      syncFullyVisibleColumns();
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [layoutColumns, syncEdges, syncFullyVisibleColumns]);

  // Widths land before the first paint, so columns never flash at content
  // width and the initial scroll target below measures the real geometry.
  useLayoutEffect(() => {
    layoutColumns();
    if (scrollerRef.current) {
      viewportWidthRef.current = scrollerRef.current.clientWidth;
    }
    syncFullyVisibleColumns();
  }, [layoutColumns, syncFullyVisibleColumns]);

  // The initial scroll target: the second stored column aligns after the left
  // peek lane, so the seeded window shows Backlog's right slice, Explore
  // through Archive in full and Done's left slice. Derived from the stored
  // order, and re-applied when the order changes — never on plain board
  // updates, which must not move the viewport.
  const columnOrder = board.columns.map((column) => column.status).join(",");
  const appliedOrderRef = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (appliedOrderRef.current === columnOrder) return;
    appliedOrderRef.current = columnOrder;
    const scroller = scrollerRef.current;
    if (!scroller || board.columns.length < 2) return;
    const geometry = measureBoardGeometry(scroller);
    const targetLeft = alignedTargetLeft(geometry, 1);
    scroller.scrollTo({ left: targetLeft, behavior: "instant" });
    refreshAlignedIndex(scroller);
    syncEdges();
    syncFullyVisibleColumns();
  }, [
    columnOrder,
    board.columns,
    refreshAlignedIndex,
    syncEdges,
    syncFullyVisibleColumns,
  ]);

  // Native non-passive wheel listener: React's delegated wheel handling is
  // passive, so only this one can cancel the arbitrary native scroll. Deltas
  // accumulate to one column step, then lock through settle plus a quiet
  // window so a burst or trackpad momentum cannot skip columns.
  useEffect(() => {
    const el = scrollerRef.current;
    if (!el) return;

    let accumulator = 0;
    let locked = false;
    let settled = true;
    let quiet = true;
    let quietTimer: number | undefined;
    let settleTimer: number | undefined;
    let scrollEndHandler: (() => void) | undefined;

    const clearSettleListeners = () => {
      if (scrollEndHandler) {
        el.removeEventListener("scrollend", scrollEndHandler);
        scrollEndHandler = undefined;
      }
      if (settleTimer !== undefined) {
        window.clearTimeout(settleTimer);
        settleTimer = undefined;
      }
    };

    const tryUnlock = () => {
      if (!locked || !settled || !quiet) return;
      locked = false;
      accumulator = 0;
      clearSettleListeners();
    };

    const markQuiet = () => {
      quiet = false;
      if (quietTimer !== undefined) window.clearTimeout(quietTimer);
      quietTimer = window.setTimeout(() => {
        quietTimer = undefined;
        quiet = true;
        tryUnlock();
      }, WHEEL_QUIET_MS);
    };

    const markSettled = () => {
      settled = true;
      clearSettleListeners();
      tryUnlock();
    };

    const startStepLock = () => {
      clearSettleListeners();
      locked = true;
      settled = false;
      accumulator = 0;
      scrollEndHandler = markSettled;
      el.addEventListener("scrollend", scrollEndHandler);
      settleTimer = window.setTimeout(markSettled, SCROLL_SETTLE_TIMEOUT_MS);
      markQuiet();
    };

    const onWheel = (event: WheelEvent) => {
      if (dragRef.current?.active) {
        event.preventDefault();
        accumulator = 0;
        return;
      }
      const lineHeight = 16;
      const dx =
        event.deltaX *
        (event.deltaMode === 1 ? lineHeight : event.deltaMode === 2 ? el.clientWidth : 1);
      const dy =
        event.deltaY *
        (event.deltaMode === 1 ? lineHeight : event.deltaMode === 2 ? el.clientHeight : 1);
      if (canConsumeVerticalScroll(event.target, dy, el)) {
        accumulator = 0;
        return;
      }
      let delta: number;
      if (Math.abs(dx) > Math.abs(dy)) {
        delta = dx;
      } else {
        // Shift+wheel carries horizontal intent in deltaY; plain vertical
        // wheel over non-scrollable board surface advances for positive delta.
        delta = dy;
      }
      if (delta === 0) return;
      event.preventDefault();
      if (locked) {
        accumulator = 0;
        markQuiet();
        return;
      }
      if (accumulator !== 0 && Math.sign(accumulator) !== Math.sign(delta)) {
        accumulator = 0;
      }
      accumulator += delta;
      if (Math.abs(accumulator) < WHEEL_STEP_THRESHOLD) return;
      const direction = accumulator > 0 ? 1 : -1;
      accumulator = 0;
      const geometry = measureBoardGeometry(el);
      const currentIndex = alignedIndexFor(el, geometry);
      const targetIndex = clamp(currentIndex + direction, 0, geometry.maxIndex);
      startStepLock();
      const before = el.scrollLeft;
      const result = scrollToAlignedIndex(el, targetIndex);
      if (result.behavior === "instant" || Math.abs(before - result.targetLeft) < 0.5) {
        markSettled();
      }
    };

    el.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      el.removeEventListener("wheel", onWheel);
      clearSettleListeners();
      if (quietTimer !== undefined) window.clearTimeout(quietTimer);
    };
  }, []);

  // A marker brings its column into alignment, off-screen or not.
  function jumpToColumn(status: string) {
    columnRefs.current.get(status)?.scrollIntoView({ inline: "start", block: "nearest" });
  }

  function scrollByViewport(direction: -1 | 1) {
    const el = scrollerRef.current;
    if (!el) return;
    el.scrollBy({ left: direction * el.clientWidth });
  }

  // Settle to an aligned column while the dragging class keeps snap and CSS
  // smooth scrolling off; restore it once the scroll finishes.
  function settleBoardDrag(el: HTMLDivElement, targetIndex: number) {
    settleRef.current?.();
    settleRef.current = null;
    const before = el.scrollLeft;
    const result = scrollToAlignedIndex(el, targetIndex);
    if (result.behavior === "instant" || Math.abs(before - result.targetLeft) < 0.5) {
      setBoardDragging(false);
      return;
    }
    settleRef.current = waitForScrollSettle(el, SCROLL_SETTLE_TIMEOUT_MS, () => {
      settleRef.current = null;
      setBoardDragging(false);
    });
  }

  function handleBoardPointerDown(e: React.PointerEvent<HTMLDivElement>) {
    const el = scrollerRef.current;
    if (!el) return;
    if (e.button !== 0 || !e.isPrimary) return;
    if (dragRef.current?.active) return;
    if (cardDragActiveRef.current) return;
    if (isInteractiveBoardTarget(e.target, el)) return;
    if (settleRef.current) {
      settleRef.current();
      settleRef.current = null;
      setBoardDragging(false);
      el.scrollTo({ left: el.scrollLeft, behavior: "instant" });
    }
    const geometry = measureBoardGeometry(el);
    dragRef.current = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      startScrollLeft: el.scrollLeft,
      startIndex: alignedIndexFor(el, geometry),
      maxScrollLeft: geometry.maxScrollLeft,
      active: false,
    };
  }

  function handleBoardPointerMove(e: React.PointerEvent<HTMLDivElement>) {
    const gesture = dragRef.current;
    const el = scrollerRef.current;
    if (!el || !gesture || gesture.pointerId !== e.pointerId) return;
    const dx = e.clientX - gesture.startX;
    const dy = e.clientY - gesture.startY;
    if (!gesture.active) {
      if (
        Math.abs(dx) < DRAG_ACTIVATION_DISTANCE ||
        Math.abs(dx) <= Math.abs(dy)
      ) {
        return;
      }
      gesture.active = true;
      setBoardDragging(true);
      try {
        el.setPointerCapture(e.pointerId);
      } catch {
        // The pointer was released before capture.
      }
    }
    el.scrollLeft = clamp(gesture.startScrollLeft - dx, 0, gesture.maxScrollLeft);
    // Refresh right here as well as on the scroll event so rings follow the
    // pan frame without waiting for the event.
    syncFullyVisibleColumns();
  }

  function handleBoardPointerUp(e: React.PointerEvent<HTMLDivElement>) {
    const gesture = dragRef.current;
    if (!gesture || gesture.pointerId !== e.pointerId) return;
    dragRef.current = null;
    if (!gesture.active) return;
    const el = scrollerRef.current;
    if (!el) {
      setBoardDragging(false);
      return;
    }
    if (el.hasPointerCapture(e.pointerId)) {
      try {
        el.releasePointerCapture(e.pointerId);
      } catch {
        // Capture was already released.
      }
    }
    const dx = e.clientX - gesture.startX;
    const direction = dx < 0 ? 1 : dx > 0 ? -1 : 0;
    const geometry = measureBoardGeometry(el);
    const targetIndex = clamp(gesture.startIndex + direction, 0, geometry.maxIndex);
    settleBoardDrag(el, targetIndex);
  }

  function handleBoardPointerCancel(e: React.PointerEvent<HTMLDivElement>) {
    const gesture = dragRef.current;
    if (!gesture || gesture.pointerId !== e.pointerId) return;
    dragRef.current = null;
    if (!gesture.active) return;
    const el = scrollerRef.current;
    if (!el) {
      setBoardDragging(false);
      return;
    }
    settleBoardDrag(el, gesture.startIndex);
  }

  function handleBoardLostPointerCapture(e: React.PointerEvent<HTMLDivElement>) {
    const gesture = dragRef.current;
    if (!gesture || gesture.pointerId !== e.pointerId) return;
    dragRef.current = null;
    if (!gesture.active) return;
    const el = scrollerRef.current;
    if (!el) {
      setBoardDragging(false);
      return;
    }
    settleBoardDrag(el, gesture.startIndex);
  }

  // The Play control's activation: a busy session ignores it (spec), and the
  // in-flight guard for the request window itself lives in App. The prompt
  // renders from the phase contract of the task's status; a status without a
  // contract is gated the same way the backend gate is.
  function dispatchAgent(task: TaskDto) {
    if (agentBusy(agentStatuses[task.id])) return;
    const contract = phaseContract(task.status);
    if (contract === undefined) return;
    const promptText = renderAgentPrompt(contract, task, projectName);
    onAgentDispatch(task.id, promptText);
  }

  function openMenu(e: React.MouseEvent, status: string, taskId: number | null) {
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

  // A tap opens the task detail. The click a finished drag leaves behind is
  // consumed without opening — the drag already moved the card.
  function guardedOpen(taskId: number) {
    if (suppressClick.current) {
      suppressClick.current = false;
      return;
    }
    onOpenTask(taskId);
  }

  function handleDragStart(e: DragStartEvent) {
    cardDragActiveRef.current = true;
    suppressClick.current = true;
    const id = Number(e.active.id);
    const task = board.columns
      .flatMap((column) => column.tasks)
      .find((x) => x.id === id);
    setActiveTask(task ?? null);
    startCardAutoScroll();
  }

  function handleDragEnd(e: DragEndEvent) {
    cardDragActiveRef.current = false;
    finishCardAutoScroll();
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

  // The control the dragged card showed before the drop (null when it had
  // none). The landing card compares it with its new control at reveal, so
  // only a real presence change plays the entry or exit animation.
  const landingPreviousControl =
    landingId !== null && activeTask !== null && activeTask.id === landingId
      ? resolveAgentControl(
          activeTask,
          agentIntegrationEnabled,
          agentStatuses[activeTask.id],
          agentErrors[activeTask.id],
        )
      : undefined;

  return (
    <DndContext
      sensors={sensors}
      collisionDetection={collisionDetection}
      autoScroll={CARD_DRAG_AUTOSCROLL}
      onDragStart={handleDragStart}
      onDragOver={(e) => {
        if (e.over && e.over.id !== e.active.id) lastOverRef.current = e.over.id;
      }}
      onDragEnd={handleDragEnd}
      onDragCancel={() => {
        cardDragActiveRef.current = false;
        finishCardAutoScroll();
        suppressClick.current = false;
        setActiveTask(null);
        setLandingId(null);
      }}    >
      <div className="flex min-h-0 flex-1 flex-col">
        {/* The top navigation panel: the column markers centered between the
            edge arrows at the panel ends. Sibling of the viewport, so it stays
            outside scroll, snap, wheel and drag-scroll handling. */}
        <div className="grid shrink-0 grid-cols-[1fr_auto_1fr] items-center gap-2 px-3 pt-2">
          {!edges.atStart && (
            <button
              ref={leftArrowRef}
              type="button"
              aria-label={t("board.scroll.left")}
              onClick={() => scrollByViewport(-1)}
              className="col-start-1 row-start-1 grid size-8 cursor-pointer place-items-center justify-self-start rounded-full border border-line bg-raised text-ink shadow-md hover:bg-sunken"
            >
              <ChevronIcon direction="left" className="size-4" />
            </button>
          )}
          {/* One jump button per column, each a vertical bar in the column's
              palette-slot color; bars of fully visible columns carry the
              subtle rounded-rectangle ring in the dedicated brighter ring tone. */}
          <div className="col-start-2 row-start-1 flex items-center justify-center gap-1">
            {board.columns.map((column, index) => {
              const glow = COLUMN_GLOW_VARS[index];
              const fullyVisible = fullyVisibleColumns.has(column.status);
              return (
                <button
                  key={column.status}
                  type="button"
                  // The accessible name is the column label; the bar is decoration.
                  aria-label={
                    hasMessageKey(column.labelKey) ? t(column.labelKey) : column.status
                  }
                  onClick={() => jumpToColumn(column.status)}
                  className="grid size-6 shrink-0 cursor-pointer place-items-center rounded-lg hover:bg-sunken"
                >
                  {/* Ring and bar share one SVG coordinate system so their
                      visible inset stays symmetric at fractional scales and
                      positions instead of each CSS box snapping separately. */}
                  <svg
                    aria-hidden="true"
                    width="14"
                    height="19"
                    viewBox="0 0 14 19"
                    className="block overflow-visible"
                  >
                    <rect
                      x="0.5"
                      y="0.5"
                      width="13"
                      height="18"
                      rx="3.5"
                      fill="none"
                      strokeWidth="1"
                      className={fullyVisible ? "stroke-marker-ring" : "stroke-none"}
                    />
                    <rect
                      x="3"
                      y="3"
                      width="8"
                      height="13"
                      rx="3"
                      className={cn(COLUMN_FILL_CLASSES[index], glow && "col-bar-glow")}
                      style={
                        glow ? ({ "--col-glow": glow } as React.CSSProperties) : undefined
                      }
                    />
                  </svg>
                </button>
              );
            })}
          </div>
          {!edges.atEnd && (
            <button
              ref={rightArrowRef}
              type="button"
              aria-label={t("board.scroll.right")}
              onClick={() => scrollByViewport(1)}
              className="col-start-3 row-start-1 grid size-8 cursor-pointer place-items-center justify-self-end rounded-full border border-line bg-raised text-ink shadow-md hover:bg-sunken"
            >
              <ChevronIcon direction="right" className="size-4" />
            </button>
          )}
        </div>
        {/* The viewport: a native horizontal scroller of fixed-width columns.
            Focusable, so arrow keys scroll through native container scrolling
            — no keydown handler. */}
        <div className="min-h-0 flex-1 p-3">
          <div
            ref={scrollerRef}
            style={
              {
                "--board-viewport-reserve": `${BOARD_VIEWPORT_RESERVE}px`,
              } as React.CSSProperties
            }
            onScroll={() => {
              const el = scrollerRef.current;
              if (el) refreshAlignedIndex(el);
              syncEdges();
              syncFullyVisibleColumns();
            }}
            tabIndex={0}
            onPointerDown={handleBoardPointerDown}
            onPointerMove={handleBoardPointerMove}
            onPointerUp={handleBoardPointerUp}
            onPointerCancel={handleBoardPointerCancel}
            onLostPointerCapture={handleBoardLostPointerCapture}
            className={cn(
              "board-scroller flex h-full min-h-0 snap-x snap-mandatory gap-3 overflow-x-auto overscroll-x-contain rounded-lg",
              boardDragging && "board-dragging",
            )}
          >
            {board.columns.map((column, index) => (
              <div
                key={column.status}
                data-board-column
                ref={(el) => {
                  if (el) columnRefs.current.set(column.status, el);
                  else columnRefs.current.delete(column.status);
                }}
                className="flex shrink-0 snap-start"
              >
                <BoardColumn
                  status={column.status}
                  slot={index}
                  // The label key names a catalog entry when the row carries one;
                  // a foreign key falls back to the raw status key, in either
                  // language.
                  label={hasMessageKey(column.labelKey) ? t(column.labelKey) : column.status}
                  tasks={column.tasks}
                  canAdd={index === 0}
                  landingId={landingId}
                  landingPreviousControl={landingPreviousControl}
                  agentIntegrationEnabled={agentIntegrationEnabled}
                  agentStatuses={agentStatuses}
                  agentErrors={agentErrors}
                  onAddTask={onAddTask}
                  onOpenTask={guardedOpen}
                  onAgentPlay={dispatchAgent}
                  onAgentInterrupt={onAgentInterrupt}
                  onColumnMenu={(e) => openMenu(e, column.status, null)}
                  onCardMenu={(e, taskId) => openMenu(e, column.status, taskId)}
                />
              </div>
            ))}
          </div>
        </div>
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
          {/* The card tap opens the detail; the menu keeps Edit for the
              keyboard path. Column menus keep Create only. */}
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
          <div className="overflow-hidden rounded-xl border border-line bg-raised p-3 pb-0 text-sm shadow-xl">
            {/* The preview carries the status display for visual parity; its
                buttons render inert because the handlers are omitted. */}
            <TaskCardSurface
              task={activeTask}
              agentIntegrationEnabled={agentIntegrationEnabled}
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
  // The control the dragged card carried before the drop; only the landing
  // card reads it to animate a control that appears or disappears on the move.
  landingPreviousControl: AgentControl | null | undefined;
  agentIntegrationEnabled: boolean;
  agentStatuses: Record<number, AgentStatusDto>;
  agentErrors: Record<number, string>;
  onAddTask(status: string): void;
  // A card tap opens the task detail through this handler.
  onOpenTask(taskId: number): void;
  onAgentPlay(task: TaskDto): void;
  // Interrupts a running session from the status-row STOP control.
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
  landingPreviousControl,
  agentIntegrationEnabled,
  agentStatuses,
  agentErrors,
  onAddTask,
  onOpenTask,
  onAgentPlay,
  onAgentInterrupt,
  onColumnMenu,
  onCardMenu,
}: ColumnProps) {
  const { setNodeRef, isOver } = useDroppable({ id: `column:${status}` });
  const glow = COLUMN_GLOW_VARS[slot];

  return (
    <div
      // w-full: the wrapper is a flex item holder with the viewport-derived
      // width; without this the panel shrinks to its content.
      className="flex w-full min-h-0 min-w-0 flex-col rounded-xl bg-sunken"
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
            data-column-scroll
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
                previousControl={
                  task.id === landingId ? landingPreviousControl : undefined
                }
                agentIntegrationEnabled={agentIntegrationEnabled}
                agentStatus={agentStatuses[task.id]}
                agentError={agentErrors[task.id]}
                onAgentPlay={() => onAgentPlay(task)}
                onAgentInterrupt={
                  onAgentInterrupt ? () => onAgentInterrupt(task.id) : undefined
                }
                onOpen={() => onOpenTask(task.id)}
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
  // The control the card carried before the drop, or null when it had none;
  // the reveal animates only when the control's presence actually changes.
  previousControl?: AgentControl | null;
  agentIntegrationEnabled: boolean;
  agentStatus?: AgentStatusDto;
  agentError?: string;
  onAgentPlay(): void;
  // Omitted in the inert drag preview copy.
  onAgentInterrupt?(): void;
  onOpen(): void;
  onMenu(e: React.MouseEvent): void;
}

// Presentational card body, shared by the sortable card and the drag preview.
// The title sits in a sunken header band; below it runs the dispatch status
// row. Cards render no description on purpose — descriptions live in the task
// detail view.
interface TaskCardSurfaceProps {
  task: TaskDto;
  agentIntegrationEnabled: boolean;
  // The execution display; the preview passes it for parity without handlers.
  agentStatus?: AgentStatusDto;
  agentError?: string;
  // Hidden while the drag preview flies into its slot: the control's entry
  // animation waits until the card is revealed.
  isLanding?: boolean;
  // The control the card carried before the drop, or null when it had none.
  // Only meaningful while the card is a landing card; once revealed, the
  // presence change decides whether the control animates in or out.
  previousControl?: AgentControl | null;
  // Agent wiring; the drag preview copy omits the handlers, so the control
  // renders for visual parity but stays inert.
  onAgentPlay?(): void;
  onAgentInterrupt?(): void;
}

// Match the .agent-control.is-entering / .is-leaving animation durations in
// main.css.
const AGENT_CONTROL_ENTER_MS = 160;
const AGENT_CONTROL_EXIT_MS = 120;

function TaskCardSurface({
  task,
  agentIntegrationEnabled,
  agentStatus,
  agentError,
  isLanding = false,
  previousControl,
  onAgentPlay,
  onAgentInterrupt,
}: TaskCardSurfaceProps) {
  const view = agentView(agentStatus, agentError);
  const control = resolveAgentControl(task, agentIntegrationEnabled, agentStatus, agentError);
  const [heldControl, setHeldControl] = useState<AgentControl | null>(control);
  const [entering, setEntering] = useState(false);
  // The control the card carried into a drop; captured while the card is
  // still hidden so the reveal can tell whether the control actually changed.
  const landingPrevRef = useRef<AgentControl | null | undefined>(undefined);
  if (isLanding && previousControl !== undefined) landingPrevRef.current = previousControl;
  const prevControlRef = useRef<AgentControl | null>(control);
  const entryTimer = useRef<number | undefined>(undefined);
  // Presence: a control that goes away stays mounted for the exit animation;
  // a landing card starts that animation only once the reveal shows it.
  useEffect(() => {
    if (control) {
      setHeldControl(control);
      return;
    }
    if (heldControl === null) {
      if (!isLanding && landingPrevRef.current) {
        setHeldControl(landingPrevRef.current);
        landingPrevRef.current = undefined;
      }
      return;
    }
    if (isLanding) return;
    const timer = setTimeout(() => setHeldControl(null), AGENT_CONTROL_EXIT_MS);
    return () => clearTimeout(timer);
  }, [control, heldControl, isLanding]);
  // Entry: animate only when the control appears where there was none before,
  // never when a card moves between two columns that both show it.
  useEffect(() => {
    if (isLanding) return;
    const prev = prevControlRef.current;
    prevControlRef.current = control;
    const landedFrom = landingPrevRef.current;
    landingPrevRef.current = undefined;
    const appeared =
      control !== null &&
      (prev === null || (landedFrom !== undefined && landedFrom === null));
    if (!appeared) return;
    setEntering(true);
    window.clearTimeout(entryTimer.current);
    entryTimer.current = window.setTimeout(() => setEntering(false), AGENT_CONTROL_ENTER_MS);
  }, [control, isLanding]);
  useEffect(() => () => window.clearTimeout(entryTimer.current), []);
  const shownControl = control ?? heldControl;
  const leaving = control === null && heldControl !== null;
  return (
    <>
      <div className="-mx-3 -mt-3 flex items-center gap-2 border-b border-line bg-sunken px-3 py-1.5 text-sm font-semibold text-ink">
        <span className="min-w-0 flex-1 break-words">{task.title}</span>
      </div>
      <div className="-mx-3 flex h-9 items-center gap-1.5 px-3">
        <span
          aria-hidden="true"
          className={cn("size-1.5 shrink-0 rounded-full", AGENT_DOT_CLASSES[view.state])}
        />
        <span
          title={view.label}
          className={cn(
            "truncate text-xs leading-4",
            view.state === "failed" || view.state === "error"
              ? "text-danger"
              : "text-muted",
          )}
        >
          {view.label}
        </span>
        {/* The single agent control lives at the right end of the status row:
            PLAY dispatches directly, STOP replaces it while a session runs.
            The preview copy renders the mark inert. */}
        {shownControl && (
          <button
            type="button"
            aria-label={
              shownControl === "stop" ? t("board.agent.interrupt") : t("board.agent.play")
            }
            aria-hidden={leaving || undefined}
            tabIndex={leaving ? -1 : undefined}
            inert={leaving || undefined}
            // The pointer press must not reach the card's drag listeners, and
            // the click must not open the task detail.
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              if (leaving) return;
              if (control === "stop") onAgentInterrupt?.();
              else onAgentPlay?.();
            }}
            className={cn(
              "agent-control ml-auto grid size-6 shrink-0 cursor-pointer place-items-center rounded-lg",
              shownControl === "stop" && "is-stop",
              entering && !leaving && "is-entering",
              leaving && "is-leaving",
            )}
          >
            {shownControl === "stop" ? (
              <StopIcon className="size-4" />
            ) : (
              <PlayIcon className="size-4" />
            )}
          </button>
        )}
      </div>
    </>
  );
}

function TaskCard({
  task,
  isLanding = false,
  previousControl,
  agentIntegrationEnabled,
  agentStatus,
  agentError,
  onAgentPlay,
  onAgentInterrupt,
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
      onKeyDown={(e) => {
        // Only the card itself opens: a key press inside the agent or the
        // interrupt button belongs to that button.
        if (e.target !== e.currentTarget) return;
        if (e.key !== "Enter" && e.key !== " ") return;
        // Space would otherwise scroll the column.
        e.preventDefault();
        onOpen();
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
        "shrink-0 cursor-grab touch-none overflow-hidden rounded-xl border border-line bg-raised p-3 pb-0 text-sm active:cursor-grabbing",
        isDragging && "opacity-40",
        // Invisible, not removed: dnd-kit still measures this rect as the drop
        // animation's landing point, but only the preview should be visible.
        isLanding && "opacity-0",
      )}
    >
      <TaskCardSurface
        task={task}
        agentIntegrationEnabled={agentIntegrationEnabled}
        agentStatus={agentStatus}
        agentError={agentError}
        isLanding={isLanding}
        previousControl={previousControl}
        onAgentPlay={onAgentPlay}
        onAgentInterrupt={onAgentInterrupt}
      />
    </article>
  );
}