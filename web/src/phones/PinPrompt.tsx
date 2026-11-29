import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { closePinPrompt, submitPromptPin, usePhonesStore, type PinPrompt as Prompt } from '@/phones/phones-store'
import { PinPad } from '@/phones/PinPad'

function actionLabel(prompt: Prompt, t: ReturnType<typeof useTranslation>['t']): { title: string; body: string } {
  const { name } = prompt.action.phone
  return prompt.action.kind === 'remove'
    ? { title: t('phones.removeLabel', { name }), body: t('phones.pin.removeBody', { name }) }
    : { title: t('phones.renameLabel', { name }), body: t('phones.pin.renameBody', { name }) }
}

/**
 * Asks for the settings PIN before renaming or removing the phone of
 * someone who lives here (a guest's needs none). Always mounted: the
 * "<name> was added · Remove" notice can ask with settings closed.
 */
export function PinPrompt() {
  const { t } = useTranslation()
  const prompt = usePhonesStore((state) => state.pinPrompt)
  const label = prompt === null ? null : actionLabel(prompt, t)

  return (
    <Dialog
      open={prompt !== null}
      onOpenChange={(open) => {
        if (!open) closePinPrompt()
      }}
    >
      <DialogContent
        showCloseButton={false}
        className="gap-6 p-6 sm:max-w-md"
        // The pad takes the focus itself, so typing works at once.
        onOpenAutoFocus={(event) => {
          event.preventDefault()
        }}
      >
        <DialogTitle className="sr-only">{label?.title}</DialogTitle>
        <DialogDescription className="sr-only">{label?.body}</DialogDescription>
        {prompt !== null && label !== null && prompt.unknown && (
          <div className="flex flex-col items-center gap-4 text-center">
            <span className="flex size-16 items-center justify-center rounded-2xl bg-warning/15 text-warning-strong">
              <Icon name="warning" className="size-8" />
            </span>
            <h3 className="text-2xl font-semibold text-balance">{t('phones.pinUnknown.title')}</h3>
            <p className="text-base text-pretty text-muted-foreground">{t('phones.pinUnknown.body')}</p>
            <Button className="h-auto min-h-14 w-full text-lg" onClick={closePinPrompt}>
              {t('phones.pinUnknown.ok')}
            </Button>
          </div>
        )}
        {prompt !== null && label !== null && !prompt.unknown && (
          <>
            <PinPad
              // A fresh pad whenever the kind of question changes.
              key={prompt.mode}
              mode={prompt.mode}
              busy={prompt.busy}
              problem={prompt.problem}
              retryAt={prompt.retryAt}
              body={label.body}
              onPin={(pin) => {
                void submitPromptPin(pin)
              }}
            />
            <Button variant="secondary" className="h-auto min-h-14 w-full text-lg" onClick={closePinPrompt}>
              {t('common.cancel')}
            </Button>
          </>
        )}
      </DialogContent>
    </Dialog>
  )
}
