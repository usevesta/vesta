import { describe, expect, it } from 'vitest'

import { clockFormats, clockParts } from '@/widgets/clock-weather/clock-format'

const AFTERNOON = new Date(2026, 0, 15, 16, 5)
const MORNING = new Date(2026, 0, 15, 7, 5)

describe('clockParts', () => {
  it('keeps 24-hour times whole', () => {
    const { time } = clockFormats('es')
    expect(clockParts(time, AFTERNOON)).toEqual({ time: '16:05' })
    expect(clockParts(time, MORNING)).toEqual({ time: '7:05' })
  })

  it('takes AM/PM out of 12-hour times', () => {
    const { time } = clockFormats('en-US')
    expect(clockParts(time, AFTERNOON)).toEqual({ time: '4:05', period: 'PM' })
    expect(clockParts(time, MORNING)).toEqual({ time: '7:05', period: 'AM' })
  })
})

describe('clockFormats', () => {
  it('gives the weekday and the day in the language', () => {
    const en = clockFormats('en')
    expect(en.weekday.format(AFTERNOON)).toBe('Thursday')
    expect(en.day.format(AFTERNOON)).toBe('January 15')
    const es = clockFormats('es')
    expect(es.weekday.format(AFTERNOON)).toBe('jueves')
    expect(es.day.format(AFTERNOON)).toBe('15 de enero')
  })
})
