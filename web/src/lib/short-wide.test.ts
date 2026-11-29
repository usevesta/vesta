import { describe, expect, it } from 'vitest'

import css from '@/index.css?raw'
import { KEY } from '@/phones/PinPad'

/*
 * The `short-wide` variant (index.css): which screens put the PIN pad
 * beside its explanation, and how big its keys are there. The browser
 * evaluates the media query; this reads it and evaluates it the same way.
 */

/** The variant's max-height in px; `orientation: landscape` is width >= height. */
function shortWideMaxHeight(): number {
  const match = /@custom-variant short-wide \(@media \(orientation: landscape\) and \(max-height: ([\d.]+)rem\)\);/.exec(css)
  if (match?.[1] === undefined) throw new Error('no short-wide variant in index.css')
  return Number(match[1]) * 16
}

function isShortWide(width: number, height: number): boolean {
  return width >= height && height <= shortWideMaxHeight()
}

/** Height in px of a key at a viewport height, from `KEY` (Tailwind: 1 unit = 4 px). */
function keyHeight(width: number, height: number): number {
  const units = (pattern: RegExp) => {
    const found = pattern.exec(KEY)?.[1]
    if (found === undefined) throw new Error(`no ${String(pattern)} in KEY`)
    return Number(found) * 4
  }
  if (!isShortWide(width, height)) return units(/(?:^|\s)h-(\d+)/)
  const tall = /short-wide:\[@media\(min-height:([\d.]+)rem\)\]:h-(\d+)/.exec(KEY)
  if (tall?.[1] !== undefined && tall[2] !== undefined && height >= Number(tall[1]) * 16) return Number(tall[2]) * 4
  return units(/short-wide:h-(\d+)/)
}

describe('short, wide screens (the PIN pad beside its explanation)', () => {
  it.each([
    [1280, 720, 'a wall tablet in landscape, system bars taken'],
    [1024, 600, 'a smaller tablet'],
    [960, 540, 'a small tablet'],
    [1280, 432, 'the same tablet with the on-screen keyboard up'],
    [1024, 768, 'an iPad on its side'],
    [844, 390, 'a phone turned sideways'],
  ])('%i x %i (%s) is short and wide', (width, height) => {
    expect(isShortWide(width, height)).toBe(true)
  })

  it.each([
    [768, 1024, 'a tablet upright'],
    [390, 844, 'a phone'],
    [1920, 1080, 'a computer screen'],
  ])('%i x %i (%s) is not: the pad stays under its explanation', (width, height) => {
    expect(isShortWide(width, height)).toBe(false)
  })

  it.each([
    [1280, 720, 64],
    [1024, 600, 56],
    [960, 540, 56],
    [1280, 432, 56],
    [768, 1024, 64],
    [390, 844, 64],
  ])('keys at %i x %i are %i px, never under 56', (width, height, px) => {
    expect(keyHeight(width, height)).toBe(px)
    expect(keyHeight(width, height)).toBeGreaterThanOrEqual(56)
  })
})
