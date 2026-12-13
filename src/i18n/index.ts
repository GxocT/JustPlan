import { useSyncExternalStore } from "react";
import { en, type Catalog, type MessageKey } from "./en";
import { ru } from "./ru";

export type Language = "en" | "ru";

const catalogs: Record<Language, Catalog> = { en, ru };

// BCP-47 tags for date formatting; the UI language drives Intl, not the OS.
const LOCALE_TAGS: Record<Language, string> = { en: "en-GB", ru: "ru-RU" };

// Module-level store: no React context, no i18n library. Components subscribe
// through useSyncExternalStore and read the active catalog on every render.
let language: Language = "en";
const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function getSnapshot(): Language {
  return language;
}

export function getLanguage(): Language {
  return language;
}

export function setLanguage(next: Language): void {
  if (next === language) return;
  language = next;
  for (const listener of listeners) listener();
}

// Standalone translation using the active catalog. Components should call
// useT() so they re-render when the language changes.
export function t(key: MessageKey, ...args: string[]): string {
  const entry = catalogs[language][key];
  return typeof entry === "function" ? entry(args[0] ?? "") : entry;
}

// Whether the active catalog defines `key`. Server-driven column label keys
// arrive as plain strings from the database, so the board header guards the
// lookup and falls back to the raw status key. `Object.hasOwn` keeps
// inherited names (like "toString") out.
export function hasMessageKey(key: string): key is MessageKey {
  return Object.hasOwn(catalogs[language], key);
}

export function getLocaleTag(): string {
  return LOCALE_TAGS[language];
}

// Subscribes the calling component to language changes and returns the
// module-level translator, which always reads the current language.
export function useT(): typeof t {
  useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  return t;
}

// For components that also need the BCP-47 tag for Intl formatting.
export function useI18n(): { t: typeof t; localeTag: string; language: Language } {
  const active = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  return { t, localeTag: LOCALE_TAGS[active], language: active };
}

export type { MessageKey, Catalog };
