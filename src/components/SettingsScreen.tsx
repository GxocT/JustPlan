import { useRef, useState } from "react";
import { api } from "../api";
import { useT, type Language } from "../i18n";
import { cn } from "../utils";

const LANGUAGES: Language[] = ["en", "ru"];

type Section = "general";

interface SettingsScreenProps {
  language: Language;
  onLanguageChange(language: Language): void;
  databasePath: string;
  // App re-reads every piece of state after a successful database switch.
  onDatabaseLoaded(): void;
}

// Application settings replaces the dashboard in the main area; the rail stays
// mounted outside it. Changes persist immediately — there is no global save.
export function SettingsScreen({
  language,
  onLanguageChange,
  databasePath,
  onDatabaseLoaded,
}: SettingsScreenProps) {
  const t = useT();
  const [section, setSection] = useState<Section>("general");
  const [pendingPath, setPendingPath] = useState<string | null>(null);
  const [pendingValid, setPendingValid] = useState(false);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState("");
  const selection = useRef(0);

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
        </ul>
      </nav>

      <section className="min-w-0 flex-1 overflow-y-auto p-4">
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
                className="shrink-0 rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-white disabled:cursor-not-allowed disabled:opacity-50"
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
      </section>
    </div>
  );
}
