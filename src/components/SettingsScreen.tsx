import { useEffect, useRef, useState } from "react";
import { api } from "../api";
import { useT, type Language, type MessageKey } from "../i18n";
import type {
  AgentConnectionDto,
  AgentIntegrationDto,
  McpStatusDto,
  ServerStatusDto,
} from "../types";
import { cn } from "../utils";

const LANGUAGES: Language[] = ["en", "ru"];

// The six machine codes of the connection test, mapped to the catalog. A
// code outside the set would show its raw text; the backend only emits these.
const REASON_LABEL_KEYS: Record<string, MessageKey> = {
  "not-running": "settings.integration.reason.notRunning",
  "invalid-registration": "settings.integration.reason.invalidRegistration",
  unreachable: "settings.integration.reason.unreachable",
  "auth-failed": "settings.integration.reason.authFailed",
  "unsupported-version": "settings.integration.reason.unsupportedVersion",
  "service-rejected": "settings.integration.reason.serviceRejected",
};

type Section = "general" | "mcp";
// The Server group's confirmation-gated actions: install the service
// (portable mode), uninstall it (service mode), resolve the update-required
// state (either mode).
type ServerAction = "install" | "uninstall" | "update";

interface SettingsScreenProps {
  language: Language;
  onLanguageChange(language: Language): void;
  // The server's data path for the Server group's read-only display; empty
  // until the first successful load.
  databasePath: string;
  // The server connection snapshot (design D7): the Server group renders the
  // deployment mode, the unavailable state and the update-required state
  // from it.
  serverStatus: ServerStatusDto | null;
  clampEnabled: boolean;
  clampLines: number;
  onClampChange(enabled: boolean, lines: number): void;
  agentPrompt: string;
  onAgentPromptChange(value: string): void;
  agentDispatchPrompt: string;
  onAgentDispatchPromptChange(value: string): void;
  // The Agent Integration group: the stored preference pair, the most recent
  // connection test result and its busy state, owned by App so the board
  // gating reads the same source.
  integration: AgentIntegrationDto;
  connection: AgentConnectionDto | null;
  testing: boolean;
  onIntegrationToggle(enabled: boolean): void;
  onProviderChange(provider: string): void;
  onTestConnection(): void;
}

