// The five phase contracts: one fixed dispatch template per phase status,
// keyed by the stored status key (design D3/D5). Execute renders the contract
// of the task's current status through the same placeholder rule as the copy
// command — there is no user-editable dispatch template. The key set mirrors
// the backend's CONTRACT_STATUSES; the Rust pin test holds the same five keys.

export const PHASE_CONTRACT_STATUSES = [
  "explore",
  "propose",
  "apply",
  "verify",
  "archive",
] as const;

export type PhaseStatus = (typeof PHASE_CONTRACT_STATUSES)[number];

// The shared frame of every contract: the task context, the question
// mechanism and the end-of-work protocol. `[status]` carries the stored
// status key, never a localized label.
function contract(
  job: string,
  artifactRule: string,
  endTarget: string,
  endNote = "",
): string {
  return (
    `You are working on JustPlan task [task_id] in project [project_name].\n` +
    `Title: [title]\n` +
    `Description: [description]\n` +
    `Current board status: [status]\n\n` +
    `Phase job: ${job}\n\n` +
    `Artifact rule: ${artifactRule}\n\n` +
    `Rules:\n` +
    `- Ask the user questions only through the JustPlan MCP tool ` +
    "`justplan_ask` — questions go to the user through the task, never " +
    `through the session alone.\n` +
    `- When the work ends, supplement the task's description with the ` +
    `outcome via the JustPlan MCP tool ` +
    "`task_update`, then move the card via the JustPlan MCP tool `task_move`. " +
    `Do not touch any other card.\n` +
    (endNote ? `- ${endNote}\n` : "") +
    `- Move the card to \`${endTarget}\` as the last board action.`
  );
}

export const PHASE_CONTRACTS: Record<PhaseStatus, string> = {
  explore: contract(
    "explore the problem space and shape the change",
    "create the OpenSpec change scaffold and its proposal only, through the " +
      "OpenSpec instructions workflow — no implementation and no other artifacts",
    "propose",
  ),
  propose: contract(
    "complete the change's remaining planning artifacts",
    "complete the remaining OpenSpec change artifacts — design, specs and " +
      "tasks — through the OpenSpec workflow; no implementation",
    "apply",
  ),
  apply: contract(
    "implement the change",
    "implement the change exactly as its artifacts describe — nothing beyond " +
      "the change's scope",
    "verify",
  ),
  verify: contract(
    "verify the implementation against the change artifacts",
    "check the implementation against the change's artifacts; when " +
      "verification fails, the card goes back to `apply` instead of moving on",
    "archive",
    "On verification failure, move the card back to `apply` and stop.",
  ),
  archive: contract(
    "finish the change lifecycle",
    "complete the OpenSpec archive step for the change — the lifecycle ends " +
      "here",
    "done",
    "`done` is the terminal status.",
  ),
};

// The contract of one status, or undefined when the status carries none:
// dispatch is available only from a phase status (design D4). The backend
// refuses the same set.
export function phaseContract(status: string): string | undefined {
  return (PHASE_CONTRACTS as Record<string, string>)[status];
}
