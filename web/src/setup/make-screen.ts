/**
 * "Make my screen for me" (the first run): pages and tiles for the things
 * in the home, by the screen editor's own rules. The tile a thing gets is
 * `widgetForItem`'s and rooms group as in the editor's "Add" list
 * (`groupByRoom`), so the result is what someone would get by adding
 * every thing by hand. Pure.
 *
 * - One room or none: one page, "Home", with the clock first.
 * - Several rooms: a page per room, in the order the rooms come, named
 *   after the room; things in no room on a last page; the clock first on
 *   the first page.
 * - Within the home's limits: never more pages or tiles than it accepts.
 *   A room with more tiles than a page holds continues on a page of its own.
 */
import type { Dashboard, Page, Widget } from '@/api/generated'
import {
  DEFAULT_COLUMNS,
  extraWidget,
  groupByRoom,
  MAX_PAGES,
  MAX_TITLE_CHARS,
  MAX_WIDGETS_PER_PAGE,
  widgetForItem,
  type HomeItem,
} from '@/editor/model'
import type { PageIcon } from '@/editor/page-icons'

/** Page titles this screen has to name itself, in the person's language. */
export interface ScreenTitles {
  /** The only page, when there are no rooms (or one): "Home". */
  readonly home: string
  /** Things in no room, when there are rooms too: "Other things". */
  readonly other: string
}

/**
 * The page icon for a room, from words in its id (ids carry the room's
 * name without accents, in any language: `salon`, `habitacion_de_invitados`).
 */
const ROOM_ICONS: readonly (readonly [RegExp, PageIcon])[] = [
  [/(^|_)(living|lounge|salon|sala|estar)(_|$)/, 'living_room'],
  [/(^|_)(bed|bedroom|dormitorio|habitacion|cuarto)(_|$)/, 'bedroom'],
  [/(^|_)(kitchen|cocina)(_|$)/, 'kitchen'],
  [/(^|_)(bath|bathroom|toilet|wc|bano|aseo)(_|$)/, 'bathroom'],
  [/(^|_)(garden|outside|outdoor|patio|terrace|porch|jardin|exterior|terraza|porche)(_|$)/, 'garden'],
  [/(^|_)(garage|garaje|cochera)(_|$)/, 'garage'],
]

export function pageIconFor(roomId: string): PageIcon {
  return ROOM_ICONS.find(([pattern]) => pattern.test(roomId))?.[1] ?? 'home'
}

const PAGE_ID = /^[a-z0-9]+(_[a-z0-9]+)*$/
const MAX_ID_LEN = 64

interface Section {
  readonly id: string
  readonly title: string
  readonly icon: PageIcon
  readonly widgets: readonly Widget[]
}

function clampTitle(title: string): string {
  return Array.from(title.trim()).slice(0, MAX_TITLE_CHARS).join('')
}

/** `wanted` if it is a valid page id that is free, else the first free `<wanted>_2`, … or `page_<n>`. */
function freeId(wanted: string, taken: Set<string>): string {
  const base = PAGE_ID.test(wanted) && wanted.length <= MAX_ID_LEN - 4 ? wanted : 'page'
  if (base !== 'page' && !taken.has(base)) return base
  for (let n = 2; ; n += 1) {
    const candidate = `${base}_${String(n)}`
    if (!taken.has(candidate)) return candidate
  }
}

/** Sections split so that none holds more tiles than a page does. */
function paged(sections: readonly Section[]): Section[] {
  const out: Section[] = []
  for (const section of sections) {
    for (let start = 0, part = 1; start < Math.max(section.widgets.length, 1); start += MAX_WIDGETS_PER_PAGE, part += 1) {
      out.push({
        ...section,
        id: part === 1 ? section.id : `${section.id}_${String(part)}`,
        title: part === 1 ? section.title : `${section.title} (${String(part)})`,
        widgets: section.widgets.slice(start, start + MAX_WIDGETS_PER_PAGE),
      })
    }
  }
  return out
}

/** The tiles for `items`, in their order; things no tile can show are left out. */
function tiles(items: readonly HomeItem[], columns: number): Widget[] {
  return items.map((item) => widgetForItem(item, columns)).filter((widget) => widget !== null)
}

/**
 * `base` (its look, screensaver and doorbell kept) with pages made from
 * `items`. With nothing a tile can show, one "Home" page with the clock.
 */
export function makeScreen(base: Dashboard, items: readonly HomeItem[], titles: ScreenTitles): Dashboard {
  const columns = DEFAULT_COLUMNS
  const clock = extraWidget('clock-weather', columns)
  const groups = groupByRoom(items)
  let sections: Section[]
  if (groups.length <= 1) {
    sections = [{ id: 'home', title: titles.home, icon: 'home', widgets: tiles(groups[0]?.items ?? [], columns) }]
  } else {
    sections = groups.map((group) =>
      group.room === null
        ? { id: 'other', title: titles.other, icon: 'home', widgets: tiles(group.items, columns) }
        : { id: group.room.id, title: group.room.name, icon: pageIconFor(group.room.id), widgets: tiles(group.items, columns) },
    )
  }
  const [first, ...rest] = sections
  if (first !== undefined && clock !== null) sections = [{ ...first, widgets: [clock, ...first.widgets] }, ...rest]

  const taken = new Set<string>()
  const pages: Page[] = paged(sections)
    .slice(0, MAX_PAGES)
    .map((section) => {
      const id = freeId(section.id, taken)
      taken.add(id)
      const title = clampTitle(section.title)
      return {
        id,
        title: title === '' ? clampTitle(titles.home) : title,
        icon: section.icon,
        grid_columns: columns,
        widgets: [...section.widgets],
      }
    })
  return { ...base, pages }
}
