import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'

import { AccountFlowDialog } from '@/accounts/AccountFlow'
import { closeFlow, loadProviders, openFlow, useAccountsStore } from '@/accounts/accounts-store'
import { localized } from '@/accounts/logic'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'

/**
 * "Connect an app" in the settings: bring things in from an app the
 * household already uses. One large button per app the home offers; the
 * app's name and what comes with it are the home's words, not ours.
 * Renders nothing when the home offers no apps.
 */
export function AccountsSection() {
  const { t, i18n } = useTranslation()
  const providers = useAccountsStore((state) => state.providers)
  const language = i18n.resolvedLanguage ?? i18n.language

  useEffect(() => {
    void loadProviders()
    // Leaving the settings leaves the sign-in too.
    return closeFlow
  }, [])

  // Nothing to offer: no heading either (a sign-in already open stays open).
  if (providers.length === 0) return <AccountFlowDialog />

  return (
    <section className="flex flex-col gap-4">
      <div className="flex flex-col gap-1">
        <h2 className="text-xl font-semibold">{t('accounts.title')}</h2>
        <p className="text-base text-muted-foreground">{t('accounts.description')}</p>
      </div>

      <ul className="flex flex-col gap-2">
        {providers.map((provider) => (
          <li key={provider.id}>
            <Button
              variant="secondary"
              className="h-auto min-h-16 w-full justify-start gap-4 px-4 py-3 text-left whitespace-normal"
              aria-label={t('accounts.connect', { name: provider.name })}
              onClick={() => {
                void openFlow(provider)
              }}
            >
              <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-background text-muted-foreground">
                <Icon name="phone" className="size-6" />
              </span>
              <span className="flex min-w-0 flex-1 flex-col">
                <span className="text-lg font-medium">{provider.name}</span>
                <span className="text-base font-normal text-pretty text-muted-foreground">
                  {localized(provider.summary, language)}
                </span>
              </span>
              <Icon name="add" className="size-6 text-muted-foreground" />
            </Button>
          </li>
        ))}
      </ul>

      <AccountFlowDialog />
    </section>
  )
}
