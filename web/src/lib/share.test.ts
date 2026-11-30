import { describe, expect, it, vi } from 'vitest'

import { canShare, copyText, shareText } from '@/lib/share'

describe('sharing a text', () => {
  it('offers the share sheet only where there is one', () => {
    expect(canShare({})).toBe(false)
    expect(canShare(null)).toBe(false)
    expect(canShare({ share: () => Promise.resolve() })).toBe(true)
  })

  it('tells a closed share sheet from a failure', async () => {
    const share = vi.fn(() => Promise.resolve())
    expect(await shareText('hello', { share })).toBe('shared')
    expect(share).toHaveBeenCalledWith({ text: 'hello' })
    expect(await shareText('hello', { share: () => Promise.reject(new DOMException('closed', 'AbortError')) })).toBe('cancelled')
    expect(await shareText('hello', { share: () => Promise.reject(new DOMException('no', 'NotAllowedError')) })).toBe('failed')
    expect(await shareText('hello', {})).toBe('failed')
  })

  it('says whether the clipboard took it', async () => {
    const writeText = vi.fn(() => Promise.resolve())
    expect(await copyText('hello', { clipboard: { writeText } })).toBe(true)
    expect(writeText).toHaveBeenCalledWith('hello')
    expect(await copyText('hello', { clipboard: { writeText: () => Promise.reject(new Error('no focus')) } })).toBe(false)
    expect(await copyText('hello', {})).toBe(false)
  })
})
