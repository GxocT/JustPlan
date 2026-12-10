import { useEffect, useRef, useState } from "react";
import { api } from "../api";
import { useT, type Language, type MessageKey } from "../i18n";
import type { AgentConnectionDto, AgentIntegrationDto, McpStatusDto } from "../types";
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

interface SettingsScreenProps {
  language: Language;
  onLanguageChange(language: Language): void;
  databasePath: string;
  // App re-reads every piece of state after a successful database switch.
  onDatabaseLoaded(): void;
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
  onDatabaseLoaded,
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
  const [pendingPath, setPendingPath] = useState<string | null>(null);
  const [pendingValid, setPendingValid] = useState(false);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState("");
  const selection = useRef(0);
  const [mcpStatus, setMcpStatus] = useState<McpStatusDto | null>(null);
  const [portDraft, setPortDraft] = useState("");
  const [portError, setPortError] = useState("");
  const [mcpChangeError, setMcpChangeError] = useState(false);
  const [mcpBusy, setMcpBusy] = useState(false);

  // The MCP state is read fresh every time the screen mounts and rewritten by
  // every mutation, so the section never shows a stale listener state.
  useEffect(() => {
    void api.mcpStatus().then((status) => {
      setMcpStatus(status);
      setPortDraft(String(status.port));
    });
  }, []);

  async function applyMcpChange(change: { enabled?: boolean; port?: number }) {
    setMcpBusy(true);
    setMcpChangeError(false);
    try {
      const next =
        change.port !== undefined
          ? await api.setMcpPort(change.port)
          : await api.setMcpEnabled(change.enabled ?? false);
      setMcpStatus(next);
      setPortDraft(String(next.port));
      setPortError("");
    } catch (error) {
      // Persistence failures surface as Err; the previous setting stays active.
      console.error("mcp change rejected", error);
      setMcpChangeError(true);
    } finally {
      setMcpBusy(false);
    }
  }

  function commitPort() {
    if (mcpStatus === null) return;
    const parsed = Number(portDraft);
    if (
      portDraft.trim() === "" ||
      !Number.isInteger(parsed) ||
      parsed < 1024 ||
      parsed > 65535
    ) {
      // Validation only runs after the interaction, never on load.
      setPortError(t("settings.mcp.portInvalid"));
      setPortDraft(String(mcpStatus.port));
      return;
    }
    if (parsed === mcpStatus.port) return;
    void applyMcpChange({ port: parsed });
  }

  const canLoad =
    pendingPath !== null &&
    pendingValid &&
    pendingPath !== databasePath &&
    !loading;

  async function chooseFile() {
    const selected = await api.pickDatabaseFile();
    if (!selected) return;
    const request = ++selection.current;
    setLoadError("");
    setPendingPath(selected);
    setPendingValid(false);
    // Invalid selections leave Load inactive and show no error dialog.
    const valid = await api.validateDatabase(selected);
    if (selection.current === request) setPendingValid(valid);
  }

  async function handleLoad() {
    if (!canLoad || pendingPath === null) return;
    setLoading(true);
    setLoadError("");
    try {
      await api.loadDatabase(pendingPath);
      setPendingPath(null);
      setPendingValid(false);
      onDatabaseLoaded();
    } catch (error) {
      console.error("database load rejected", error);
      setLoadError(t("settings.general.loadFailed"));
    } finally {
      setLoading(false);
    }
  }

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
                {/* A native switch keeps keyboard and screen-reader semantics,
                    the same pattern the MCP section uses. */}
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

