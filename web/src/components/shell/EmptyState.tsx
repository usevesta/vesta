import { Icon } from '@/components/Icon'
import type { IconName } from '@/lib/icons'
import { cn } from '@/lib/utils'

export interface EmptyStateProps {
  /** `loading` reads as "waiting": it turns slowly inside a soft halo. */
  icon: IconName
  title: string
  body: string
}

/**
 * A calm full-area message for "nothing here", "waiting" and "could not
 * show it": one icon, one title, one plain sentence.
 */
export function EmptyState({ icon, title, body }: EmptyStateProps) {
  const waiting = icon === 'loading'
  return (
    <div
      role={waiting ? 'status' : undefined}
      className="flex h-full min-h-64 animate-in flex-col items-center justify-center gap-5 px-4 text-center duration-500 fade-in"
    >
      <span className="relative flex size-24 items-center justify-center">
        {waiting && (
          <span
            aria-hidden
            className="absolute inset-0 rounded-4xl bg-muted opacity-0 motion-safe:animate-[ambient-halo_2.4s_ease-out_infinite]"
          />
        )}
        <span className="relative flex size-full items-center justify-center rounded-4xl bg-muted text-muted-foreground">
          <Icon name={icon} className={cn('size-11', waiting && '[animation-duration:1.8s] motion-safe:animate-spin')} />
        </span>
      </span>
      <div className="flex flex-col items-center gap-2">
        <h2 className="max-w-full text-2xl font-semibold text-balance break-words md:text-3xl">{title}</h2>
        <p className="max-w-md text-lg text-pretty break-words text-muted-foreground">{body}</p>
      </div>
    </div>
  )
}
