import { describe, expect, it } from 'vitest'

import type { HomeItem } from '@/editor/model'
import { cleanHomeName, nextStep, previousStep, resumeStep, SETUP_STEPS, stepNumber, thingCount, type SetupFacts } from '@/setup/logic'

const NEW: SetupFacts = { named: false, pinChosen: false, pages: 0 }
const NAMED: SetupFacts = { named: true, pinChosen: false, pages: 0 }
const WITH_PIN: SetupFacts = { named: true, pinChosen: true, pages: 0 }

describe('the first run', () => {
  it('goes welcome, name, PIN, things, screen', () => {
    expect(SETUP_STEPS).toEqual(['welcome', 'name', 'pin', 'things', 'screen'])
    expect(nextStep('welcome')).toBe('name')
    expect(nextStep('screen')).toBeNull()
    expect(previousStep('welcome')).toBeNull()
    expect(previousStep('pin')).toBe('name')
    expect(stepNumber('name')).toEqual({ number: 1, of: 4 })
    expect(stepNumber('screen')).toEqual({ number: 4, of: 4 })
  })

  it('starts at the first step that is not done', () => {
    expect(resumeStep(NEW, null)).toBe('welcome')
    expect(resumeStep(NAMED, null)).toBe('pin')
    expect(resumeStep(WITH_PIN, null)).toBe('things')
    expect(resumeStep({ ...WITH_PIN, pages: 2 }, null)).toBe('screen')
    // Not known whether there is a PIN: ask for it rather than go past it.
    expect(resumeStep({ named: true, pinChosen: null, pages: 3 }, null)).toBe('pin')
  })

  it('comes back to the step this screen was on, never past what is not done', () => {
    expect(resumeStep(WITH_PIN, 'screen')).toBe('screen')
    expect(resumeStep(WITH_PIN, 'welcome')).toBe('welcome')
    expect(resumeStep(WITH_PIN, 'name')).toBe('name')
    // The PIN cannot be skipped by a remembered step, nor can the name.
    expect(resumeStep(NAMED, 'things')).toBe('pin')
    expect(resumeStep(NAMED, 'screen')).toBe('pin')
    expect(resumeStep(NEW, 'pin')).toBe('name')
    expect(resumeStep(NEW, 'welcome')).toBe('welcome')
  })

  it('takes a home name as typed, within the limit', () => {
    expect(cleanHomeName('  Casa  ')).toBe('Casa')
    expect(cleanHomeName('   ')).toBeNull()
    expect(cleanHomeName('a'.repeat(40))).toBe('a'.repeat(40))
    expect(cleanHomeName('a'.repeat(41))).toBeNull()
    // Counted as the home counts: characters, not UTF-16 units.
    expect(cleanHomeName('🏠'.repeat(40))).toBe('🏠'.repeat(40))
  })

  it('counts things, not their parts', () => {
    const item = (target: string): HomeItem => ({ target, name: target, type: 'light', capabilities: ['on_off'] })
    expect(thingCount([])).toBe(0)
    expect(thingCount([item('fan/fan'), item('fan/light'), item('lamp/main')])).toBe(2)
  })
})
