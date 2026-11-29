import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { cn } from '@/lib/utils'

export interface ShellPage {
  id: string
  title: string
  /** Semantic icon name (see src/lib/icons.ts); unknown names get a fallback. */
  icon: string
}

export interface PageNavProps {
  pages: readonly ShellPage[]
  activePageId: string | null
  onSelectPage: (id: string) => void
  className?: string
}

/**
 * Bottom bar on phones, side rail on tablets and larger screens. The page
 * you are on is marked three ways: `aria-current`, a tinted pill and an
 * accent bar on the edge of the bar, so it is clear from across the room.
 */
export function PageNav({ pages, activePageId, onSelectPage, className }: PageNavProps) {
  const { t } = useTranslation()
  return (
    <nav
      aria-label={t('nav.label')}
      className={cn(
        // Clear of the notch, the rounded corners and the home bar: the bar
        // below on phones (also turned sideways), the rail beside on tablets.
        'glass-surface shrink-0 border-t border-sidebar-border bg-sidebar pr-[env(safe-area-inset-right)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] text-sidebar-foreground md:border-t-0 md:border-r md:pt-[env(safe-area-inset-top)] md:pr-0',
        className,
      )}
    >
      <ul className="flex gap-1 overflow-x-auto p-2 md:h-full md:w-28 md:flex-col md:gap-1.5 md:overflow-x-visible md:overflow-y-auto md:px-2.5 md:py-4">
        {pages.map((page) => {
          const active = page.id === activePageId
          return (
            <li key={page.id} className="min-w-0 flex-1 md:flex-none">
              <button
                type="button"
                aria-current={active ? 'page' : undefined}
                onClick={() => {
                  onSelectPage(page.id)
                }}
                className={cn(
                  'press relative flex min-h-16 w-full min-w-16 flex-col items-center justify-center gap-1 rounded-2xl px-1 py-2 text-xs outline-none sm:px-2 sm:text-sm focus-visible:ring-3 focus-visible:ring-sidebar-ring md:min-h-20',
                  active
                    ? 'bg-sidebar-primary/15 font-semibold text-sidebar-foreground'
                    : 'font-medium text-muted-foreground hover:bg-sidebar-accent hover:text-sidebar-accent-foreground',
                )}
              >
                <span
                  aria-hidden
                  className={cn(
                    'absolute -top-2 left-1/2 h-1 w-10 -translate-x-1/2 rounded-b-full bg-sidebar-primary transition-opacity duration-200 md:top-1/2 md:-left-2.5 md:h-10 md:w-1 md:translate-x-0 md:-translate-y-1/2 md:rounded-l-none md:rounded-r-full',
                    active ? 'opacity-100' : 'opacity-0',
                  )}
                />
                <Icon name={page.icon} className={cn('size-7', active && 'text-sidebar-primary')} />
                {/* Two lines rather than a name cut short ("Enchuf…"), on the bar as on the rail. */}
                <span className="line-clamp-2 w-full text-center leading-tight break-words">{page.title}</span>
              </button>
            </li>
          )
        })}
      </ul>
    </nav>
  )
}
