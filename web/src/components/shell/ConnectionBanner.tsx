import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { useConnectionStore } from '@/lib/ws/connection-store'
import { useNow } from '@/lib/use-now'
import { cn } from '@/lib/utils'

export interface ConnectionBannerProps {
  /** Skip the wait and try again now. */
  onRetry: () => void
}

function RetryCountdown({ at }: { at: number }) {
  const { t } = useTranslation()
  const now = useNow('second')
  const seconds = Math.max(0, Math.ceil((at - now.getTime()) / 1_000))
  return <>{seconds > 0 ? t('connection.retryingIn', { seconds }) : t('connection.retrying')}</>
}

/**
 * Plain-language connection state. Hidden while connected. Losing the home
 * says what is happening, that the home itself is fine, and offers the one
 * thing there is to do: try now.
 */
export function ConnectionBanner({ onRetry }: ConnectionBannerProps) {
  const { t } = useTranslation()
  const status = useConnectionStore((s) => s.status)
  const nextRetryAt = useConnectionStore((s) => s.nextRetryAt)
  const lastOpenedAt = useConnectionStore((s) => s.lastOpenedAt)

  if (status === 'open' || status === 'idle' || status === 'stopped') return null

  const firstConnect = status === 'connecting' && lastOpenedAt === null
  return (
    <div role="status" aria-live="polite" className="animate-in px-4 pb-3 duration-300 fade-in slide-in-from-top-2 md:px-6">
      <div className="glass-surface flex min-h-16 flex-wrap items-center gap-x-4 gap-y-3 rounded-2xl border bg-card px-4 py-3">
        <span
          className={cn(
            'flex size-12 shrink-0 items-center justify-center rounded-xl',
            firstConnect ? 'bg-muted text-muted-foreground' : 'bg-destructive/10 text-destructive',
          )}
        >
          <Icon
            name={firstConnect ? 'loading' : 'connection_lost'}
            className={cn('size-6', firstConnect && '[animation-duration:1.8s] motion-safe:animate-spin')}
          />
        </span>
        <div className="flex min-w-48 flex-1 flex-col gap-0.5">
          <span className="text-lg leading-snug font-medium text-balance">
            {firstConnect ? t('connection.connecting') : t('connection.lost')}
          </span>
          {!firstConnect && (
            <>
              <span className="text-base text-muted-foreground">{t('connection.homeStillWorks')}</span>
              {/* The seconds tick by: not something to read out loud each time. */}
              <span className="text-base text-muted-foreground tabular-nums" aria-live="off">
                {status === 'waiting' && nextRetryAt !== null ? (
                  <RetryCountdown at={nextRetryAt} />
                ) : (
                  t('connection.retrying')
                )}
              </span>
            </>
          )}
        </div>
        {status === 'waiting' && (
          <Button variant="secondary" className="h-auto min-h-14 gap-2 rounded-xl px-5 text-lg" onClick={onRetry}>
            <Icon name="retry" className="size-5" />
            {t('connection.retryNow')}
          </Button>
        )}
      </div>
    </div>
  )
}
