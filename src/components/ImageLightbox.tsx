import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ChevronIcon, CloseIcon } from "./Icons";

// Wheel-zoom bounds: half the fitted size up to five times it. The step is
// one tenth per notch, so the clamp lands on the bounds after a few turns.
const ZOOM_MIN = 0.5;
const ZOOM_MAX = 5;
const ZOOM_STEP = 1.1;

interface ImageLightboxProps {
  // The strip's URLs in strip order — the stored contents in position order,
  // then the pending items. A stored entry is undefined only while the
  // detail view's content fetches are in flight; the image area stays empty
  // until its data URL arrives.
  urls: (string | undefined)[];
  // The strip position the lightbox opens on.
  index: number;
  closeLabel: string;
  prevLabel: string;
  nextLabel: string;
  onClose(): void;
}

// The preview is a full-viewport lightbox, not a card-sized dialog: a
// `<dialog>` is `position: absolute` by default, so a preview rendered
// against the detail card left a large image extending past the viewport,
// scrolling the window. `fixed inset-0` anchors the box to the viewport, and
// `overflow-hidden` keeps every pixel of the image — fitted or zoomed —
// inside the clipped stage, so the window can never scroll. Escape closes the
// lightbox only; the detail view stays open underneath with its fields
// unchanged.
//
// The dialog portals to <body> instead of rendering inside the detail dialog:
// `fixed` resolves against the nearest transformed ancestor, and the dialog
// entry animation leaves the detail dialog carrying an identity transform —
// enough to become that containing block and shrink the lightbox to the card's
// box. The body carries no transform, so the fixed box is the viewport again.
export function ImageLightbox({
  urls,
  index,
  closeLabel,
  prevLabel,
  nextLabel,
  onClose,
}: ImageLightboxProps) {
  const ref = useRef<HTMLDialogElement>(null);
  // The shown position starts at the clicked strip index and moves with the
  // navigation; the parent only owns open/closed and the opening index.
  const [position, setPosition] = useState(index);
  // Zoom and pan are internal to the lightbox and reset whenever the shown
  // image changes: every image opens fitted. The component mounts fresh on
  // every open, so this state starts over each time too.
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  // The active drag: where the pointer went down and the pan at that moment,
  // so the movement delta always measures from the gesture's start.
  const dragRef = useRef<{
    pointerId: number;
    startX: number;
    startY: number;
    panX: number;
    panY: number;
  } | null>(null);

  useEffect(() => {
    ref.current?.showModal();
  }, []);

  const navigable = urls.length > 1;
  const url = urls[position];

  // Showing another image — by button or by key — resets the zoom and pan:
  // every image opens fitted.
  function show(next: number) {
    setPosition(next);
    setZoom(1);
    setPan({ x: 0, y: 0 });
  }

  // Navigation wraps at both ends: past the last image comes the first and
  // back past the first comes the last.
  function step(delta: number) {
    if (!navigable) return;
    show((position + delta + urls.length) % urls.length);
  }

  function handleKeyDown(e: React.KeyboardEvent) {
    if (e.key === "ArrowLeft") {
      e.preventDefault();
      step(-1);
    } else if (e.key === "ArrowRight") {
      e.preventDefault();
      step(1);
    }
  }

  function resetView() {
    setZoom(1);
    setPan({ x: 0, y: 0 });
  }

  // React registers wheel listeners as passive, so preventDefault here would
  // be a no-op — harmless: the page behind is inert and the stage clips.
  function handleWheel(e: React.WheelEvent) {
    const factor = e.deltaY < 0 ? ZOOM_STEP : 1 / ZOOM_STEP;
    setZoom((z) => Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, z * factor)));
  }

  // Panning follows the pointer only while the image is zoomed; at the fit
  // the whole image is visible and a drag would only push it off-center.
  function handlePointerDown(e: React.PointerEvent<HTMLImageElement>) {
    if (zoom === 1) return;
    dragRef.current = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      panX: pan.x,
      panY: pan.y,
    };
    e.currentTarget.setPointerCapture(e.pointerId);
  }

  function handlePointerMove(e: React.PointerEvent<HTMLImageElement>) {
    const drag = dragRef.current;
    if (drag === null || drag.pointerId !== e.pointerId) return;
    setPan({
      x: drag.panX + (e.clientX - drag.startX),
      y: drag.panY + (e.clientY - drag.startY),
    });
  }

  function endDrag(e: React.PointerEvent<HTMLImageElement>) {
    if (dragRef.current?.pointerId === e.pointerId) dragRef.current = null;
  }

  return createPortal(
    <dialog
      ref={ref}
      onClose={(event) => {
        // The close event bubbles, and a portal carries DOM events up the
        // React tree: unhandled, the preview's close would reach the detail
        // dialog's onClose and tear the whole detail view down with it.
        event.stopPropagation();
        onClose();
      }}
      // Light dismiss: a viewport-filling dialog has no outside for the
      // native light-dismiss to catch, so Escape comes from the dialog and
      // the darkened-area click from the stage below.
      {...({ closedby: "any" } as object)}
      aria-label={closeLabel}
      // Two UA dialog rules fight a viewport-filling box: width/height
      // fit-content would make it image-sized in the corner (h-full and
      // w-full override them), and max-width/max-height of
      // calc(100% - 6px - 2em) would shave 38px off the right and bottom
      // (max-w-none and max-h-none remove the cap).
      className="lightbox fixed inset-0 m-0 h-full w-full max-w-none max-h-none overflow-hidden bg-black/70"
      onWheel={handleWheel}
      onKeyDown={handleKeyDown}
    >
      {/* The stage fills the viewport and centers the image, which fits
          within 90% of its height and 85% of its width, aspect kept. The
          stage clips whatever the zoom scales beyond it, so the window can
          never scroll. A click landing on the stage itself — the darkened
          area, never the image or a control — closes the preview only. */}
      <div
        className="grid h-full w-full place-items-center overflow-hidden"
        onClick={(e) => {
          if (e.target === e.currentTarget) onClose();
        }}
      >
        {url !== undefined && (
          <img
            src={url}
            alt=""
            draggable={false}
            onDoubleClick={resetView}
            onPointerDown={handlePointerDown}
            onPointerMove={handlePointerMove}
            onPointerUp={endDrag}
            onPointerCancel={endDrag}
            className="max-h-[90vh] max-w-[85vw] object-contain select-none"
            style={{
              transform: `translate(${pan.x}px, ${pan.y}px) scale(${zoom})`,
              cursor: zoom !== 1 ? "grab" : undefined,
            }}
          />
        )}
      </div>
      <button
        type="button"
        onClick={() => ref.current?.close()}
        aria-label={closeLabel}
        title={closeLabel}
        className="detail-focus absolute top-3 right-3 grid size-8 place-items-center rounded-full border border-line bg-raised text-ink shadow"
      >
        <CloseIcon className="size-4" />
      </button>
      {/* Navigation exists only for a task with more than one image: a
          single image shows neither the buttons nor the counter. */}
      {navigable && (
        <>
          <button
            type="button"
            onClick={() => step(-1)}
            aria-label={prevLabel}
            title={prevLabel}
            className="detail-focus absolute top-1/2 left-3 grid size-9 -translate-y-1/2 place-items-center rounded-full border border-line bg-raised text-ink shadow"
          >
            <ChevronIcon direction="left" className="size-5" />
          </button>
          <button
            type="button"
            onClick={() => step(1)}
            aria-label={nextLabel}
            title={nextLabel}
            className="detail-focus absolute top-1/2 right-3 grid size-9 -translate-y-1/2 place-items-center rounded-full border border-line bg-raised text-ink shadow"
          >
            <ChevronIcon direction="right" className="size-5" />
          </button>
          {/* The counter rides the same theme-token pill as the controls:
              bare ink text would vanish on the darkened overlay in the
              light theme. */}
          <p
            aria-live="polite"
            className="absolute bottom-3 left-1/2 -translate-x-1/2 rounded-full border border-line bg-raised px-2.5 py-0.5 text-xs text-ink shadow-sm"
          >
            {position + 1} / {urls.length}
          </p>
        </>
      )}
    </dialog>,
    document.body,
  );
}