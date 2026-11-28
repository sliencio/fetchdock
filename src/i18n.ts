import en from './locales/en.json';
import zh from './locales/zh-CN.json';
import es from './locales/es.json';
import fr from './locales/fr.json';
import pt from './locales/pt.json';
import ru from './locales/ru.json';
import ja from './locales/ja.json';
import de from './locales/de.json';
import hi from './locales/hi.json';
import ar from './locales/ar.json';

export type Message = keyof typeof en;
const catalogs = { en, 'zh-CN': zh, es, fr, pt, ru, ja, de, hi, ar } satisfies Record<string, Record<Message, string>>;
export type Language = keyof typeof catalogs;
export const languages: Record<Language, string> = {
  en: 'English', 'zh-CN': '简体中文', es: 'Español', fr: 'Français',
  pt: 'Português', ru: 'Русский', ja: '日本語', de: 'Deutsch', hi: 'हिन्दी', ar: 'العربية',
};

function isLanguage(value: string): value is Language {
  return Object.hasOwn(catalogs, value);
}

export function detectLanguage(preferred: readonly string[]): Language {
  for (const candidate of preferred) {
    const primary = candidate.toLowerCase().split(/[-_]/)[0] ?? '';
    if (primary === 'zh') return 'zh-CN';
    if (isLanguage(primary)) return primary;
  }
  return 'en';
}

export let language: Language = 'en';

export function selectLanguage(saved: string | null | undefined) {
  language = saved && isLanguage(saved) ? saved : detectLanguage(navigator.languages);
  document.documentElement.lang = language;
  document.documentElement.dir = language === 'ar' ? 'rtl' : 'ltr';
}

export function t(key: Message, values: Record<string, string | number> = {}): string {
  return (catalogs[language][key] ?? en[key]).replace(/\{(\w+)\}/g, (placeholder, name: string) => {
    const value = values[name];
    return value === undefined ? placeholder : typeof value === 'number'
      ? new Intl.NumberFormat(language).format(value) : value;
  });
}

export function readableError(error: unknown): string {
  const raw = error instanceof Error ? error.message : String(error);
  const divider = raw.indexOf('|');
  const code = divider < 0 ? raw : raw.slice(0, divider);
  const detail = divider < 0 ? '' : raw.slice(divider + 1);
  if (code?.startsWith('error') && Object.hasOwn(en, code)) {
    return detail ? `${t(code as Message)} (${detail})` : t(code as Message);
  }
  return raw;
}
