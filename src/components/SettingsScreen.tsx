import { useRef, useState } from "react";
import { api } from "../api";
import { useT, type Language } from "../i18n";
import { cn } from "../utils";

const LANGUAGES: Language[] = ["en", "ru"];

type Section = "general";

interface SettingsScreenProps {
  language: Language;
  onLanguageChange(language: Language): void;
  databaseDirectory: string;
  // App re-reads every piece of state after a successful database switch.
  onDatabaseLoaded(): void;
}

// Application settings replaces the dashboard in the main area; the rail stays
// mounted outside it. Changes persist immediately — there is no global save.
export function SettingsScreen({
  language,
  onLanguageChange,
  databaseDirectory,
  onDatabaseLoaded,
}: SettingsScreenProps) {
  const t = useT();
  const [section, setSection] = useState<Section>("general");
  const [pendingDirectory, setPendingDirectory] = useState<string | null>(null);
  const [pendingValid, setPendingValid] = useState(false);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState("");
  const selection = useRef(0);

  const canLoad =
    pendingDirectory !== null &&
    pendingValid &&
    pendingDirectory !== databaseDirectory &&
    !loading;

  async function chooseDirectory() {
    const selected = await api.pickDatabaseDirectory();
    if (!selected) return;
    const request = ++selection.current;
    setLoadError("");
    setPendingDirectory(selected);
    setPendingValid(false);
    // Invalid selections leave Load inactive and show no error dialog.
    const valid = await api.validateDatabase(selected);
    if (selection.current === request) setPendingValid(valid);
  }

  async function handleLoad() {
    if (!canLoad || pendingDirectory === null) return;
    setLoading(true);
    setLoadError("");
    try {
      await api.loadDatabase(pendingDirectory);
      setPendingDirectory(null);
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
          <fieldset className="min-w-0">
            <legend className="mb-2 text-xs font-medium text-muted">
              {t("settings.general.language")}
            </legend>
            <div className="flex gap-2">
              {LANGUAGES.map((value) => (
                <label
                  key={value}
                  className={cn(
                    "flex cursor-pointer items-center gap-2 rounded-lg border px-3 py-2 text-sm",
                    language === value
                      ? "border-accent bg-sunken"
                      : "border-line hover:bg-sunken",
                  )}
                >
                  <input
                    type="radio"
                    name="language"
                    value={value}
                    checked={language === value}
                    onChange={() => onLanguageChange(value)}
                    className="accent-accent"
                  />
                  {t(value === "en" ? "settings.language.en" : "settings.language.ru")}
                </label>
              ))}
            </div>
          </fieldset>

          <fieldset className="min-w-0">
            <legend className="mb-2 text-xs font-medium text-muted">
              {t("settings.general.database")}
            </legend>
            <label
              htmlFor="database-directory"
              className="mb-1 block text-xs text-muted"
            >
              {t("settings.general.currentDirectory")}
            </label>
            <div className="flex items-center gap-2">
              <input
                id="database-directory"
                readOnly
                value={pendingDirectory ?? databaseDirectory}
                aria-describedby="database-hint"
                className="min-w-0 flex-1 rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
              />
              <button
                type="button"
                onClick={chooseDirectory}
                className="shrink-0 rounded-lg border border-line px-3 py-1.5 text-sm hover:bg-sunken"
              >
                {t("settings.general.chooseDirectory")}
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
