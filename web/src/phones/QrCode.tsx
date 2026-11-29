import { useMemo } from 'react'

import type { QrMatrix } from '@/api/generated'
import { cn } from '@/lib/utils'
import { qrDrawing } from '@/phones/logic'

/**
 * The code a phone scans, drawn from the modules the home sent. Always
 * black on a white card with the margin scanners expect, whatever the
 * theme: a phone camera needs that contrast.
 */
export function QrCode({
  matrix,
  label,
  fallback,
  className,
}: {
  matrix: QrMatrix
  /** What a screen reader says instead of the picture. */
  label: string
  /** Shown when the home sent something that cannot be drawn. */
  fallback: string
  className?: string
}) {
  const drawing = useMemo(() => qrDrawing(matrix), [matrix])
  return (
    <div className={cn('aspect-square overflow-hidden rounded-2xl bg-code-light shadow-sm', className)}>
      {drawing === null ? (
        <p className="flex size-full items-center justify-center p-6 text-center text-lg text-code-dark">{fallback}</p>
      ) : (
        <svg
          role="img"
          aria-label={label}
          viewBox={`0 0 ${String(drawing.side)} ${String(drawing.side)}`}
          shapeRendering="crispEdges"
          className="block size-full"
        >
          <path d={drawing.path} className="fill-code-dark" />
        </svg>
      )}
    </div>
  )
}
