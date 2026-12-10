interface IconProps {
  className?: string;
}

export function PlusIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path d="M8 2v12M2 8h12" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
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

export function GearIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path
        d="M8 10.2A2.2 2.2 0 1 0 8 5.8a2.2 2.2 0 0 0 0 4.4Zm6.4-2.2c0 .4 0 .7-.1 1l1.1.9-1.3 2.2-1.4-.6c-.4.3-.9.6-1.4.8l-.3 1.5h-2.4l-.3-1.5c-.5-.2-1-.5-1.4-.8l-1.4.6-1.3-2.2 1.1-.9c-.1-.3-.1-.6-.1-1s0-.7.1-1l-1.1-.9 1.3-2.2 1.4.6c.4-.3.9-.6 1.4-.8L8.3.8h2.4l.3 1.5c.5.2 1 .5 1.4.8l1.4-.6 1.3 2.2-1.1.9c.1.3.1.6.1 1Z"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinejoin="round"
      />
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
// because the strip opens downward and closes upward.
const CHEVRON_ROTATION = { down: "90deg", up: "270deg" } as const;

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

export function RobotIcon({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path
        d="M8 1.4v1.6M4.6 3h6.8A1.6 1.6 0 0 1 13 4.6v5.6a1.6 1.6 0 0 1-1.6 1.6H4.6A1.6 1.6 0 0 1 3 10.2V4.6A1.6 1.6 0 0 1 4.6 3ZM6.2 6.6v1.4M9.8 6.6v1.4"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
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