              <fieldset className="min-w-0">
                <legend className="mb-2 text-xs font-medium text-muted">
                  {t("settings.general.database")}
                </legend>
                <label
                  htmlFor="database-path"
                  className="mb-1 block text-xs text-muted"
                >
                  {t("settings.general.currentFile")}
                </label>
                <div className="flex items-center gap-2">
                  <input
                    id="database-path"
                    readOnly
                    value={pendingPath ?? databasePath}
                    aria-describedby="database-hint"
                    className="min-w-0 flex-1 rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
                  />
                  <button
                    type="button"
                    onClick={chooseFile}
                    className="shrink-0 rounded-lg border border-line px-3 py-1.5 text-sm hover:bg-sunken"
                  >
                    {t("settings.general.chooseFile")}
                  </button>
                  <button
                    type="button"
                    disabled={!canLoad}
                    onClick={handleLoad}
                    className="shrink-0 rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-on-accent disabled:cursor-not-allowed disabled:opacity-50"
                  >
                    {loading ? t("settings.general.loading") : t("settings.general.load")}
                  </button>
                </div>
                <p id="database-hint" className="mt-1 text-xs text-muted">
                  {t("settings.general.databaseHint")}
                </p>
                {loadError && (
                  <p role="alert" className="mt-1 text-xs text-danger">
                    {loadError}
                  </p>
                )}
              </fieldset>
            </div>
          </>
        ) : (
          <>
            <h2 className="text-base font-semibold">{t("settings.section.mcp")}</h2>
            <div className="mt-4 flex max-w-xl flex-col gap-6">
              {mcpStatus && (
                <fieldset className="min-w-0" disabled={mcpBusy}>
                  <legend className="mb-2 text-xs font-medium text-muted">
                    {t("settings.mcp.title")}
                  </legend>
                  {/* A native switch keeps keyboard and screen-reader semantics.
                      The `switch` attribute is not in @types/react yet, so it
                      goes in through a spread; latest Chromium supports it.
                      An empty string renders the attribute as present. */}
                  <label className="flex w-fit cursor-pointer items-center gap-3 text-sm">
                    <input
                      type="checkbox"
                      {...{ switch: "" }}
                      checked={mcpStatus.enabled}
                      onChange={(e) =>
                        void applyMcpChange({ enabled: e.target.checked })
                      }
                      className="size-4 accent-accent"
                    />
                    {t("settings.mcp.enable")}
                  </label>

                  {/* The endpoint renders as labelled static text, not an
                      input: the port control sits immediately to its right,
                      vertically centered against the endpoint text, for copying
                      into an agent configuration. The two-column grid keeps
                      both labels aligned on the top row while the endpoint
                      text centers on the port input's height on the second.
                      Manual selection still copies it; port validation, the
                      inline error and the immediate persistence stay as they
                      were. */}
                  <div className="mt-4">
                    <div className="grid grid-cols-[minmax(0,max-content)_max-content] gap-x-3 gap-y-1">
                      <span className="text-xs text-muted">
                        {t("settings.mcp.endpoint")}
                      </span>
                      <label htmlFor="mcp-port" className="text-xs text-muted">
                        {t("settings.mcp.port")}
                      </label>
                      <span id="mcp-endpoint" className="self-center text-sm text-ink">
                        {mcpStatus.endpoint}
                      </span>
                      <input
                        id="mcp-port"
                        type="number"
                        min={1024}
                        max={65535}
                        value={portDraft}
                        aria-invalid={portError !== ""}
                        aria-describedby="mcp-port-hint"
                        onChange={(e) => {
                          setPortDraft(e.target.value);
                          setPortError("");
                        }}
                        onBlur={commitPort}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") e.currentTarget.blur();
                        }}
                        className="w-32 rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
                      />
                    </div>
                    <p id="mcp-port-hint" className="mt-1 text-xs text-muted">
                      {t("settings.mcp.portHint")}
                    </p>
                    {portError && (
                      <p role="alert" className="mt-1 text-xs text-danger">
                        {portError}
                      </p>
                    )}
                  </div>

                  {mcpStatus.error && (
                    <p role="alert" className="mt-2 text-xs text-danger">
                      {mcpStatus.error}
                    </p>
                  )}
                  {mcpChangeError && (
                    <p role="alert" className="mt-2 text-xs text-danger">
                      {t("settings.mcp.changeFailed")}
                    </p>
                  )}
                  <p className="mt-2 text-xs text-muted">{t("settings.mcp.hint")}</p>
                </fieldset>
              )}
              <fieldset className="min-w-0">
                <legend className="mb-2 text-xs font-medium text-muted">
                  {t("settings.integration.title")}
                </legend>
                {/* A native switch keeps keyboard and screen-reader semantics,
                    the same pattern the MCP enable switch uses. Turning it on
                    runs the connection test once, so the indicator reflects
                    reality without an extra activation. */}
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
    </div>
  );
}
