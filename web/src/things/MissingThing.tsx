import { useTranslation } from 'react-i18next'

import { WidgetFrame } from '@/widgets/WidgetFrame'

/**
 * A tile whose thing is not in the home (any more): it says so plainly and
 * offers no control, so nothing can be sent to it. The screen itself is
 * left as it is; Edit takes the tile away.
 */
export function MissingThing({ label }: { label?: string }) {
  const { t } = useTranslation()
  return (
    <div className="h-full" data-missing-thing>
      <WidgetFrame
        icon="unknown"
        title={label ?? t('things.missingTitle')}
        subtitle={label === undefined ? t('things.missingHint') : t('things.missingTitle')}
        className="opacity-60"
      />
    </div>
  )
}
