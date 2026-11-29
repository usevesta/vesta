import { describe, expect, it } from 'vitest'

import css from '@/index.css?raw'
import { NIGHT_DIM } from '@/live/kiosk/ambient'

/** The body of the first `selector { … }` block in the stylesheet. */
function block(selector: string): string {
  const start = css.indexOf(`${selector} {`)
  if (start < 0) throw new Error(`no ${selector} block`)
  const end = css.indexOf('\n}', start)
  return css.slice(start, end)
}

const PRESETS = [':root', '.dark', ':root[data-theme="glass-dark"]'] as const

const KINDS = ['light', 'climate', 'power', 'cover', 'clean'] as const

/**
 * Every accent a tile draws with: one per kind, and `--primary` for tiles
 * without a kind (a scene button, the clock).
 */
const TILE_ACCENTS = [...KINDS.map((kind) => `--kind-${kind}`), '--primary'] as const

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

  it('only tint tiles with color-mix() where the engine has it', () => {
    // Outside `@supports`, a custom property set to color-mix() on an older
    // engine leaves tracks and quiet buttons with no color at all.
    const supported = css.indexOf('@supports (color: color-mix(in oklch, red, red)) {')
    expect(supported).toBeGreaterThan(0)
    const tiles = css.slice(css.indexOf('[data-slot="widget"][data-tone="light"]'), supported)
    expect(tiles).not.toMatch(/--[\w-]+: color-mix\(/)
  })
})

// --- Colors ------------------------------------------------------------------

interface Oklch {
  readonly l: number
  readonly c: number
  readonly h: number
  /** 1: opaque. */
  readonly alpha: number
}

/** Linear sRGB, each channel 0–1. */
type Rgb = readonly [number, number, number]

/** Every `oklch(L C H)` and `oklch(L C H / A%)` token of a block. */
function tokens(selector: string): Record<string, Oklch> {
  const found: Record<string, Oklch> = {}
  const pattern = /(--[\w-]+): oklch\(([\d.]+) ([\d.]+) ([\d.]+)(?: \/ ([\d.]+)(%?))?\);/g
  for (const [, name, l, c, h, alpha, percent] of block(selector).matchAll(pattern)) {
    if (name === undefined) continue
    const a = alpha === undefined ? 1 : Number(alpha) / (percent === '%' ? 100 : 1)
    found[name] = { l: Number(l), c: Number(c), h: Number(h), alpha: a }
  }
  return found
}

