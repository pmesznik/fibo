// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'

// Symulacja Tauri: zdarzenia z Rust przechodzą przez wspólną szynę, polecenia zwracają puste odpowiedzi.
const bus = new Map<string, Set<(e: { payload: unknown }) => void>>()
const emit = (name: string, payload: unknown) => act(() => { bus.get(name)?.forEach((f) => f({ payload })) })
const calls: string[] = []
const answers: Record<string, unknown> = {}
const invoked: { cmd: string; args?: unknown }[] = []
let state: Record<string, unknown> = { scanning: false, scanEvent: null, scanDone: null, running: false, opEvent: null, opDone: null }
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, fn: (e: { payload: unknown }) => void) => {
    if (!bus.has(name)) bus.set(name, new Set())
    bus.get(name)!.add(fn)
    return () => { bus.get(name)?.delete(fn) }
  },
}))
vi.mock('@tauri-apps/api/core', () => ({
  invoke: async (cmd: string, args?: unknown) => {
    calls.push(cmd)
    invoked.push({ cmd, args })
    if (cmd in answers) { const a = answers[cmd]; if (a instanceof Error) throw a; return a }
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
afterEach(() => { cleanup(); bus.clear(); for (const k of Object.keys(answers)) delete answers[k]; invoked.length = 0; state = { scanning: false, scanEvent: null, scanDone: null, running: false, opEvent: null, opDone: null } })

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

describe('Porządki: Wstrzymaj i wznowienie po wyłączeniu programu', () => {
  it('skan można wstrzymać i wznowić, a po wstrzymaniu widać, że postęp jest zapisany', async () => {
    render(<App />)
    await startScan()
    fireEvent.click(await screen.findByRole('button', { name: /Wstrzymaj/ }))
    expect(await screen.findByText(/Postęp jest zapisany na dysku/)).toBeTruthy()
    expect(invoked.some((i) => i.cmd === 'diskops_scan_control' && (i.args as { cmd: string }).cmd === 'pause')).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: /Wznów/ }))
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'diskops_scan_control' && (i.args as { cmd: string }).cmd === 'resume')).toBe(true))
    expect(screen.queryByText(/Postęp jest zapisany na dysku/)).toBeNull()
  })

  it('skan wstrzymany przed przeładowaniem okna: po powrocie nadal widać pauzę', async () => {
    state = { ...state, scanning: true, scanPaused: true, scanEvent: ev(300) }
    render(<App />)
    tab('Porządki')
    expect(await screen.findByText(/Postęp jest zapisany na dysku/)).toBeTruthy()
  })

  it('niedokończona praca: propozycja „Wznów”, a gdy brakuje dysku przycisk czeka i nic nie jest kasowane', async () => {
    answers.diskops_session_info = { savedAt: 1765000000, stage: 'select', roots: ['Z:\\'], groups: 3, opsTotal: 0, opsDone: 0, bytesDone: 0, missing: ['Z:\\'] }
    render(<App />)
    tab('Porządki')
    expect(await screen.findByText(/Niedokończona praca z/)).toBeTruthy()
    expect(screen.getByText(/Niedostępne teraz: Z:/)).toBeTruthy()
    expect((screen.getByRole('button', { name: /Wznów/ }) as HTMLButtonElement).disabled).toBe(true)
    expect(invoked.some((i) => i.cmd === 'diskops_session_discard')).toBe(false)
  })

  it('wznowienie wyniku: zmieniony katalog jest zablokowany do ponownego skanu, reszta wyboru wraca', async () => {
    answers.diskops_session_info = { savedAt: 1765000000, stage: 'select', roots: ['Z:\\'], groups: 2, opsTotal: 0, opsDone: 0, bytesDone: 0, missing: [] }
    const g = (id: string, a: string, b: string) => ({ id, files: 3, bytes: 3000, members: [a, b] })
    answers.diskops_session_resume = {
      kind: 'select', roots: ['Z:\\'], journal: '',
      groups: [g('1', 'Z:\\Foto\\Slub', 'Z:\\Foto\\Slub - kopia'), g('2', 'Z:\\Foto\\Lato', 'Z:\\Foto\\Lato (2)')],
      ui: { picked: ['Z:\\'], sel: ['Z:\\Foto\\Slub - kopia', 'Z:\\Foto\\Lato (2)'], keepers: [], action: 'move', destRoot: 'Z:\\', destDir: 'Z:\\FIBO_Duplikaty', after: 'trash' },
      changed: [{ path: 'Z:\\Foto\\Slub - kopia', status: 'changed' }],
    }
    render(<App />)
    tab('Porządki')
    fireEvent.click(await screen.findByRole('button', { name: /Wznów/ }))
    expect(await screen.findByText(/Zmienione od zapisu: 1 katalog/)).toBeTruthy()
    expect(screen.getByRole('button', { name: /Przeskanuj tylko zmienione/ })).toBeTruthy()
    const cb = (name: RegExp) => screen.getByRole('button', { name }) as HTMLButtonElement
    expect(cb(/Zaznacz Slub - kopia/).disabled).toBe(true)
    // niezmieniona grupa zachowuje zapisane zaznaczenie
    expect(document.querySelectorAll('.copy.sel').length).toBe(1)
    expect(document.querySelector('.copy.sel')?.textContent).toContain('Lato (2)')
    fireEvent.click(screen.getByRole('button', { name: /Przeskanuj tylko zmienione/ }))
    await waitFor(() => {
      const call = invoked.find((i) => i.cmd === 'diskops_scan')
      expect(call).toBeTruthy()
      const a = call!.args as { roots: string[]; keep: { id: string }[] }
      expect(a.roots.sort()).toEqual(['Z:\\Foto\\Slub', 'Z:\\Foto\\Slub - kopia'])
      expect(a.keep.map((x) => x.id)).toEqual(['2'])
    })
  })

  it('wybory są zapisywane na dysk na bieżąco', async () => {
    answers.diskops_session_info = { savedAt: 1765000000, stage: 'select', roots: ['Z:\\'], groups: 1, opsTotal: 0, opsDone: 0, bytesDone: 0, missing: [] }
    answers.diskops_session_resume = { kind: 'select', roots: ['Z:\\'], journal: '', groups: [{ id: '1', files: 3, bytes: 3000, members: ['Z:\\A', 'Z:\\A - kopia'] }], ui: { picked: ['Z:\\'] }, changed: [] }
    render(<App />)
    tab('Porządki')
    fireEvent.click(await screen.findByRole('button', { name: /Wznów/ }))
    await screen.findByText(/Zduplikowane katalogi/)
    fireEvent.click(screen.getByRole('button', { name: /Zaznacz podpowiedzi/ }))
    await waitFor(() => {
      const saves = invoked.filter((i) => i.cmd === 'diskops_session_save')
      expect(saves.length).toBeGreaterThan(0)
      expect((saves[saves.length - 1].args as { ui: { sel: string[] } }).ui.sel).toEqual(['Z:\\A - kopia'])
    }, { timeout: 3000 })
  })
})
