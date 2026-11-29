import { useState } from 'react'

/**
 * True from the moment `lit` turns true while the tile is shown, until it
 * turns false: what was already on when the tile appeared (another page,
 * the app starting) is not "just turned on". Tiles put it in
 * `data-turned-on`, which plays the icon's "pop" (index.css, "Tiles").
 */
export function useTurnedOn(lit: boolean): boolean {
  const [wasLit, setWasLit] = useState(lit)
  const [turnedOn, setTurnedOn] = useState(false)
  if (lit !== wasLit) {
    setWasLit(lit)
    setTurnedOn(lit)
  }
  return turnedOn
}
