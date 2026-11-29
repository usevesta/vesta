import { describe, expect, it } from 'vitest'

import html from '../../index.html?raw'
import source from '../../public/browser-check.js?raw'

/** Just enough of the DOM for `public/browser-check.js`. */
class FakeElement {
  readonly name: string
  readonly attributes = new Map<string, string>()
  children: (FakeElement | string)[] = []

  constructor(name: string) {
    this.name = name
  }

  get firstChild(): FakeElement | string | null {
    return this.children[0] ?? null
  }

  appendChild(child: FakeElement | string): void {
    this.children.push(child)
  }

  removeChild(child: FakeElement | string): void {
    this.children = this.children.filter((other) => other !== child)
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, value)
  }

  /** The elements named `name` under this one, in order. */
  all(name: string): FakeElement[] {
    return this.children.flatMap((child) =>
      typeof child === 'string' ? [] : [...(child.name === name ? [child] : []), ...child.all(name)],
    )
  }

  get text(): string {
    return this.children.map((child) => (typeof child === 'string' ? child : child.text)).join('')
  }
}

interface Run {
  readonly root: FakeElement
  readonly body: FakeElement
  readonly title: () => string
  /** Fires `DOMContentLoaded`, when the page was still loading. */
  readonly loaded: () => void
}

function run({
  supports,
  language = 'en-GB',
  loading = false,
}: {
  supports: ((property: string, value: string) => boolean) | null
  language?: string
  loading?: boolean
}): Run {
  const root = new FakeElement('html')
  const body = new FakeElement('body')
  body.appendChild(new FakeElement('div'))
  const listeners: (() => void)[] = []
  const document = {
    documentElement: root,
    body,
    title: 'VESTA',
    readyState: loading ? 'loading' : 'interactive',
    createElement: (name: string) => new FakeElement(name),
    createTextNode: (text: string) => text,
    addEventListener: (type: string, listener: () => void) => {
      if (type === 'DOMContentLoaded') listeners.push(listener)
    },
  }
  const window = { CSS: supports === null ? undefined : { supports }, navigator: { language } }
  // The script is plain JavaScript for old engines, run here as the page would.
  // eslint-disable-next-line @typescript-eslint/no-implied-eval
  const script = new Function('window', 'document', source) as (window: unknown, document: unknown) => void
  script(window, document)
  return {
    root,
    body,
    title: () => document.title,
    loaded: () => {
      for (const listener of listeners) listener()
    },
  }
}

const MODERN = () => true
const NO_COLOR_MIX = (_property: string, value: string) => !value.startsWith('color-mix(')
const NO_OKLCH = (_property: string, value: string) => !value.startsWith('oklch(')

describe('the start-up check (public/browser-check.js)', () => {
  it('lets a browser that has the colors start the panel', () => {
    const page = run({ supports: MODERN })
    expect(page.root.attributes.has('data-unsupported')).toBe(false)
    expect(page.body.all('h1')).toHaveLength(0)
    expect(page.body.children).toHaveLength(1)
  })

  it.each([
    ['color-mix()', NO_COLOR_MIX],
    ['oklch()', NO_OKLCH],
    ['CSS.supports', null],
  ] as const)('shows "needs an update" without %s, in English and Spanish', (_missing, supports) => {
    const page = run({ supports })
    expect(page.root.attributes.has('data-unsupported')).toBe(true)
    const titles = page.body.all('h1').map((heading) => heading.text)
    expect(titles).toEqual(['This screen needs an update', 'Esta pantalla necesita una actualización'])
    expect(page.body.text).toContain('Android System WebView')
    expect(page.body.text).toContain('Play Store')
    // A wall tablet often has no Play Store: the page says what to do then.
    expect(page.body.text).toContain('On a tablet without the Play Store')
    expect(page.body.text).toContain('En una tableta sin Play Store')
    expect(page.body.all('section').map((section) => section.attributes.get('lang'))).toEqual(['en', 'es'])
    expect(page.title()).toBe('This screen needs an update')
  })

  it('puts the screen’s own language first', () => {
    const page = run({ supports: NO_COLOR_MIX, language: 'es-ES' })
    expect(page.body.all('h1').map((heading) => heading.text)).toEqual([
      'Esta pantalla necesita una actualización',
      'This screen needs an update',
    ])
    expect(page.title()).toBe('Esta pantalla necesita una actualización')
  })

  it('waits for the page when it runs before the body exists', () => {
    const page = run({ supports: NO_COLOR_MIX, loading: true })
    expect(page.root.attributes.has('data-unsupported')).toBe(true)
    expect(page.body.all('h1')).toHaveLength(0)
    page.loaded()
    expect(page.body.all('h1')).toHaveLength(2)
  })

  it('runs before the app, as a plain script the oldest engines can read', () => {
    const check = html.indexOf('<script src="/browser-check.js"></script>')
    const app = html.indexOf('<script type="module"')
    expect(check).toBeGreaterThan(0)
    expect(check).toBeLessThan(app)
    // ES5: none of the syntax an old WebView would stop at (comments aside).
    const code = source.replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '')
    expect(code).not.toMatch(/\b(?:let|const|class|import|export)\s|=>|`/)
  })
})
