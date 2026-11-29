/** A time split for big clocks: the digits, and "AM"/"PM" where the language uses them. */
export interface ClockParts {
  readonly time: string
  readonly period?: string
}

/** `format` must show hours and minutes; the day period is taken out so it can be set smaller. */
export function clockParts(format: Intl.DateTimeFormat, date: Date): ClockParts {
  let time = ''
  let period: string | undefined
  for (const part of format.formatToParts(date)) {
    if (part.type === 'dayPeriod') period = part.value
    else time += part.value
  }
  return period === undefined ? { time: time.trim() } : { time: time.trim(), period }
}

export interface ClockFormats {
  readonly time: Intl.DateTimeFormat
  readonly weekday: Intl.DateTimeFormat
  readonly day: Intl.DateTimeFormat
}

/** The formats a clock needs in `language`: "16:05" / "4:05 PM", "Saturday", "28 November". */
export function clockFormats(language: string): ClockFormats {
  return {
    time: new Intl.DateTimeFormat(language, { hour: 'numeric', minute: '2-digit' }),
    weekday: new Intl.DateTimeFormat(language, { weekday: 'long' }),
    day: new Intl.DateTimeFormat(language, { day: 'numeric', month: 'long' }),
  }
}
