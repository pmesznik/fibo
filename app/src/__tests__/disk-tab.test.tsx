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

describe('Porządki: działanie na duplikatach w trakcie skanu', () => {
  const grp = { id: 's1:h1', files: 4, bytes: 4e9, members: ['Z:\\Foto\\Ślub', 'Z:\\Kopia\\Ślub'] }
  const wst = { id: 's2', files: 2, bytes: 1e9, members: ['Z:\\A\\Urlop', 'Z:\\B\\Urlop'] }

  it('potwierdzona grupa pojawia się przed końcem skanu i można ją zaznaczyć, a wstępne nie mają akcji', async () => {
    render(<App />)
    await startScan()
    await emit('diskops-scan-progress', { ...ev(100, 'hash'), total: 10e9, done: 1e9 })
    await emit('diskops-scan-feed', { kind: 'prelim', id: '', groups: [{ ...grp, id: 's1' }, wst], ids: [] })
    await emit('diskops-scan-feed', { kind: 'resolved', id: 's1', groups: [grp], ids: [] })
    fireEvent.click(await screen.findByRole('button', { name: /Zobacz i działaj już teraz/ }))
    expect(await screen.findByText(/potwierdzona \(SHA-256\)/)).toBeTruthy()
    expect(screen.getByText(/Skan trwa/)).toBeTruthy()
    expect(screen.getByText(/Wstępne grupy: 1/)).toBeTruthy()
    const cb = screen.getAllByRole('button', { name: /Zaznacz Ślub/ }).find((b) => !(b as HTMLButtonElement).disabled)
    expect(cb).toBeTruthy()
    fireEvent.click(cb!)
    await waitFor(() => expect(screen.getByText(/1 katalogów|katalogów/)).toBeTruthy())
  })

  it('katalog, który skan jeszcze porównuje, jest zablokowany do zaznaczenia ("czeka na skan")', async () => {
    answers.diskops_blocked = ['Z:\\Foto\\Ślub', 'Z:\\Kopia\\Ślub']
    render(<App />)
    await startScan()
    await emit('diskops-scan-feed', { kind: 'resolved', id: 's1', groups: [grp], ids: [] })
    fireEvent.click(await screen.findByRole('button', { name: /Zobacz i działaj już teraz/ }))
    await waitFor(() => expect(screen.getAllByText(/czeka na skan/).length).toBeGreaterThan(0))
    for (const b of screen.getAllByRole('button', { name: /Zaznacz Ślub/ })) expect((b as HTMLButtonElement).disabled).toBe(true)
  })

  it('koniec skanu zastępuje listę końcowym wynikiem i nie zrzuca użytkownika z listy', async () => {
    render(<App />)
    await startScan()
    await emit('diskops-scan-feed', { kind: 'resolved', id: 's1', groups: [grp], ids: [] })
    fireEvent.click(await screen.findByRole('button', { name: /Zobacz i działaj już teraz/ }))
    await screen.findByText(/potwierdzona \(SHA-256\)/)
    await emit('diskops-scan-done', { Ok: [grp] })
    await waitFor(() => expect(screen.queryByText(/Skan trwa/)).toBeNull())
    expect(screen.getByText(/potwierdzona \(SHA-256\)/)).toBeTruthy()
  })

  it('przerwanie skanu z potwierdzonymi grupami zostawia je do pracy z ostrzeżeniem o niepełnej liście', async () => {
    render(<App />)
    await startScan()
    await emit('diskops-scan-feed', { kind: 'resolved', id: 's1', groups: [grp], ids: [] })
    await emit('diskops-scan-done', { Err: 'przerwano' })
    expect(await screen.findByText(/lista jest niepełna/)).toBeTruthy()
    expect(screen.getByText(/potwierdzona \(SHA-256\)/)).toBeTruthy()
  })

  it('widok zbudowany od nowa w trakcie skanu odtwarza potwierdzone grupy', async () => {
    state = { ...state, scanning: true, scanEvent: ev(300, 'hash'), scanGroups: [grp], scanPrelim: [wst] }
    render(<App />)
    tab('Porządki')
    expect(await screen.findByText(/potwierdzona \(SHA-256\)/)).toBeTruthy()
    expect(screen.getByText(/Wstępne grupy: 1/)).toBeTruthy()
  })
})

