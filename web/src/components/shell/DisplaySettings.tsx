import { useEffect, useId, useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { AccountsSection } from '@/accounts/AccountsSection'
import { useCanChangeSettings } from '@/app/viewer'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog'
import { Switch } from '@/components/ui/switch'
import { useEditorStore } from '@/editor/editor-store'
import { setLanguage } from '@/i18n'
import { isLanguage, SUPPORTED_LANGUAGES } from '@/i18n/language'
import { KeepRunningSettings } from '@/live/kiosk/KeepRunningSettings'
import type { IconName } from '@/lib/icons'
import { AddPhoneFlow } from '@/phones/AddPhoneFlow'
import { InviteFlow } from '@/phones/InviteFlow'
import { LetInDialog } from '@/phones/LetInDialog'
import { PhonesSection } from '@/phones/PhonesSection'
import { ThingsSection } from '@/things/ThingsSection'
import { COLOR_SCHEME_PREFERENCES, presetSupportsSchemeChoice, THEME_PRESETS } from '@/theme/theme'
import { selectPreset, useThemeStore } from '@/theme/theme-store'

interface Choice<T extends string> {
  value: T
  label: string
  icon?: IconName
}

function ChoiceGroup<T extends string>({
  label,
  value,
  choices,
  onChange,
}: {
  label: string
  /** null: none of the choices is selected. */
  value: T | null
  choices: readonly Choice<T>[]
  onChange: (value: T) => void
}) {
  return (
    <div role="group" aria-label={label} className="flex gap-2">
      {choices.map((choice) => (
        <Button
          key={choice.value}
          variant={choice.value === value ? 'default' : 'secondary'}
          aria-pressed={choice.value === value}
          className="h-auto min-h-14 flex-1 gap-2 text-base"
          onClick={() => {
            onChange(choice.value)
          }}
        >
          {choice.icon !== undefined && <Icon name={choice.icon} className="size-5" />}
          {choice.label}
        </Button>
      ))}
    </div>
  )
}

function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-2">
      <h3 className="text-sm font-medium text-muted-foreground">{title}</h3>
      {children}
    </div>
  )
}

/**
 * Per-screen display choices: style, light/dark, transparency, language,
 * and on a wall tablet what keeps the home running with the screen off.
 */
function DisplaySection() {
  const { t, i18n } = useTranslation()
  const { presetOverride, colorScheme, glass, setPresetOverride, setColorScheme, setGlass } = useThemeStore()
  const preset = useThemeStore(selectPreset)
  const glassSwitchId = useId()
  const current = i18n.resolvedLanguage ?? i18n.language
  const language = isLanguage(current) ? current : 'en'

  return (
    <section className="flex flex-col gap-4">
      <div className="flex flex-col gap-1">
        <h2 className="text-xl font-semibold">{t('settings.display')}</h2>
        <p className="text-base text-muted-foreground">{t('display.description')}</p>
      </div>

      <Group title={t('display.style')}>
        <Button
          variant={presetOverride === null ? 'default' : 'secondary'}
          aria-pressed={presetOverride === null}
          className="h-auto min-h-14 w-full gap-2 text-base"
          onClick={() => {
            setPresetOverride(null)
          }}
        >
          <Icon name="home" className="size-5" />
          {t('display.homeStyle')}
        </Button>
        <ChoiceGroup
          label={t('display.style')}
          value={presetOverride}
          onChange={setPresetOverride}
          choices={THEME_PRESETS.map((value) => ({ value, label: t(`display.preset.${value}`) }))}
        />
      </Group>

      {presetSupportsSchemeChoice(preset) && (
        <Group title={t('display.colorScheme')}>
          <ChoiceGroup
            label={t('display.colorScheme')}
            value={colorScheme}
            onChange={setColorScheme}
            choices={COLOR_SCHEME_PREFERENCES.map((value) => ({
              value,
              label: t(`display.scheme.${value}`),
              icon: `scheme_${value}` as const,
            }))}
          />
        </Group>
      )}

      {preset === 'glass-dark' && (
        <label htmlFor={glassSwitchId} className="flex min-h-14 cursor-pointer items-center gap-4">
          <span className="flex flex-1 flex-col">
            <span className="text-base font-medium">{t('display.effects')}</span>
            <span className="text-sm text-muted-foreground">{t('display.effectsHint')}</span>
          </span>
          <Switch id={glassSwitchId} size="lg" checked={glass} onCheckedChange={setGlass} />
        </label>
      )}

      <Group title={t('display.language')}>
        <ChoiceGroup
          label={t('display.language')}
          value={language}
          onChange={setLanguage}
          choices={SUPPORTED_LANGUAGES.map((value) => ({ value, label: t(`language.${value}`) }))}
        />
      </Group>

      <KeepRunningSettings />
    </section>
  )
}

/**
 * Settings, behind the gear button: apps the home is connected to, the
 * things in it and the phones that can use it on one side, how this
 * screen looks on the other.
 * One column that scrolls on a phone. (The name is historic: it started as
 * the display settings.)
 */
export function DisplaySettings() {
  const { t } = useTranslation()
  const [open, setOpen] = useState(false)
  // On a member's or a guest's phone only this screen's own choices
  // (`app/viewer.ts`): the home refuses the rest to them anyway.
  const canChange = useCanChangeSettings()

  // Settings step aside when the screen starts being arranged (e.g. "Put
  // them on a screen" after bringing things in from an app).
  useEffect(
    () =>
      useEditorStore.subscribe((state, previous) => {
        if (state.session !== null && previous.session === null) setOpen(false)
      }),
    [],
  )

  return (
    <>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogTrigger asChild>
          <Button variant="ghost" className="size-14 rounded-xl" aria-label={t('settings.open')}>
            <Icon name="settings" className="size-7" />
          </Button>
        </DialogTrigger>
        <DialogContent className="flex max-h-[calc(100dvh-2rem)] flex-col gap-0 p-0 sm:max-w-xl lg:max-w-5xl">
          <DialogHeader className="border-b border-border p-4 pr-16 sm:p-6 sm:pr-16">
            <DialogTitle className="text-2xl">{t('settings.title')}</DialogTitle>
            <DialogDescription className="text-base">
              {canChange ? t('settings.description') : t('settings.screenOnly')}
            </DialogDescription>
          </DialogHeader>
          <div className="grid grid-cols-1 gap-x-10 gap-y-8 overflow-x-hidden overflow-y-auto p-4 sm:p-6 lg:grid-cols-2 [&>*]:min-w-0">
            {canChange && (
              <div className="flex flex-col gap-8 [&>*]:min-w-0">
                <AccountsSection />
                <ThingsSection />
                <PhonesSection />
              </div>
            )}
            <DisplaySection />
          </div>
        </DialogContent>
      </Dialog>
      {canChange && (
        <>
          <AddPhoneFlow />
          <InviteFlow />
          <LetInDialog />
        </>
      )}
    </>
  )
}
