import { useTranslation } from 'react-i18next'

import { BusyIcon } from '@/components/BusyIcon'
import { Card } from '@/components/ui/card'
import type { CommandHandler } from '@/lib/command-gate'
import type { IconName } from '@/lib/icons'
import { useCommand } from '@/lib/use-command'
import { cn } from '@/lib/utils'
import type { WidgetStatusProps } from '@/widgets/types'
import { useTurnedOn } from '@/widgets/use-turned-on'

export interface SceneButtonProps extends WidgetStatusProps {
  /** The scene's name, e.g. "Good night". */
  label: string
  /** Semantic icon. Default "scene". */
  icon?: IconName
  /** The scene this button was made for no longer exists. */
  missing?: boolean
  /**
   * Sets everything the scene holds, once. A promise it returns keeps the
   * button busy until the home answered. What did not respond is told by
   * whoever provides this (a short message), not by the button.
   */
  onActivate: CommandHandler
}

/**
 * One big button for a scene: the whole tile is the press target, with
 * the same icon, name and state line as every other tile. It lights up
 * while the scene runs and goes back to rest when the home answered: a
 * scene has no state to show, it sets everything once and never keeps
 * things that way afterwards. One that cannot run dims its icon and says
 * why; its name and that line stay at full strength.
 */
export function SceneButton({
  label,
  icon = 'scene',
  missing = false,
  onActivate,
  pending = false,
  unavailable = false,
}: SceneButtonProps) {
  const { t } = useTranslation()
  const activate = useCommand(onActivate)
  const busy = pending || activate.busy
  const disabled = unavailable || missing
  // The icon pops when a press starts the scene, not when a page with a running one appears.
  const turnedOn = useTurnedOn(busy)

  let status: string | undefined
  if (missing) status = t('scene.missing')
  else if (busy) status = t('scene.running')
  else if (unavailable) status = t('widget.unavailable')

  return (
    <Card
      data-slot="widget"
      data-widget="scene"
      data-active={busy || undefined}
      data-turned-on={turnedOn || undefined}
      data-pending={busy || undefined}
      data-unavailable={disabled || undefined}
      aria-busy={busy || undefined}
      className={cn(
        'glass-surface @container h-full gap-0 rounded-2xl p-0 text-base shadow-xs dark:shadow-none',
        busy && 'ring-2',
      )}
    >
      <button
        type="button"
        disabled={disabled}
        aria-busy={busy || undefined}
        className={cn(
          'flex h-full min-h-16 w-full flex-1 items-center gap-3 rounded-[inherit] px-4 py-4 text-left outline-none md:px-5',
          // Inset: the card around the button clips anything drawn outside it.
          'focus-visible:ring-3 focus-visible:ring-ring focus-visible:ring-inset disabled:cursor-not-allowed',
          busy ? 'cursor-progress' : 'enabled:active:bg-foreground/5',
        )}
        onClick={() => {
          // One press, one run: a second press while it runs does nothing.
          if (!busy) activate.run()
        }}
      >
        <span
          data-slot="widget-icon"
          className={cn('flex size-12 shrink-0 items-center justify-center rounded-2xl', disabled && 'opacity-60')}
        >
          {/* The spinner takes the icon's place while the scene runs. */}
          <BusyIcon busy={busy} name={missing ? 'warning' : icon} className="size-6" />
        </span>
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="line-clamp-2 text-lg leading-tight font-semibold tracking-tight break-words">{label}</span>
          {status !== undefined && (
            <span
              className={cn(
                'text-sm leading-tight break-words',
                busy ? 'font-medium text-foreground/85' : 'text-muted-foreground',
              )}
            >
              {status}
            </span>
          )}
        </span>
      </button>
    </Card>
  )
}
