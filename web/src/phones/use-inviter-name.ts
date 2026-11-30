import { useTranslation } from 'react-i18next'

import type { Inviter } from '@/api/generated'
import { usePhonesStore } from '@/phones/phones-store'

/**
 * "the wall panel", "Alex's phone", or "a phone that was removed"; null
 * while the list of phones is not known (better nothing than a wrong name).
 */
export function useInviterName(): (by: Inviter) => string | null {
  const { t } = useTranslation()
  const phones = usePhonesStore((state) => state.phones)
  const ready = usePhonesStore((state) => state.status === 'ready')
  return (by) => {
    if (by.by === 'panel') return t('phones.notices.panel')
    const phone = phones.find((other) => other.id === by.id)
    if (phone !== undefined) return phone.name
    return ready ? t('phones.notices.removedPhone') : null
  }
}
