import { describe, expect, it } from 'vitest'

import css from '@/index.css?raw'

/** The body of the first `selector { … }` block in the stylesheet. */
function block(selector: string): string {
  const start = css.indexOf(`${selector} {`)
  if (start < 0) throw new Error(`no ${selector} block`)
  const end = css.indexOf('\n}', start)
  return css.slice(start, end)
}

const PRESETS = [':root', '.dark', ':root[data-theme="glass-dark"]'] as const

describe('theme tokens', () => {
  it('define the contracted-power colors in every preset', () => {
    for (const preset of PRESETS) {
      const body = block(preset)
      for (const token of ['--warning', '--warning-strong']) {
        expect(body, `${preset} ${token}`).toMatch(new RegExp(`${token}: oklch\\(`))
      }
    }
  })

  it('expose them to components as semantic colors', () => {
    const theme = block('@theme inline')
    expect(theme).toContain('--color-warning: var(--warning);')
    expect(theme).toContain('--color-warning-strong: var(--warning-strong);')
  })

  it('define one accent per kind of thing, and expose them', () => {
    const theme = block('@theme inline')
    for (const kind of KINDS) {
      expect(block(':root'), `:root --kind-${kind}`).toMatch(new RegExp(`--kind-${kind}: oklch\\(`))
      expect(block('.dark'), `.dark --kind-${kind}`).toMatch(new RegExp(`--kind-${kind}: oklch\\(`))
      expect(theme).toContain(`--color-kind-${kind}: var(--kind-${kind});`)
    }
    expect(theme).toContain('--color-kind-foreground: var(--kind-foreground);')
  })

  it('give every tone a tile rule, so a tile never ends up without an accent', () => {
    for (const kind of KINDS) {
      expect(css).toContain(`[data-slot="widget"][data-tone="${kind}"] {\n  --primary: var(--kind-${kind});`)
    }
  })
})

const KINDS = ['light', 'climate', 'power', 'cover', 'clean'] as const

/** Opaque `oklch(L C H)` tokens of a block; translucent ones are left out. */
function tokens(selector: string): Record<string, [number, number, number]> {
  const found: Record<string, [number, number, number]> = {}
  for (const match of block(selector).matchAll(/(--[\w-]+): oklch\(([\d.]+) ([\d.]+) ([\d.]+)\);/g)) {
    const [, name, l, c, h] = match
    if (name !== undefined) found[name] = [Number(l), Number(c), Number(h)]
  }
  return found
}

/** Relative luminance (WCAG) of an OKLCH color, clipped to sRGB. */
function luminance([lightness, chroma, hue]: [number, number, number]): number {
  const angle = (hue * Math.PI) / 180
  const a = chroma * Math.cos(angle)
  const b = chroma * Math.sin(angle)
  const l = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3
  const m = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3
  const s = (lightness - 0.0894841775 * a - 1.291485548 * b) ** 3
  const clip = (value: number) => Math.min(1, Math.max(0, value))
  const red = clip(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s)
  const green = clip(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s)
  const blue = clip(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s)
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue
}

function contrast(one: [number, number, number], other: [number, number, number]): number {
  const [low, high] = [luminance(one), luminance(other)].sort((x, y) => x - y) as [number, number]
  return (high + 0.05) / (low + 0.05)
}

describe('theme contrast (WCAG AA)', () => {
  const light = tokens(':root')
  const dark = { ...light, ...tokens('.dark') }
  // Glass is judged on its opaque fallback: the translucent card only gets lighter behind text.
  const glass = {
    ...dark,
    ...tokens(':root[data-theme="glass-dark"]'),
    ...tokens(':root[data-theme="glass-dark"].no-glass'),
  }
  const presets = { light, dark, glass }

  const TEXT_PAIRS = [
    ['--foreground', '--background'],
    ['--card-foreground', '--card'],
    ['--popover-foreground', '--popover'],
    ['--muted-foreground', '--background'],
    ['--muted-foreground', '--card'],
    ['--primary-foreground', '--primary'],
    ['--sidebar-foreground', '--sidebar'],
    ...KINDS.map((kind) => ['--kind-foreground', `--kind-${kind}`]),
  ] as const

  for (const [preset, values] of Object.entries(presets)) {
    it(`${preset}: text reads on its surface (4.5:1)`, () => {
      for (const [text, surface] of TEXT_PAIRS) {
        const a = values[text]
        const b = values[surface]
        expect(a, `${preset} ${text}`).toBeDefined()
        expect(b, `${preset} ${surface}`).toBeDefined()
        if (a === undefined || b === undefined) continue
        expect(contrast(a, b), `${preset}: ${text} on ${surface}`).toBeGreaterThanOrEqual(4.5)
      }
    })

    it(`${preset}: the accent stands out from the tile (3:1)`, () => {
      const accent = values['--primary']
      const card = values['--card']
      expect(accent).toBeDefined()
      expect(card).toBeDefined()
      if (accent === undefined || card === undefined) return
      expect(contrast(accent, card)).toBeGreaterThanOrEqual(3)
    })
  }
})
