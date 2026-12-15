interface IconProps {
  className?: string;
}

interface PlusIconProps extends IconProps {
  // The mark reads heavier the smaller it renders, so the 14px board control
  // passes a lighter stroke than the default.
  strokeWidth?: number;
}

export function PlusIcon({ className, strokeWidth = 2 }: PlusIconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path
        d="M8 2v12M2 8h12"
        fill="none"
        stroke="currentColor"
        strokeWidth={strokeWidth}
        strokeLinecap="round"
      />
    </svg>
  );
}

export function TrashIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path
        d="M2.5 4.5h11M6.5 4.5V3.2a1.2 1.2 0 0 1 1.2-1.2h0.6a1.2 1.2 0 0 1 1.2 1.2v1.3M4 4.5l.75 8.4a1.6 1.6 0 0 0 1.6 1.5h3.3a1.6 1.6 0 0 0 1.6-1.5L12 4.5M6.6 7v5.4M9.4 7v5.4"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

// Flat, symmetric line gear: eight teeth evenly spaced at 45° around the
// centered hole, stroke in the 1.4-1.6 range of the other icons. The path is
// generated geometry (tip arc, flank, root arc, flank per tooth), so it is
// exactly centered and balanced at any rendered size.
export function GearIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path
        d="M6.63 1.54 A6.6 6.6 0 0 1 9.37 1.54 L9.22 3.46 A4.7 4.7 0 0 1 10.35 3.93 L11.59 2.46 A6.6 6.6 0 0 1 13.54 4.41 L12.07 5.65 A4.7 4.7 0 0 1 12.54 6.78 L14.46 6.63 A6.6 6.6 0 0 1 14.46 9.37 L12.54 9.22 A4.7 4.7 0 0 1 12.07 10.35 L13.54 11.59 A6.6 6.6 0 0 1 11.59 13.54 L10.35 12.07 A4.7 4.7 0 0 1 9.22 12.54 L9.37 14.46 A6.6 6.6 0 0 1 6.63 14.46 L6.78 12.54 A4.7 4.7 0 0 1 5.65 12.07 L4.41 13.54 A6.6 6.6 0 0 1 2.46 11.59 L3.93 10.35 A4.7 4.7 0 0 1 3.46 9.22 L1.54 9.37 A6.6 6.6 0 0 1 1.54 6.63 L3.46 6.78 A4.7 4.7 0 0 1 3.93 5.65 L2.46 4.41 A6.6 6.6 0 0 1 4.41 2.46 L5.65 3.93 A4.7 4.7 0 0 1 6.78 3.46 L6.63 1.54 Z"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.5"
        strokeLinejoin="round"
      />
      <circle cx="8" cy="8" r="2.1" fill="none" stroke="currentColor" strokeWidth="1.5" />
    </svg>
  );
}

export function SunIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <circle cx="8" cy="8" r="3" fill="none" stroke="currentColor" strokeWidth="1.6" />
      <path
        d="M8 1v2M8 13v2M1 8h2M13 8h2M3 3l1.5 1.5M11.5 11.5 13 13M13 3l-1.5 1.5M4.5 11.5 3 13"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
      />
    </svg>
  );
}

export function MoonIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path
        d="M13.5 9.5A6 6 0 0 1 6.5 2.5a6 6 0 1 0 7 7Z"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinejoin="round"
      />
    </svg>
  );
}

// The base path points right; the week strip toggle needs the vertical pair,
// because the strip opens downward and closes upward, and the lightbox
// navigation the horizontal pair.
const CHEVRON_ROTATION = {
  down: "90deg",
  up: "270deg",
  left: "180deg",
  right: "0deg",
} as const;

export function ChevronIcon({
  className,
  direction,
}: IconProps & { direction: keyof typeof CHEVRON_ROTATION }) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true" style={{ rotate: CHEVRON_ROTATION[direction] }}>
      <path d="M6 3l5 5-5 5" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function CloseIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path d="M3 3l10 10M13 3 3 13" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
    </svg>
  );
}

// The agent button's mark: a rounded square with "AI" inside and a "+" badge
// at the top-right corner. The frame is open where the badge mounts, so the
// strokes never overlap. Thin strokes and light letters keep it legible small.
export function AgentIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path
        d="M8.6 4H5A3 3 0 0 0 2 7v4a3 3 0 0 0 3 3h4a3 3 0 0 0 3-3V7.4"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.1"
        strokeLinecap="round"
      />
      <path
        d="M10.9 4h2.2M12 2.9v2.2"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.1"
        strokeLinecap="round"
      />
      <text
        x="7"
        y="11.1"
        textAnchor="middle"
        fontFamily="'Segoe UI',system-ui,sans-serif"
        fontSize="6"
        fontWeight="400"
        fill="currentColor"
      >
        AI
      </text>
    </svg>
  );
}

// The dispatch button's robot: the copy robot's head plus a broadcast
// antenna — ball on a stem with two signal ticks — so the two buttons read
// as copy versus send.
export function AntennaRobotIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <circle
        cx="8"
        cy="2.1"
        r="1.1"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.3"
      />
      <path
        d="M8 3.2v2M4.6 5.2h6.8A1.6 1.6 0 0 1 13 6.8v4.6a1.6 1.6 0 0 1-1.6 1.6H4.6A1.6 1.6 0 0 1 3 11.4V6.8a1.6 1.6 0 0 1 1.6-1.6ZM6.2 8.2v1.4M9.8 8.2v1.4M4.9 3.7 3.7 2.5M11.1 3.7l1.2-1.2"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

export function StopIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <rect
        x="3.5"
        y="3.5"
        width="9"
        height="9"
        rx="1.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
      />
    </svg>
  );
}

export function CheckIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path
        d="M3 8.5 6.5 12 13 4.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

// The click-to-edit block's pencil: a slanted body with the tip split off by
// two short strokes, legible at the block corner's small size.
export function PencilIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path
        d="M10.9 2.6a1.84 1.84 0 0 1 2.6 2.6L5.9 12.8l-3.4.8.8-3.4 7.6-7.6Z"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinejoin="round"
      />
      <path
        d="M9.6 3.9l2.6 2.6"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
      />
    </svg>
  );
}
