/** Dates in plain words, in the language of the screen. */

const DAY_MS = 24 * 60 * 60 * 1_000

/**
 * "Saturday, 23:59" for the coming days, "Saturday 5 December, 23:59"
 * further away: when a guest's visit ends.
 */
export function formatWhen(date: Date, now: Date, language: string): string {
  const soon = Math.abs(date.getTime() - now.getTime()) < 6 * DAY_MS
  return new Intl.DateTimeFormat(language, {
    weekday: 'long',
    ...(soon ? {} : { day: 'numeric', month: 'long' }),
    hour: 'numeric',
    minute: '2-digit',
  }).format(date)
}

/** "5 December": a day some time ago. */
export function formatDay(date: Date, now: Date, language: string): string {
  return new Intl.DateTimeFormat(language, {
    day: 'numeric',
    month: 'long',
    ...(date.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }),
  }).format(date)
}
