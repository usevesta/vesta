import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { DisplaySettings } from '@/components/shell/DisplaySettings'
import { PageNav, type ShellPage } from '@/components/shell/PageNav'
import { useNow } from '@/lib/use-now'
import { cn } from '@/lib/utils'

export interface AppShellProps {
  pages: readonly ShellPage[]
  activePageId: string | null
  onSelectPage: (id: string) => void
  /** Shown above the content (connection state, demo notice). */
  banner?: ReactNode
  /** Extra items at the end of the header, before display settings. */
  headerExtra?: ReactNode
  /**
   * On a phone, one short row of buttons and no title (while arranging,
   * like a phone's own home screen): the tiles start near the top. Screen
   * readers still hear the title.
   */
  compactHeader?: boolean
  children?: ReactNode
}

/**
 * Full-screen wall panel layout. Page navigation is a side rail on tablets
 * and a bottom bar on phones; only the content area scrolls. Nothing sits
 * under a notch, a rounded corner or the home bar (`viewport-fit=cover`
 * in index.html): the content keeps clear of the top and right edge, the
 * navigation of the side it is on, and the content of the rest.
 */
export function AppShell({
  pages,
  activePageId,
  onSelectPage,
  banner,
  headerExtra,
  compactHeader = false,
  children,
}: AppShellProps) {
  const { t, i18n } = useTranslation()
  const activePage = pages.find((page) => page.id === activePageId)
  // Quiet ambient line above the title: the day, in the person's language.
  const today = new Intl.DateTimeFormat(i18n.language, { weekday: 'long', day: 'numeric', month: 'long' }).format(
    useNow('minute'),
  )

  const withNav = pages.length > 1

  return (
    <div data-slot="shell" className="group/shell flex h-dvh w-full flex-col overflow-hidden select-none md:flex-row">
      {withNav && (
        <PageNav
          pages={pages}
          activePageId={activePageId}
          onSelectPage={onSelectPage}
          className="order-last md:order-first"
        />
      )}
      <div
        className={cn(
          'flex min-h-0 min-w-0 flex-1 flex-col pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)]',
          // The bar below (phones) or the rail beside (tablets) keeps clear of its own edge.
          withNav
            ? 'max-md:pl-[env(safe-area-inset-left)] md:pb-[env(safe-area-inset-bottom)]'
            : 'pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)]',
        )}
      >
        {/* One row on a phone for the everyday header (title, Edit, settings): the
            day line gives way and the title may take two lines. It still wraps
            when there are more buttons than fit, as while arranging. */}
        <header
          className={cn(
            'flex min-h-20 flex-wrap items-center gap-x-2 gap-y-2 px-4 py-3 sm:gap-x-3 md:px-6 md:pt-4',
            compactHeader && 'max-sm:min-h-0 max-sm:flex-nowrap max-sm:justify-between max-sm:py-2',
          )}
        >
          <div className={cn('flex min-w-24 flex-1 flex-col', compactHeader && 'max-sm:sr-only')}>
            {/* Kept in the layout but not shown where a clock tile already says the day. */}
            <p className="truncate text-sm font-medium text-muted-foreground group-has-[[data-widget=clock]]/shell:invisible first-letter:uppercase max-sm:hidden">
              {today}
            </p>
            <h1 className="text-2xl leading-tight font-semibold tracking-tight max-sm:line-clamp-2 max-sm:break-words sm:truncate md:text-3xl">
              {activePage?.title ?? t('app.name')}
            </h1>
          </div>
          {headerExtra}
          <DisplaySettings />
        </header>
        {banner}
        <main className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 pb-4 md:px-6 md:pb-6">
          {children}
        </main>
      </div>
    </div>
  )
}