describe('Porządki: osobna akcja przy każdym katalogu grupy', () => {
  const trio = { id: 't1', files: 3, bytes: 3e9, members: ['Z:\\Foto\\Urlop', 'Z:\\Foto\\Urlop - kopia', 'Z:\\Foto\\Urlop (2)'] }
  const open = async () => {
    answers.diskops_session_info = { savedAt: 1765000000, stage: 'select', roots: ['Z:\\'], groups: 1, opsTotal: 0, opsDone: 0, bytesDone: 0, missing: [] }
    answers.diskops_session_resume = { kind: 'select', roots: ['Z:\\'], journal: '', groups: [trio], ui: { picked: ['Z:\\'] }, changed: [] }
    render(<App />)
    tab('Porządki')
    fireEvent.click(await screen.findByRole('button', { name: /Wznów/ }))
    await screen.findByText(/Zduplikowane katalogi/)
  }

  it('w jednej grupie jeden katalog idzie na inny dysk, drugi jest usuwany trwale, a plan niesie obie akcje', async () => {
    await open()
    fireEvent.click(screen.getByRole('button', { name: /Zaznacz kopie/ }))
    const rows = [...document.querySelectorAll('.copy.sel')]
    expect(rows.length).toBe(2)
    const second = rows[1] as HTMLElement
    const btn = (row: Element, name: RegExp) => [...row.querySelectorAll('button')].find((b) => name.test(b.textContent ?? '')) as HTMLButtonElement
    fireEvent.click(btn(second, /^Usuń trwale$/))
    expect(btn(second, /^Usuń trwale$/).getAttribute('aria-pressed')).toBe('true')
    expect(btn(rows[0], /^Przenieś$/).getAttribute('aria-pressed')).toBe('true')
    fireEvent.click(screen.getByRole('button', { name: /Dalej: plan i kontrola/ }))
    await screen.findByText(/Potwierdź trwałe usunięcie \(1 katalog\)/)
    await waitFor(() => {
      const call = [...invoked].reverse().find((i) => i.cmd === 'diskops_plan')
      const a = call!.args as { ops: { source: string; action: string }[]; options: { destDir: string | null } }
      expect(a.ops.map((o) => o.action).sort()).toEqual(['delete', 'move'])
      expect(a.options.destDir).toBeTruthy()
    })
    // bez słowa USUŃ nie ma startu
    expect((screen.getByRole('button', { name: /Wykonaj plan/ }) as HTMLButtonElement).disabled).toBe(true)
  })

  it('sam „Ten zostaje” zmienia oryginał i zdejmuje z niego akcję: zawsze zostaje co najmniej jeden katalog', async () => {
    await open()
    fireEvent.click(screen.getByRole('button', { name: /Zaznacz kopie/ }))
    const keep = document.querySelector('.copy.keep') as HTMLElement
    expect((keep.querySelector('button.cb') as HTMLButtonElement).disabled).toBe(true)
    expect(document.querySelectorAll('.copy.sel').length).toBe(2)
  })
})

describe('Porządki: Wstecz, raport tekstowy i kwarantanna', () => {
  const trio = { id: 't1', files: 3, bytes: 3e9, members: ['Z:\\Foto\\Urlop', 'Z:\\Foto\\Urlop - kopia', 'Z:\\Foto\\Urlop (2)'] }
  const open = async () => {
    answers.diskops_session_info = { savedAt: 1765000000, stage: 'select', roots: ['Z:\\'], groups: 1, opsTotal: 0, opsDone: 0, bytesDone: 0, missing: [] }
    answers.diskops_session_resume = { kind: 'select', roots: ['Z:\\'], journal: '', groups: [trio], ui: { picked: ['Z:\\'] }, changed: [] }
    render(<App />)
    tab('Porządki')
    fireEvent.click(await screen.findByRole('button', { name: /Wznów/ }))
    await screen.findByText(/Zduplikowane katalogi/)
  }

  it('z planu można wrócić do wyboru katalogów, a przyciski startu są na dolnym pasku', async () => {
    await open()
    fireEvent.click(screen.getByRole('button', { name: /Zaznacz kopie/ }))
    fireEvent.click(screen.getByRole('button', { name: /Dalej: plan i kontrola/ }))
    await screen.findByText(/Plan i kontrola przed startem/)
    const dock = document.querySelector('.dc .dock') as HTMLElement
    expect(dock.textContent).toMatch(/Uruchom tryb próbny/)
    expect(dock.textContent).toMatch(/Rozpocznij przenoszenie z weryfikacją/)
    fireEvent.click(screen.getByRole('button', { name: /^← Wstecz$/ }))
    await screen.findByText(/Zduplikowane katalogi/)
    expect(document.querySelectorAll('.copy.sel').length).toBe(2)
  })

  it('raport tekstowy zawiera wersję, wybory i plan, a „Zapisz do pliku” woła program', async () => {
    answers.diskops_report_save = 'C:\\dziennik\\raport-1.txt'
    await open()
    fireEvent.click(screen.getByRole('button', { name: /Zaznacz kopie/ }))
    fireEvent.click(screen.getByText('Raport tekstowy'))
    const box = (await screen.findByLabelText('Treść raportu')) as HTMLTextAreaElement
    expect(box.value).toMatch(/RAPORT FIBO/)
    expect(box.value).toMatch(/Wersja FIBO:/)
    expect(box.value).toMatch(/Urlop - kopia/)
    fireEvent.click(screen.getByRole('button', { name: /Zapisz do pliku/ }))
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'diskops_report_save')).toBe(true))
    await screen.findByText(/raport-1\.txt/)
  })

  it('kwarantanna: lista z kopią, potwierdzenie i opróżnianie tylko zaznaczonych z kopią', async () => {
    answers.diskops_quarantine_list = [
      { path: 'Z:\\_FIBO_do_usuniecia\\Dania-1', name: 'Dania-1', bytes: 1e9, files: 10, orig: 'Z:\\Foto\\Dania', copy: 'D:\\FIBO\\Dania', copyExists: true },
      { path: 'Z:\\_FIBO_do_usuniecia\\Inne-2', name: 'Inne-2', bytes: 1e6, files: 1, orig: null, copy: null, copyExists: false },
    ]
    answers.diskops_quarantine_empty = [{ path: 'Z:\\_FIBO_do_usuniecia\\Dania-1', status: 'done', message: 'usunięto, kopia zweryfikowana', bytes: 1e9 }]
    render(<App />)
    tab('Porządki')
    await screen.findByLabelText('Kwarantanna')
    const btn = () => screen.getByRole('button', { name: /(Opróżnij kwarantannę|Na pewno)/ }) as HTMLButtonElement
    expect(btn().textContent).toMatch(/\(1\)/)
    fireEvent.click(btn())
    expect(invoked.some((i) => i.cmd === 'diskops_quarantine_empty')).toBe(false)
    fireEvent.click(btn())
    await waitFor(() => {
      const c = invoked.find((i) => i.cmd === 'diskops_quarantine_empty')
      expect((c!.args as { paths: string[] }).paths).toEqual(['Z:\\_FIBO_do_usuniecia\\Dania-1'])
    })
    await screen.findByText(/usunięto, kopia zweryfikowana/)
  })
})
