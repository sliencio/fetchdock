const minute = 60_000;
const hour = 60 * minute;
const day = 24 * hour;
const units = [
  ['year', 365 * day],
  ['month', 30 * day],
  ['day', day],
  ['hour', hour],
  ['minute', minute],
] as const;

export function relativeReleaseTime(time: Date, locale: string, now = Date.now()): string {
  const difference = time.getTime() - now;
  const match = units.find(([, milliseconds]) => Math.abs(difference) >= milliseconds);
  if (!match) {
    return new Intl.RelativeTimeFormat(locale, { numeric: 'auto' }).format(0, 'second');
  }
  const [unit, milliseconds] = match;
  return new Intl.RelativeTimeFormat(locale).format(Math.trunc(difference / milliseconds), unit);
}