/** An OKLCH color in linear sRGB, clipped to the sRGB gamut. Alpha is ignored. */
function toRgb({ l: lightness, c: chroma, h: hue }: Oklch): Rgb {
  const angle = (hue * Math.PI) / 180
  const a = chroma * Math.cos(angle)
  const b = chroma * Math.sin(angle)
  const l = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3
  const m = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3
  const s = (lightness - 0.0894841775 * a - 1.291485548 * b) ** 3
  const clip = (value: number) => Math.min(1, Math.max(0, value))
  return [
    clip(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
    clip(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
    clip(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s),
  ]
}

const encode = (value: number) => (value <= 0.0031308 ? 12.92 * value : 1.055 * value ** (1 / 2.4) - 0.055)
const decode = (value: number) => (value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4)

/**
 * What the screen shows for `color` drawn over `under`: browsers blend a
 * translucent color with what is behind it in (gamma-encoded) sRGB.
 */
function over(color: Oklch, under: Rgb): Rgb {
  const top = toRgb(color)
  const blend = (channel: 0 | 1 | 2) =>
    decode(color.alpha * encode(top[channel]) + (1 - color.alpha) * encode(under[channel]))
  return [blend(0), blend(1), blend(2)]
}

/** `color-mix(in oklch, a, b <amount>)` of two opaque colors (hue along the shorter arc). */
function mix(a: Oklch, b: Oklch, amount: number): Oklch {
  let turn = b.h - a.h
  if (turn > 180) turn -= 360
  if (turn < -180) turn += 360
  return {
    l: a.l + (b.l - a.l) * amount,
    c: a.c + (b.c - a.c) * amount,
    h: a.h + turn * amount,
    alpha: 1,
  }
}

/** `color-mix(in oklch, color <amount>, transparent)`: the same color, see-through. */
function seeThrough(color: Oklch, amount: number): Oklch {
  return { ...color, alpha: color.alpha * amount }
}

/** Relative luminance (WCAG). */
function luminance([red, green, blue]: Rgb): number {
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue
}

function contrast(one: Rgb, other: Rgb): number {
  const [low, high] = [luminance(one), luminance(other)].sort((x, y) => x - y) as [number, number]
  return (high + 0.05) / (low + 0.05)
}

/** Distance in OKLab: how far apart two colors look. */
function distance(one: Oklch, other: Oklch): number {
  const lab = ({ l, c, h }: Oklch) => [l, c * Math.cos((h * Math.PI) / 180), c * Math.sin((h * Math.PI) / 180)]
  const [l1 = 0, a1 = 0, b1 = 0] = lab(one)
  const [l2 = 0, a2 = 0, b2 = 0] = lab(other)
  return Math.hypot(l1 - l2, a1 - a2, b1 - b2)
}

const BLACK: Rgb = [0, 0, 0]

// --- Presets -----------------------------------------------------------------

const light = tokens(':root')
const dark = { ...light, ...tokens('.dark') }
// Glass is judged on its opaque fallback: the translucent card only gets lighter behind text.
const glass = {
  ...dark,
  ...tokens(':root[data-theme="glass-dark"]'),
  ...tokens(':root[data-theme="glass-dark"].no-glass'),
}
const presets = { light, dark, glass }

/** The token, failing the test when the preset lacks it. */
function get(values: Record<string, Oklch>, name: string): Oklch {
  const value = values[name]
  if (value === undefined) throw new Error(`no ${name}`)
  return value
}

/** A surface things are drawn on: an opaque token (or a translucent one over the page). */
function surface(values: Record<string, Oklch>, name: string): Rgb {
  return over(get(values, name), over(get(values, '--background'), BLACK))
}

/**
 * Where a lit tile's controls sit (see "Tiles" in index.css): the card
 * tinted with the kind, its top corner tinted more, and a slider's track.
 */
function litTile(values: Record<string, Oklch>, accent: Oklch) {
  const tinted = mix(get(values, '--card'), accent, 0.12)
  const body = over(tinted, BLACK)
  return {
    body,
    corner: over(seeThrough(accent, 0.15), body),
    track: over(seeThrough(get(values, '--foreground'), 0.1), body),
  }
}

describe('theme contrast (WCAG AA)', () => {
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
      for (const [text, under] of TEXT_PAIRS) {
        const ground = surface(values, under)
        expect(contrast(over(get(values, text), ground), ground), `${preset}: ${text} on ${under}`).toBeGreaterThanOrEqual(
          4.5,
        )
      }
    })

    it(`${preset}: the accent stands out from the tile (3:1)`, () => {
      const card = surface(values, '--card')
      expect(contrast(over(get(values, '--primary'), card), card)).toBeGreaterThanOrEqual(3)
    })

    it(`${preset}: every tile accent stands out where it is drawn (3:1)`, () => {
      // A slider's fill, a checked switch, the vacuum's bar, a running
      // scene's icon: on the card, on the lit tile (also its most tinted
      // corner) and against a slider's track.
      const card = surface(values, '--card')
      for (const name of TILE_ACCENTS) {
        const accent = get(values, name)
        const shown = over(accent, BLACK)
        const tile = litTile(values, accent)
        expect(contrast(shown, card), `${preset}: ${name} on the card`).toBeGreaterThanOrEqual(3)
        expect(contrast(shown, tile.body), `${preset}: ${name} on its lit tile`).toBeGreaterThanOrEqual(3)
        expect(contrast(shown, tile.corner), `${preset}: ${name} in the lit tile's corner`).toBeGreaterThanOrEqual(3)
        expect(contrast(shown, tile.track), `${preset}: ${name} against a slider's track`).toBeGreaterThanOrEqual(3)
      }
    })

    it(`${preset}: kinds stay apart from each other`, () => {
      // As far apart as the dark preset's closest pair (climate and clean) at least.
      for (const [index, kind] of KINDS.entries()) {
        for (const other of KINDS.slice(index + 1)) {
          const apart = distance(get(values, `--kind-${kind}`), get(values, `--kind-${other}`))
          expect(apart, `${preset}: ${kind} and ${other}`).toBeGreaterThanOrEqual(0.06)
        }
      }
    })

    it(`${preset}: the focus ring stands out wherever focus can be (3:1)`, () => {
      const ring = get(values, '--ring')
      const grounds: [string, Rgb][] = [
        ['--background', surface(values, '--background')],
        ['--card', surface(values, '--card')],
        ['--popover', surface(values, '--popover')],
        ['--sidebar', surface(values, '--sidebar')],
        ...TILE_ACCENTS.map((name): [string, Rgb] => [`a tile lit with ${name}`, litTile(values, get(values, name)).body]),
      ]
      for (const [name, ground] of grounds) {
        expect(contrast(over(ring, ground), ground), `${preset}: --ring on ${name}`).toBeGreaterThanOrEqual(3)
      }
    })
  }

  it('components draw the focus ring at full strength', () => {
    // `ring-ring/50` halves the ring that the checks above measured.
    const sources = import.meta.glob<string>('/src/**/*.tsx', { query: '?raw', import: 'default', eager: true })
    expect(Object.keys(sources).length).toBeGreaterThan(20)
    for (const [path, source] of Object.entries(sources)) {
      expect(source, path).not.toMatch(/(?:ring|outline)-(?:sidebar-)?ring\/\d+/)
    }
    expect(css).not.toMatch(/outline-ring\/\d+/)
  })

  it('the screensaver is opaque, and its words read at night too (4.5:1)', () => {
    for (const [preset, values] of Object.entries(presets)) {
      const scrim = get(values, '--scrim')
      expect(scrim.alpha, `${preset}: --scrim`).toBe(1)
      const ground = over(scrim, BLACK)
      const words = get(values, '--scrim-foreground')
      expect(contrast(over(words, ground), ground), `${preset}: by day`).toBeGreaterThanOrEqual(4.5)
      expect(contrast(over(seeThrough(words, NIGHT_DIM), ground), ground), `${preset}: at night`).toBeGreaterThanOrEqual(
        4.5,
      )
    }
  })
})
