/** `?demo=1` (or `?demo=true`) renders a sample home with local mock state. */
export function isDemoMode(search: string = window.location.search): boolean {
  const value = new URLSearchParams(search).get('demo')
  return value === '1' || value === 'true'
}

/** `?demo=1&first_run=1`: the sample home starts with the first run (in memory), to try it without a home. */
export function demoStartsWithFirstRun(search: string = window.location.search): boolean {
  const value = new URLSearchParams(search).get('first_run')
  return value === '1' || value === 'true'
}
