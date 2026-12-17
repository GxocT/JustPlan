// The five phase contracts: one fixed dispatch template per phase status,
// keyed by the stored status key (design D3/D5). Execute renders the contract
// of the task's current status through the same placeholder rule as the copy
// command - there is no user-editable dispatch template. The key set mirrors
// the backend's CONTRACT_STATUSES; the Rust pin test holds the same five keys.
// The templates live in the shared JSON source so the Rust automatic
// continuation renders byte-identical prompts (design D1).

import contracts from "./phaseContracts.json";

export const PHASE_CONTRACT_STATUSES = [
  "explore",
  "propose",
  "apply",
  "verify",
  "archive",
] as const;

export type PhaseStatus = (typeof PHASE_CONTRACT_STATUSES)[number];

export const PHASE_CONTRACTS: Record<PhaseStatus, string> = contracts;

// The contract of one status, or undefined when the status carries none:
// dispatch is available only from a phase status (design D4). The backend
// refuses the same set.
export function phaseContract(status: string): string | undefined {
  return (PHASE_CONTRACTS as Record<string, string>)[status];
}
