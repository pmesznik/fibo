// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'

// Symulacja Tauri: zdarzenia z Rust przechodzą przez wspólną szynę, polecenia zwracają puste odpowiedzi.
const bus = new Map<string, Set<(e: { payload: unknown }) => void>>()
const emit = (name: string, payload: unknown) => act(() => { bus.get(name)?.forEach((f) => f({ payload })) })
const calls: string[] = []
let state: Record<string, unknown> = { scanning: false, scanEvent: null, scanDone: null, running: false, opEvent: null, opDone: null }
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, fn: (e: { payload: unknown }) => void) => {
    if (!bus.has(name)) bus.set(name, new Set())
    bus.get(name)!.add(fn)
    return () => { bus.get(name)?.delete(fn) }
  },
}))
vi.mock('@tauri-apps/api/core', () => ({
  convertFileSrc: (p: string) => p,
  invoke: async (cmd: string) => {
    calls.push(cmd)
    if (cmd === 'diskops_state') return state
    if (cmd === 'diskops_drives') return [{ root: 'Z:\\', kind: 'network', total: 1e12, free: 5e11 }]
    if (/^(list|get|library|all|photos)/.test(cmd) || cmd.endsWith('_list')) return []
    return null
  },
  Channel: class {},
}))
vi.mock('@tauri-apps/api/webview', () => ({ getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) }))
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onCloseRequested: async () => () => {}, setFullscreen: async () => {}, isFullscreen: async () => false, setTitle: async () => {}, listen: async () => () => {} }) }))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: async () => null, save: async () => null, ask: async () => false, message: async () => {} }))
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: async () => {}, openPath: async () => {}, openUrl: async () => {} }))
vi.mock('@tauri-apps/plugin-updater', () => ({ check: async () => null }))
vi.mock('@tauri-apps/plugin-process', () => ({ relaunch: async () => {} }))

let App: typeof import('../App').default
beforeAll(async () => {
  ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: false, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} }) })
  Element.prototype.scrollTo = () => {}
  Element.prototype.scrollIntoView = () => {}
  class RO { observe() {} unobserve() {} disconnect() {} }
  ;(globalThis as unknown as Record<string, unknown>).ResizeObserver = RO
  ;(globalThis as unknown as Record<string, unknown>).IntersectionObserver = class { observe() {} unobserve() {} disconnect() {} takeRecords() { return [] } }
  App = (await import('../App')).default
})
afterEach(() => { cleanup(); bus.clear(); state = { scanning: false, scanEvent: null, scanDone: null, running: false, opEvent: null, opDone: null } })

const tab = (name: string) => fireEvent.click(screen.getByRole('button', { name: new RegExp(`^${name}`) }))
const startScan = async () => {
  tab('Porządki')
  const drive = await screen.findByText(/Z:/)
  fireEvent.click(drive)
  fireEvent.click(await screen.findByRole('button', { name: /Szukaj duplikatów/ }))
  await screen.findByText(/Przeszukuję/)
}
const ev = (files: number, phase = 'walk') => ({ phase, dirs: files / 10, files, done: 0, total: 0, current: `Z:\\Foto\\${files}` })

describe('Porządki: powrót do trwającego skanu po zmianie zakładki', () => {
  it('skan trwa, zakładka zmieniona i z powrotem: widać postęp', async () => {
    render(<App />)
    await startScan()
    await emit('diskops-scan-progress', ev(100))
    tab('Biblioteka')
    await emit('diskops-scan-progress', ev(5000))
    tab('Porządki')
    expect(await screen.findByText(/Przeszukuję/)).toBeTruthy()
    expect(document.querySelector('.dc')?.textContent).toMatch(/5[\s\u00a0]?000 plików/)
  })

  it('skan kończy się, gdy użytkownik jest w innej zakładce: po powrocie wynik', async () => {
    render(<App />)
    await startScan()
    tab('Albumy')
    await emit('diskops-scan-done', { Ok: [] })
    tab('Porządki')
    await waitFor(() => expect(screen.getByText(/Gotowe: 0 grup/)).toBeTruthy())
  })

  it('widok zbudowany od nowa w trakcie skanu (przeładowanie okna): wraca do postępu', async () => {
    state = { ...state, scanning: true, scanEvent: ev(7000) }
    render(<App />)
    tab('Porządki')
    await screen.findByText(/Przeszukuję/)
    await waitFor(() => expect(document.querySelector('.dc')?.textContent).toMatch(/7[\s\u00a0]?000 plików/))
  })

  it('skan skończył się, zanim widok wrócił: po powrocie lista wyników, nie pusty ekran wyboru dysku', async () => {
    state = { ...state, scanning: false, scanEvent: ev(9000, 'done'), scanDone: { Ok: [] } }
    render(<App />)
    tab('Porządki')
    await waitFor(() => expect(screen.getByText(/Gotowe: 0 grup/)).toBeTruthy())
  })

  it('stan odczytany przy starcie nie nadpisuje nowszych zdarzeń', async () => {
    state = { ...state, scanning: true, scanEvent: ev(100) }
    render(<App />)
    tab('Porządki')
    await screen.findByText(/Przeszukuję/)
    await emit('diskops-scan-done', { Ok: [] })
    await waitFor(() => expect(screen.getByText(/Gotowe: 0 grup/)).toBeTruthy())
  })
})
