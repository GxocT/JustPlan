// Ordered palette shared by the rail chip and the project settings dialog.
// The classes stay literal so the Tailwind scanner keeps every entry in the
// build; `colorIndex` is reduced modulo the length for defensive rendering.
export const CHIP_CLASSES = [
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
  "bg-chip-12",
  "bg-chip-13",
  "bg-chip-14",
  "bg-chip-15",
] as const;

export const PALETTE_LEN = CHIP_CLASSES.length;

export function chipClass(colorIndex: number): string {
  return CHIP_CLASSES[colorIndex % PALETTE_LEN];
}
