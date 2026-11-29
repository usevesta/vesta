import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'

export interface HeaderButtonProps {
  icon: 'add' | 'pages' | 'close' | 'check' | 'edit'
  label: string
  /** Hide the text on phones (the icon stays, the label is still announced). */
  compact?: boolean
  /** A little smaller on phones, so a row of them fits (arranging the screen). */
  dense?: boolean
  variant?: 'default' | 'secondary' | 'outline' | 'ghost'
  disabled?: boolean
  /** Working: shows a spinner and cannot be tapped again. */
  busy?: boolean
  onClick: () => void
}

/** Big, labelled button in the screen's header (Edit, Add, Pages, Cancel, Done). */
export function HeaderButton({
  icon,
  label,
  compact = false,
  dense = false,
  variant = 'secondary',
  disabled = false,
  busy = false,
  onClick,
}: HeaderButtonProps) {
  return (
    <Button
      variant={variant}
      className={cn(
        'h-14 min-w-14 gap-2 rounded-2xl px-4 text-base font-semibold',
        dense && 'max-sm:h-12 max-sm:min-w-12 max-sm:px-3',
      )}
      aria-label={label}
      disabled={disabled || busy}
      aria-busy={busy || undefined}
      onClick={onClick}
    >
      <Icon name={busy ? 'loading' : icon} className={busy ? 'size-6 motion-safe:animate-spin' : 'size-6'} />
      <span className={compact ? 'hidden sm:inline' : undefined}>{label}</span>
    </Button>
  )
}