// Application settings replaces the dashboard in the main area; the rail stays
// mounted outside it. Changes persist immediately — there is no global save.
export function SettingsScreen({
  language,
  onLanguageChange,
  databasePath,
  serverStatus,
  clampEnabled,
  clampLines,
  onClampChange,
  agentPrompt,
  onAgentPromptChange,
  agentDispatchPrompt,
  onAgentDispatchPromptChange,
  integration,
  connection,
  testing,
  onIntegrationToggle,
  onProviderChange,
  onTestConnection,
}: SettingsScreenProps) {
  const t = useT();
  const [section, setSection] = useState<Section>("general");
  const [mcpStatus, setMcpStatus] = useState<McpStatusDto | null>(null);
  // The client's own version, read once: the update-required state compares
  // it with the server-reported version (design D11).
  const [clientVersion, setClientVersion] = useState<string | null>(null);
  // The Server group's confirmation-gated actions: which dialog is armed
  // (null = none), the uninstall data question's answer and the last seam
  // error. A declined prompt disarms without ever reaching the seam, so the
  // client stays connected (spec: nothing changes).
  const [serverAction, setServerAction] = useState<ServerAction | null>(null);
  const [returnData, setReturnData] = useState(true);
  const [serverActionError, setServerActionError] = useState("");
  const installRef = useRef<HTMLDialogElement>(null);
  const uninstallRef = useRef<HTMLDialogElement>(null);
  const updateRef = useRef<HTMLDialogElement>(null);

  // Each confirmation dialog opens itself when its action is armed; Cancel
  // or Escape disarms without acting.
  useEffect(() => {
    if (serverAction === "install") installRef.current?.showModal();
    else if (serverAction === "uninstall") uninstallRef.current?.showModal();
    else if (serverAction === "update") updateRef.current?.showModal();
  }, [serverAction]);

  // The seam call behind a confirmed action: the backend launches the
  // elevated one-shot and reports the prompt's answer (design D10); the
  // install and the uninstall then wait for the one-shot's outcome — the
  // service registered and serving, the registration gone — and bring the
  // server back up where the deployment ends. A failure shows in the group.
  async function runSeam(promise: Promise<void>) {
    setServerActionError("");
    try {
      await promise;
    } catch (error) {
      console.error("server action rejected", error);
      setServerActionError(String(error));
    }
  }

  function confirmInstall() {
    setServerAction(null);
    void runSeam(api.installService());
  }

  function confirmUninstall() {
    setServerAction(null);
    void runSeam(api.uninstallService(returnData));
  }

  function confirmUpdate() {
    setServerAction(null);
    void runSeam(api.updateServer());
  }

  // The MCP state and the client version are read fresh every time the
  // screen mounts, so the sections never show a stale server state.
  useEffect(() => {
    void api.mcpStatus().then(setMcpStatus);
    void api.clientVersion().then(setClientVersion);
  }, []);

  // The update-required state: the client and the server versions differ
  // (design D11). Only meaningful while the server answers — the version is
  // part of the connection snapshot.
  const updateRequired =
    serverStatus !== null &&
    serverStatus.connected &&
    serverStatus.version !== null &&
    clientVersion !== null &&
    serverStatus.version !== clientVersion;

  // The connection indicator: off, testing and no-result share the neutral
  // dot, success the green one, failure the red one — the task-card dot's
  // tones. The label carries the meaning; the dot is decorative.
  const indicator = (() => {
    if (testing) {
      return {
        dot: "bg-muted",
        label: t("settings.integration.testing"),
        tone: "text-muted",
      };
    }
    if (!integration.enabled) {
      return {
        dot: "bg-muted",
        label: t("settings.integration.off"),
        tone: "text-muted",
      };
    }
    if (connection?.ok) {
      return {
        dot: "bg-success",
        label: t("settings.integration.connected", connection.version ?? ""),
        tone: "text-muted",
      };
    }
    if (connection) {
      const reasonKey = REASON_LABEL_KEYS[connection.reason ?? ""];
      return {
        dot: "bg-danger",
        label: reasonKey
          ? t(reasonKey, connection.version ?? "")
          : connection.reason ?? "",
        tone: "text-danger",
      };
    }
    // Enabled with no result: no test is running and none has a result —
    // the test command itself was rejected, or a result has not arrived.
    // A neutral no-result state, never a false "Testing…" (spec).
    return {
      dot: "bg-muted",
      label: t("settings.integration.noResult"),
      tone: "text-muted",
    };
  })();

  return (
    <div className="flex min-h-0 flex-1">
      <nav
        aria-label={t("settings.sectionsLabel")}
        className="flex w-52 shrink-0 flex-col gap-3 border-r border-line p-3"
      >
        <h1 className="px-2 text-base font-semibold">{t("settings.title")}</h1>
        <ul>
          <li>
            <button
              type="button"
              aria-current={section === "general" ? "page" : undefined}
              onClick={() => setSection("general")}
              className={cn(
                "w-full rounded-lg px-2 py-1.5 text-left text-sm",
                section === "general" ? "bg-sunken font-medium" : "hover:bg-sunken",
              )}
            >
              {t("settings.section.general")}
            </button>
          </li>
          <li>
            <button
              type="button"
              aria-current={section === "mcp" ? "page" : undefined}
              onClick={() => setSection("mcp")}
              className={cn(
                "w-full rounded-lg px-2 py-1.5 text-left text-sm",
                section === "mcp" ? "bg-sunken font-medium" : "hover:bg-sunken",
              )}
            >
              {t("settings.section.mcp")}
            </button>
          </li>
        </ul>
      </nav>

      <section className="min-w-0 flex-1 overflow-y-auto p-4">
        {section === "general" ? (
          <>
            <h2 className="text-base font-semibold">{t("settings.section.general")}</h2>
            <div className="mt-4 flex max-w-xl flex-col gap-6">
              <div className="min-w-0">
                <label
                  htmlFor="settings-language"
                  className="mb-2 block text-xs font-medium text-muted"
                >
                  {t("settings.general.language")}
                </label>
                {/* A select keeps the control compact as the language list grows. */}
                <select
                  id="settings-language"
                  value={language}
                  onChange={(e) => onLanguageChange(e.target.value as Language)}
                  className="select-base w-56 cursor-pointer rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
                >
                  {LANGUAGES.map((value) => (
                    <option key={value} value={value}>
                      {t(value === "en" ? "settings.language.en" : "settings.language.ru")}
                    </option>
                  ))}
                </select>
              </div>

              <div className="min-w-0">
                {/* A native switch keeps keyboard and screen-reader
                    semantics, the pattern the Agent Integration switch
                    uses. */}
                <label className="flex w-fit cursor-pointer items-center gap-3 text-sm">
                  <input
                    type="checkbox"
                    {...{ switch: "" }}
                    checked={clampEnabled}
                    onChange={(e) => onClampChange(e.target.checked, clampLines)}
                    className="size-4 accent-accent"
                  />
                  {t("settings.general.clampEnabled")}
                </label>
                <div className="mt-3 flex items-center gap-3">
                  <label htmlFor="settings-clamp-lines" className="text-xs text-muted">
                    {t("settings.general.clampLines")}
                  </label>
                  {/* Native range: even steps only, native keyboard and pointer. */}
                  <input
                    id="settings-clamp-lines"
                    type="range"
                    min={2}
                    max={16}
                    step={2}
                    value={clampLines}
                    aria-valuetext={t("settings.general.clampUnit", String(clampLines))}
                    onChange={(e) => onClampChange(clampEnabled, Number(e.target.value))}
                    className="clamp-slider w-56"
                  />
                  {/* The readout carries the value in ordinary DOM content. */}
                  <span className="text-sm text-ink tabular-nums">
                    {t("settings.general.clampUnit", String(clampLines))}
                  </span>
                </div>
              </div>

              {serverStatus && (
                <fieldset className="min-w-0">
                  <legend className="mb-2 text-xs font-medium text-muted">
                    {t("settings.server.title")}
                  </legend>
                  {/* Deployment mode and data path are read-only: the mode
                      comes from how the server is deployed, the path from
                      the server's configuration (design D14) — neither is a
                      client control. The path shows only while the server
                      answers; the unavailable state reflects the rest. */}
                  <span className="block text-xs text-muted">
                    {t("settings.server.mode")}
                  </span>
                  <span className="block text-sm text-ink">
                    {serverStatus.mode === "service"
                      ? t("settings.server.modeService")
                      : t("settings.server.modePortable")}
                  </span>
                  {serverStatus.connected && databasePath !== "" && (
                    <>
                      <span className="mt-3 block text-xs text-muted">
                        {t("settings.server.dataPath")}
                      </span>
                      <span className="block text-sm text-ink">{databasePath}</span>
                    </>
                  )}
                  {!serverStatus.connected && (
                    <span role="status" className="mt-3 flex items-center gap-1.5">
                      <span
                        aria-hidden="true"
                        className="size-1.5 shrink-0 rounded-full bg-danger"
                      />
                      <span className="text-xs text-danger">
                        {t("server.unavailable")}
                      </span>
                    </span>
                  )}
                  {updateRequired && (
                    <>
                      <span role="status" className="mt-3 block text-xs text-danger">
                        {t("settings.server.updateRequired")}
                      </span>
                      {/* The resolving action for the current mode (design
                          D11), confirmation-gated like the mode actions. */}
                      <div className="mt-2">
                        <button
                          type="button"
                          onClick={() => setServerAction("update")}
                          className="rounded-lg border border-line px-3 py-1.5 text-sm hover:bg-sunken"
                        >
                          {t("settings.server.updateAction")}
                        </button>
                      </div>
                    </>
                  )}
                  {serverActionError && (
                    <p role="alert" className="mt-3 text-xs text-danger">
                      {serverActionError}
                    </p>
                  )}
                  {/* The mode's action: install in portable mode, uninstall
                      in service mode. No control stops or restarts the
                      server (design D14); both are confirmation-gated — the
                      elevated mechanics come with the installer tasks
                      (6.2–6.4). */}
                  <div className="mt-3">
                    <button
                      type="button"
                      onClick={() =>
                        setServerAction(
                          serverStatus.mode === "service" ? "uninstall" : "install",
                        )
                      }
                      className="rounded-lg border border-line px-3 py-1.5 text-sm hover:bg-sunken"
                    >
                      {serverStatus.mode === "service"
                        ? t("settings.server.uninstallService")
                        : t("settings.server.installService")}
                    </button>
                  </div>
                </fieldset>
              )}
            </div>
          </>
        ) : (
          <>
            <h2 className="text-base font-semibold">{t("settings.section.mcp")}</h2>
            <div className="mt-4 flex max-w-xl flex-col gap-6">
              {mcpStatus && (
                <fieldset className="min-w-0">
                  <legend className="mb-2 text-xs font-medium text-muted">
                    {t("settings.mcp.title")}
                  </legend>
                  {/* The endpoint renders as labelled static text for
                      copying into an agent configuration: the port and the
                      token are server configuration, not client settings
                      (design D14), so the section offers no enable switch
                      and no port control. */}
                  <span className="block text-xs text-muted">
                    {t("settings.mcp.endpoint")}
                  </span>
                  <span id="mcp-endpoint" className="block text-sm text-ink">
                    {mcpStatus.endpoint}
                  </span>
                  {/* The server-reported running state: the liveness
                      probe's answer, read fresh when the screen mounts.
                      The dot is decorative; the label carries the meaning,
                      and the polite status region announces a change. */}
                  <span role="status" className="mt-3 flex items-center gap-1.5">
                    <span
                      aria-hidden="true"
                      className={cn(
                        "size-1.5 shrink-0 rounded-full",
                        mcpStatus.running ? "bg-success" : "bg-danger",
                      )}
                    />
                    <span
                      className={cn(
                        "text-xs",
                        mcpStatus.running ? "text-muted" : "text-danger",
                      )}
                    >
                      {mcpStatus.running
                        ? t("settings.mcp.running")
                        : t("server.unavailable")}
                    </span>
                  </span>
                  {mcpStatus.error && (
                    <p role="alert" className="mt-2 text-xs text-danger">
                      {mcpStatus.error}
                    </p>
                  )}
                  <p className="mt-2 text-xs text-muted">{t("settings.mcp.hint")}</p>
                </fieldset>
              )}
              <fieldset className="min-w-0">
                <legend className="mb-2 text-xs font-medium text-muted">
                  {t("settings.integration.title")}
                </legend>
                {/* A native switch keeps keyboard and screen-reader
                    semantics. Turning it on runs the connection test once,
                    so the indicator reflects reality without an extra
                    activation. */}
                <label className="flex w-fit cursor-pointer items-center gap-3 text-sm">
                  <input
                    type="checkbox"
                    {...{ switch: "" }}
                    checked={integration.enabled}
                    onChange={(e) => onIntegrationToggle(e.target.checked)}
                    className="size-4 accent-accent"
                  />
                  {t("settings.integration.enable")}
                </label>

                <div className="mt-4">
                  <label
                    htmlFor="agent-provider"
                    className="mb-1 block text-xs text-muted"
                  >
                    {t("settings.integration.provider")}
                  </label>
                  <div className="flex items-center gap-2">
                    {/* Native select: exactly the implemented providers —
                        OpenCode only at present. */}
                    <select
                      id="agent-provider"
                      value={integration.provider}
                      onChange={(e) => onProviderChange(e.target.value)}
                      className="select-base w-44 cursor-pointer rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
                    >
                      <option value="opencode">
                        {t("settings.integration.providerOpenCode")}
                      </option>
                    </select>
                    <button
                      type="button"
                      disabled={testing}
                      onClick={onTestConnection}
                      className="shrink-0 rounded-lg border border-line px-3 py-1.5 text-sm hover:bg-sunken disabled:cursor-not-allowed disabled:opacity-50"
                    >
                      {t("settings.integration.connect")}
                    </button>
                    {/* The status indicator mirrors the card dot: green with
                        the version when connected, red with the failure
                        reason, neutral while testing or off. */}
                    <span role="status" className="flex items-center gap-1.5">
                      <span
                        aria-hidden="true"
                        className={cn("size-1.5 shrink-0 rounded-full", indicator.dot)}
                      />
                      <span className={cn("text-xs", indicator.tone)}>
                        {indicator.label}
                      </span>
                    </span>
                  </div>
                </div>
              </fieldset>
              <div className="min-w-0">
                <label
                  htmlFor="agent-prompt-template"
                  className="mb-2 block text-xs font-medium text-muted"
                >
                  {t("settings.mcp.promptLabel")}
                </label>
                {/* The template is user data: every change persists immediately
                    (no save action) and the rendered command is never localized. */}
                <textarea
                  id="agent-prompt-template"
                  value={agentPrompt}
                  aria-describedby="agent-prompt-hint"
                  onChange={(e) => onAgentPromptChange(e.target.value)}
                  className="w-full resize-y rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
                />
                <p id="agent-prompt-hint" className="mt-1 text-xs text-muted">
                  {t("settings.mcp.promptHint")}
                </p>
              </div>
              <div className="min-w-0">
                <label
                  htmlFor="agent-dispatch-prompt"
                  className="mb-2 block text-xs font-medium text-muted"
                >
                  {t("settings.mcp.dispatchPromptLabel")}
                </label>
                {/* The dispatch template persists immediately like the copy
                    template; the card's dispatch button renders from it.
                    rows={4}: the default height shows exactly four whole
                    lines — the Chromium default clipped mid-glyph. */}
                <textarea
                  id="agent-dispatch-prompt"
                  rows={4}
                  value={agentDispatchPrompt}
                  aria-describedby="agent-dispatch-prompt-hint"
                  onChange={(e) => onAgentDispatchPromptChange(e.target.value)}
                  className="w-full resize-y rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
                />
                <p id="agent-dispatch-prompt-hint" className="mt-1 text-xs text-muted">
                  {t("settings.mcp.dispatchPromptHint")}
                </p>
              </div>
            </div>
          </>
        )}
      </section>

      {/* The Server group's confirmation dialogs. Each mounts when its
          action is armed and the effect above opens it; a confirmed action
          disarms and calls the seam, Cancel or Escape disarms without
          acting. The uninstall dialog asks the data question before any
          elevation (design D10). */}
      {serverAction === "install" && (
        <dialog
          ref={installRef}
          aria-labelledby="install-dialog-title"
          onClose={() => setServerAction(null)}
          className="m-auto w-96 rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
        >
          <h2 id="install-dialog-title" className="mb-2 text-base font-semibold">
            {t("dialog.installService.title")}
          </h2>
          <p className="text-sm text-muted">{t("dialog.installService.body")}</p>
          <div className="mt-4 flex justify-end gap-2">
            <button
              type="button"
              autoFocus
              onClick={() => setServerAction(null)}
              className="rounded-lg border border-line px-3 py-1.5 text-sm"
            >
              {t("dialog.action.cancel")}
            </button>
            <button
              type="button"
              onClick={confirmInstall}
              className="rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-on-accent"
            >
              {t("dialog.installService.confirm")}
            </button>
          </div>
        </dialog>
      )}
      {serverAction === "uninstall" && (
        <dialog
          ref={uninstallRef}
          aria-labelledby="uninstall-dialog-title"
          onClose={() => setServerAction(null)}
          className="m-auto w-96 rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
        >
          <h2 id="uninstall-dialog-title" className="mb-2 text-base font-semibold">
            {t("dialog.uninstallService.title")}
          </h2>
          <p className="text-sm text-muted">{t("dialog.uninstallService.body")}</p>
          {/* The data question is asked before any elevation: the choice
              decides where the database ends up (design D10). */}
          <fieldset className="mt-3">
            <legend className="text-xs font-medium text-muted">
              {t("dialog.uninstallService.dataQuestion")}
            </legend>
            <label className="mt-2 flex cursor-pointer items-center gap-2 text-sm">
              <input
                type="radio"
                name="uninstall-data"
                checked={returnData}
                onChange={() => setReturnData(true)}
                className="size-4 accent-accent"
              />
              {t("dialog.uninstallService.returnData")}
            </label>
            <label className="mt-1 flex cursor-pointer items-center gap-2 text-sm">
              <input
                type="radio"
                name="uninstall-data"
                checked={!returnData}
                onChange={() => setReturnData(false)}
                className="size-4 accent-accent"
              />
              {t("dialog.uninstallService.keepData")}
            </label>
          </fieldset>
          <div className="mt-4 flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setServerAction(null)}
              className="rounded-lg border border-line px-3 py-1.5 text-sm"
            >
              {t("dialog.action.cancel")}
            </button>
            <button
              type="button"
              onClick={confirmUninstall}
              className="rounded-lg bg-danger px-3 py-1.5 text-sm font-medium text-white"
            >
              {t("dialog.uninstallService.confirm")}
            </button>
          </div>
        </dialog>
      )}
      {serverAction === "update" && (
        <dialog
          ref={updateRef}
          aria-labelledby="update-dialog-title"
          onClose={() => setServerAction(null)}
          className="m-auto w-96 rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
        >
          <h2 id="update-dialog-title" className="mb-2 text-base font-semibold">
            {t("dialog.updateServer.title")}
          </h2>
          <p className="text-sm text-muted">
            {serverStatus?.mode === "service"
              ? t("dialog.updateServer.bodyService")
              : t("dialog.updateServer.bodyPortable")}
          </p>
          <div className="mt-4 flex justify-end gap-2">
            <button
              type="button"
              autoFocus
              onClick={() => setServerAction(null)}
              className="rounded-lg border border-line px-3 py-1.5 text-sm"
            >
              {t("dialog.action.cancel")}
            </button>
            <button
              type="button"
              onClick={confirmUpdate}
              className="rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-on-accent"
            >
              {t("dialog.updateServer.confirm")}
            </button>
          </div>
        </dialog>
      )}
    </div>
  );
}
