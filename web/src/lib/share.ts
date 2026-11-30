/**
 * Handing a short text to the person's own apps: the system's share sheet
 * where the device has one, and the clipboard everywhere. Nothing here
 * throws; every outcome the screen must explain is a value.
 */

interface ShareTarget {
  share?: (data: { text: string }) => Promise<void>
  clipboard?: { writeText?: (text: string) => Promise<void> }
}

function target(): ShareTarget | null {
  return typeof navigator === 'undefined' ? null : navigator
}

/** The device has a share sheet (a phone, a tablet, some computers). */
export function canShare(from: ShareTarget | null = target()): boolean {
  return typeof from?.share === 'function'
}

/** `cancelled`: the person closed the share sheet without choosing an app. */
export type ShareOutcome = 'shared' | 'cancelled' | 'failed'

export async function shareText(text: string, from: ShareTarget | null = target()): Promise<ShareOutcome> {
  if (from === null || typeof from.share !== 'function') return 'failed'
  try {
    await from.share({ text })
    return 'shared'
  } catch (error) {
    return error instanceof DOMException && error.name === 'AbortError' ? 'cancelled' : 'failed'
  }
}

/**
 * Put `text` on the clipboard. False when the device would not take it
 * (no focus, an older WebView): the screen then shows the text to select.
 */
export async function copyText(text: string, from: ShareTarget | null = target()): Promise<boolean> {
  const clipboard = from?.clipboard
  if (typeof clipboard?.writeText !== 'function') return false
  try {
    await clipboard.writeText(text)
    return true
  } catch {
    return false
  }
}
