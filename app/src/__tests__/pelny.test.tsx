// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, configure, fireEvent, render, screen, waitFor } from '@testing-library/react'

// Na wolnym Windowsie w CI kreator potrafi się wczytywać dłużej niż domyślna sekunda.
configure({ asyncUtilTimeout: 5000 })

const invoked: { cmd: string; args?: any }[] = []
const disk = (o: object) => ({ id: 'ser:AAAA', name: 'Zdjęcia 2019', label: 'F', fs: 'NTFS', total: 2e12, mount: 'E:\\', lastSeen: 1, lastScan: 1_700_000_000, complete: true, files: 1000, bytes: 4e11, checked: 1000, unchecked: 0, cloud: 0, uniqueFiles: 12, uniqueBytes: 3e9, unresolved: 0, stats: null, online: true, nowAt: 'E:\\', ...o })
const disks = [disk({}), disk({ id: 'ser:BBBB', name: 'Kopie', nowAt: 'G:\\' }), disk({ id: 'ser:CCCC', name: 'Stary odłączony', online: false, nowAt: null })]
const analysis = { disks: 2, files: 2000, bytes: 8e11, dupGroups: 40, dupExtraFiles: 55, dupExtraBytes: 2e9, singleFiles: 900, singleBytes: 4e11, unchecked: 3, cloud: 2, special: 0, dirs: 7 }
const baseView = { stage: 1, disks: [] as string[], analysis: null as any, decisions: { dirs: {}, targetDisk: null, destRoot: 'Porzadek', dedupe: true, backupMode: 'full', backupDisk: null }, stale: { analysis: false, plan: false, dry: false }, plan: null as any, dry: null as any, busy: false }
let view: any = { ...baseView }
let hang = false
const baseBackup = { running: false, paused: false, progress: null, outcome: null, ready: false, files: 3, done: 0, skipped: 0, halted: null, batch: null, canStart: true, whyNot: null }
let backup: any = { ...baseBackup }
const baseExec = { running: false, paused: false, progress: null, outcome: null, canStart: true, whyNot: null, total: 10, done: 0, skipped: 0, undone: 0, finished: false, decision: null, librarySkipped: 0, verify: null, undo: null, skipReasons: [] }
let exec: any = { ...baseExec }
let hold: Promise<unknown> | null = null
const dir = { disk: 'ser:AAAA', dir: 'Telefon/DCIM', files: 100, bytes: 1e9, withCopy: 60, unique: 40, unchecked: 0, cloud: 0, hint: 'collect', role: 'neutral', name: null }

vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }))
vi.mock('@tauri-apps/api/core', () => ({
  invoke: async (cmd: string, args?: any) => {
    invoked.push({ cmd, args })
    switch (cmd) {
      case 'pelny_state': if (hang) return new Promise(() => {}); return view
      case 'pelny_reset': hang = false; view = { ...baseView }; return view
      case 'book_disks': return disks
      case 'book_state': return { scanning: false, paused: false, event: null, done: null, note: null }
      case 'pelny_analyze': view = { ...view, stage: 2, disks: args.disks, analysis }; return view
      case 'pelny_set_options': view = { ...view, decisions: { ...view.decisions, ...args.options }, stale: { ...view.stale, plan: !!view.plan } }; return view
      case 'pelny_set_skip': view = { ...view, decisions: { ...view.decisions, skip: args.skip ? args.files.map((f: string[]) => f.join('|')) : [] } }; return view
      case 'pelny_proposals': return [{ auto: '2025-07-12 - 2025-07-16 Split', name: view.decisions.folderNames?.['2025-07-12 - 2025-07-16 Split'] ?? '2025-07-12 - 2025-07-16 Split', files: 28, year: false, sample: ['x/a.jpg'] }, { auto: '2024', name: '2024', files: 10, year: true, sample: ['x/b.jpg'] }]
      case 'pelny_set_folder_name': view = { ...view, decisions: { ...view.decisions, folderNames: args.name ? { [args.auto]: args.name } : {} } }; return view
      case 'pelny_stage': view = { ...view, stage: args.stage }; return view
      case 'pelny_dir_copies': return { filesWithCopy: 60, planKnown: !!view.plan, places: [{ disk: 'ser:BBBB', dir: 'Foto/Londyn 2025', files: 55, bytes: 3.4e9, quarantineHere: 55, quarantineThere: 0 }], samples: [{ name: 'a.jpg', size: 4e6, others: [['ser:BBBB', 'Foto/Londyn 2025/a.jpg']] }] }
      case 'pelny_dirs': return { total: 1, rows: [{ ...dir, role: view.decisions.dirs['ser:AAAA|Telefon/DCIM']?.role ?? 'neutral' }] }
      case 'pelny_set_dirs': view = { ...view, decisions: { ...view.decisions, dirs: { 'ser:AAAA|Telefon/DCIM': { role: args.changes[0].role, name: null } } }, stale: { ...view.stale, plan: !!view.plan } }; return view
      case 'pelny_build': view = { ...view, stage: 4, stale: { ...view.stale, plan: false }, plan: { version: 1, moves: 40, dups: 55, notes: [], backupFiles: 40, backupBytes: 1e9, backupMode: 'full', backupDisk: null, violations: [{ code: 'backup_no_disk', message: 'Nie wskazano dysku na kopię zapasową jedynych egzemplarzy.', step: null }] } }; return view
      case 'pelny_steps': return [1, [{ i: 0, kind: 'move', src: { disk: 'ser:AAAA', rel: 'Telefon/DCIM/a.jpg' }, dst: { disk: 'ser:AAAA', rel: 'Porzadek/2023-11/a.jpg' }, wit: null, size: 4e6, status: '', why: '' }]]
      case 'pelny_dry_run': view = { ...view, dry: { ok: 90, skipped: 3, blocked: 2, violations: [], steps: [], space: { 'ser:BBBB': [2e9, 1e12] }, backupBytes: 1e9, sidecars: 5, warnings: [], canRun: false } }; return view
      case 'pelny_backup_state': return backup
      case 'pelny_backup_start': backup = { ...backup, running: true, progress: { phase: 'copy', filesDone: 1, filesTotal: 3, bytesDone: 3e6, bytesTotal: 9e6, current: 'Telefon/DCIM/a.jpg' } }; return backup
      case 'pelny_backup_control': if (args.cmd === 'pause') backup = { ...backup, paused: true }; return null
      case 'pelny_exec_state': return exec
      case 'pelny_exec_start': exec = { ...exec, running: true, progress: { phase: 'run', done: 3, total: 10, bytesDone: 0, bytesTotal: 0, current: 'Telefon/DCIM/d.jpg', batch: 0 } }; return exec
      case 'pelny_exec_decide': exec = { ...exec, decision: null, outcome: null }; return exec
      case 'pelny_verify': if (hold) { exec = { ...exec, progress: { phase: 'verify', done: 3, total: 10, bytesDone: 3e6, bytesTotal: 1e7, current: 'Porzadek/x.jpg', batch: 0 } }; return hold }
        exec = { ...exec, verify: { checked: 10, ok: 9, problems: ['„Porzadek/2023-11/a.jpg”: brak żywego egzemplarza o właściwej zawartości'] } }; return exec
      case 'pelny_undo': exec = { ...exec, undo: { restored: 10, problems: [] } }; return exec
      case 'pelny_empty_list': return [{ disk: 'ser:AAAA', rel: 'Telefon/DCIM/2019', path: 'E:\\Telefon\\DCIM\\2019' }, { disk: 'ser:AAAA', rel: 'Telefon/Stare', path: 'E:\\Telefon\\Stare' }]
      case 'pelny_empty_clean': return { removed: args.dirs.length, skipped: [] }
      case 'pelny_report': return 'RAPORT FIBO / Pełny porządek'
      default: return null
    }
  },
}))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: async () => null }))

afterEach(() => { cleanup(); invoked.length = 0; view = { ...baseView }; backup = { ...baseBackup }; exec = { ...baseExec } })

describe('Pełny porządek (etapy 1-4)', () => {
  it('etap 1: po kliknięciu „Skanuj” pasek postępu pojawia się od razu, z Wstrzymaj i Przerwij', async () => {
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    await screen.findByText('Zdjęcia 2019')
    const btn = screen.getAllByRole('button').find((b) => /^(Skanuj|Skanuj ponownie)$/.test(b.textContent ?? '') && !(b as HTMLButtonElement).disabled) as HTMLButtonElement
    fireEvent.click(btn)
    await screen.findByLabelText('Program pracuje')
    expect(invoked.some((i) => i.cmd === 'book_scan')).toBe(true)
    fireEvent.click(screen.getByText('Wstrzymaj'))
    expect(invoked.filter((i) => i.cmd === 'book_control').pop()?.args).toEqual({ cmd: 'pause' })
    await screen.findByLabelText('Wstrzymano')
    fireEvent.click(screen.getByText('Wznów'))
    fireEvent.click(screen.getByText('Przerwij skan'))
    expect(invoked.filter((i) => i.cmd === 'book_control').pop()?.args).toEqual({ cmd: 'cancel' })
  })

  it('etap 1: odłączony dysk nie bierze udziału, analiza dostaje tylko zaznaczone dyski', async () => {
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    await screen.findByText('Zdjęcia 2019')
    expect(screen.getByText('nie weźmie udziału')).toBeTruthy()
    expect((screen.getByLabelText('Użyj dysku Stary odłączony') as HTMLInputElement).disabled).toBe(true)
    expect(screen.getByText(/dopiero w etapie 6/)).toBeTruthy()
    const next = screen.getByRole('button', { name: 'Dalej: analiza' }) as HTMLButtonElement
    expect(next.disabled).toBe(true)
    fireEvent.click(screen.getByLabelText('Użyj dysku Zdjęcia 2019'))
    fireEvent.click(screen.getByLabelText('Użyj dysku Kopie'))
    fireEvent.click(next)
    await screen.findByText('Analiza')
    expect(invoked.find((i) => i.cmd === 'pelny_analyze')?.args).toEqual({ disks: ['ser:AAAA', 'ser:BBBB'] })
    expect((await screen.findAllByText(/55/)).length).toBeGreaterThan(0)
  })

  it('decyzje o folderze unieważniają plan, a skok wstecz zachowuje wybory; blokada planu jest widoczna', async () => {
    view = { ...baseView, stage: 3, disks: ['ser:AAAA', 'ser:BBBB'], analysis }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    await screen.findByText('Decyzje')
    const sel = await screen.findByLabelText('Decyzja dla Telefon/DCIM')
    fireEvent.change(sel, { target: { value: 'collect' } })
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'pelny_set_dirs' && i.args.changes[0].role === 'collect')).toBe(true))
    fireEvent.click(screen.getByRole('button', { name: 'Dalej: zbuduj plan' }))
    await screen.findByText(/Plan jest zablokowany/)
    expect(screen.getByText(/Nie wskazano dysku na kopię zapasową/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Próba na sucho' }))
    await screen.findByText(/Plan nie przeszedł próby/)
    expect(screen.getByText(/pliki towarzyszące: 5/)).toBeTruthy()
    // Wstecz do decyzji: wybory zostają.
    fireEvent.click(screen.getByRole('button', { name: '← Wstecz' }))
    await screen.findByText('Ustawienia ogólne')
    expect(((await screen.findByLabelText('Decyzja dla Telefon/DCIM')) as HTMLSelectElement).value).toBe('collect')
  })

  it('analiza: „Gdzie są kopie” pokazuje dysk, folder, liczbę plików i pełną ścieżkę kopii, a tabela ma opisane kolumny', async () => {
    view = { ...baseView, stage: 2, disks: ['ser:AAAA', 'ser:BBBB'], analysis }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    await screen.findByText('Analiza')
    expect(await screen.findByText('Z kopią gdzie indziej')).toBeTruthy()
    expect(screen.getByText('Plików w folderze')).toBeTruthy()
    expect(screen.getByText('Bez kopii')).toBeTruthy()
    fireEvent.click(await screen.findByRole('button', { name: /Gdzie są kopie plików z Telefon\/DCIM/ }))
    await screen.findByText(/55 \(3,4 GB\)/)
    expect(screen.getAllByText(/Foto\/Londyn 2025/).length).toBeGreaterThan(0)
    expect(screen.getByText(/Foto\/Londyn 2025\/a\.jpg/)).toBeTruthy()
    expect(screen.getByText(/Plan jeszcze nie jest zbudowany/)).toBeTruthy()
  })

  it('każdy etap mówi, co się dzieje, co zrobi następny krok i czy coś zostanie zmienione', async () => {
    for (const st of [1, 2, 3]) {
      view = { ...baseView, stage: st, disks: ['ser:AAAA'], analysis: st > 1 ? analysis : null }
      const { PelnyPorzadek } = await import('../PelnyPorzadek')
      const r = render(<PelnyPorzadek say={() => {}} />)
      const g = await screen.findByLabelText('Co dzieje się na tym etapie')
      expect(g.textContent).toMatch(/Co się teraz dzieje/)
      expect(g.textContent).toMatch(/Co zrobi następny krok/)
      expect(g.textContent).toMatch(/Nic na dyskach nie zostanie zmienione/)
      r.unmount()
    }
  })

  it('dostępność: na każdym etapie każdy przycisk, pole i tabela mają czytelną nazwę, a przyciski robiące zmiany mówią o tym', async () => {
    const plan = { version: 1, moves: 40, dups: 55, notes: [], backupFiles: 3, backupBytes: 9e6, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] }
    for (const st of [1, 2, 3, 4, 5, 6, 7]) {
      view = { ...baseView, stage: st, disks: ['ser:AAAA', 'ser:BBBB'], analysis, plan: st >= 4 ? plan : null }
      exec = { ...baseExec, done: st === 7 ? 3 : 0, finished: st === 7 }
      const { PelnyPorzadek } = await import('../PelnyPorzadek')
      const r = render(<PelnyPorzadek say={() => {}} />)
      await screen.findByLabelText('Co dzieje się na tym etapie')
      await new Promise((res) => setTimeout(res, 50))
      const name = (el: Element) => (el.getAttribute('aria-label') ?? el.textContent ?? '').trim() || el.getAttribute('title') || ''
      for (const b of r.container.querySelectorAll('button')) expect(name(b), `etap ${st}: przycisk bez nazwy`).not.toBe('')
      for (const i of r.container.querySelectorAll('input:not([type=hidden]), select, textarea')) {
        const labelled = i.getAttribute('aria-label') || i.closest('label') || (i.id && r.container.querySelector(`label[for="${i.id}"]`))
        expect(!!labelled, `etap ${st}: pole bez etykiety (${i.outerHTML.slice(0, 80)})`).toBe(true)
      }
      for (const t of r.container.querySelectorAll('table')) expect(t.querySelectorAll('th[scope=col]').length, `etap ${st}: tabela bez nagłówków kolumn`).toBeGreaterThan(0)
      r.unmount()
    }
  })

  it('etap 6: „Zacznij wykonanie” mówi wprost, że przenosi pliki, i jest nieaktywny, dopóki nie ma zgody', async () => {
    view = { ...baseView, stage: 6, disks: ['ser:AAAA', 'ser:BBBB'], analysis, plan: { version: 1, moves: 40, dups: 55, notes: [], backupFiles: 3, backupBytes: 9e6, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] } }
    exec = { ...baseExec }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    const start = (await screen.findByRole('button', { name: 'Zacznij wykonanie' })) as HTMLButtonElement
    expect(start.disabled).toBe(true)
    expect(start.title).toMatch(/zgodę/)
    expect(await screen.findByText(/dopóki nie zaznaczysz zgody/)).toBeTruthy()
    fireEvent.click(screen.getByRole('checkbox'))
    await waitFor(() => expect((screen.getByRole('button', { name: 'Zacznij wykonanie' }) as HTMLButtonElement).disabled).toBe(false))
    expect((screen.getByRole('button', { name: 'Zacznij wykonanie' }) as HTMLButtonElement).title).toMatch(/Nic nie kasuje/)
  })

  it('wczytywanie, które wisi: pokazuje licznik i po kilku sekundach „Zacznij od nowa”, które wraca do czystego kreatora bez ruszania dysków', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      hang = true
      const { PelnyPorzadek } = await import('../PelnyPorzadek')
      render(<PelnyPorzadek say={() => {}} />)
      expect(await screen.findByText(/Wczytuję zapisany stan kreatora/, { selector: 'p' })).toBeTruthy()
      expect(screen.queryByRole('button', { name: 'Zacznij od nowa' })).toBeNull()
      await act(async () => { vi.advanceTimersByTime(7000) })
      const btn = await screen.findByRole('button', { name: 'Zacznij od nowa' })
      expect(screen.getByText(/Dyski, pliki, kopie zapasowe i Księga dysków zostają bez żadnych zmian/)).toBeTruthy()
      fireEvent.click(btn)
      await waitFor(() => expect(invoked.some((i) => i.cmd === 'pelny_reset')).toBe(true))
      await screen.findByLabelText('Co dzieje się na tym etapie')
      expect(invoked.some((i) => ['pelny_exec_start', 'pelny_backup_start', 'pelny_undo'].includes(i.cmd))).toBe(false)
    } finally { hang = false; vi.useRealTimers() }
  })

  it('nieaktualna analiza i plan są oznaczone w pasku etapów', async () => {
    view = { ...baseView, stage: 2, disks: ['ser:AAAA'], analysis, stale: { analysis: true, plan: false, dry: false } }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    await screen.findByText(/Księga dysków zmieniła się po tej analizie/)
    expect(screen.getAllByText('nieaktualny po zmianie').length).toBe(1)
  })

  it('etap 5: start kopii zapasowej pokazuje postęp, wstrzymanie i brak ruszania zdjęć', async () => {
    view = { ...baseView, stage: 5, disks: ['ser:AAAA', 'ser:BBBB'], analysis, plan: { version: 1, moves: 40, dups: 55, notes: [], backupFiles: 3, backupBytes: 9e6, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] } }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    await screen.findByText('Kopia zapasowa')
    expect(screen.getByText(/Nie rusza ani nie usuwa Twoich zdjęć\. Kopie lądują w folderze/)).toBeTruthy()
    fireEvent.click(await screen.findByRole('button', { name: 'Zacznij kopię zapasową' }))
    await screen.findByText(/Kopiuję/)
    expect(screen.getByText('Telefon/DCIM/a.jpg')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Wstrzymaj' }))
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'pelny_backup_control' && i.args.cmd === 'pause')).toBe(true))
  })

  it('etap 5: blokada, gdy plan nie przeszedł próby, wyłącza start', async () => {
    backup = { ...baseBackup, canStart: false, whyNot: 'Najpierw zrób próbę na sucho (etap 4).' }
    view = { ...baseView, stage: 5, disks: ['ser:AAAA'], analysis, plan: { version: 1, moves: 1, dups: 0, notes: [], backupFiles: 1, backupBytes: 1e6, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] } }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    await screen.findByText(/Najpierw zrób próbę na sucho/)
    expect((screen.getByRole('button', { name: 'Zacznij kopię zapasową' }) as HTMLButtonElement).disabled).toBe(true)
  })

  it('etap 6: start wymaga potwierdzenia, pokazuje postęp i pytanie o kolizję z odpowiedzią „dla wszystkich”', async () => {
    const plan = { version: 1, moves: 4, dups: 6, notes: [], backupFiles: 1, backupBytes: 1e6, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] }
    view = { ...baseView, stage: 6, disks: ['ser:AAAA'], analysis, plan }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    await screen.findByText('Wykonanie')
    expect(screen.getAllByText(/Nic nie jest kasowane/).length).toBeGreaterThan(0)
    const start = (await screen.findByRole('button', { name: 'Zacznij wykonanie' })) as HTMLButtonElement
    expect(start.disabled).toBe(true)
    fireEvent.click(screen.getByLabelText(/Rozumiem: pliki zostaną przeniesione/))
    expect(start.disabled).toBe(false)
    fireEvent.click(start)
    await screen.findByText(/3 z 10 plików/)
    cleanup()
    exec = { ...baseExec, decision: { step: 2, what: 'kolizja', detail: 'Miejsce „Porzadek/a.jpg” jest już zajęte.' }, outcome: { kind: 'Decision', value: { step: 2, what: 'kolizja', detail: 'x' } } }
    render(<PelnyPorzadek say={() => {}} />)
    await screen.findByText(/Program pyta:/)
    fireEvent.click(screen.getByLabelText(/dla wszystkich takich/))
    fireEvent.click(screen.getByRole('button', { name: 'Zapisz pod nową nazwą' }))
    await waitFor(() => expect(invoked.find((i) => i.cmd === 'pelny_exec_decide')?.args).toEqual({ what: 'kolizja', answer: 'rename', all: true, step: 2 }))
  })

  it('etap 7: weryfikacja wymienia problemy, a cofnięcie wymaga potwierdzenia', async () => {
    exec = { ...baseExec, done: 10, finished: true }
    view = { ...baseView, stage: 7, disks: ['ser:AAAA'], analysis, plan: { version: 1, moves: 4, dups: 6, notes: [], backupFiles: 1, backupBytes: 1e6, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] } }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    const verifyBtn = await screen.findByRole('button', { name: 'Sprawdź wynik (SHA-256)' })
    // przycisk jest wyłączony, dopóki stan wykonania się nie wczyta; klik w wyłączony nic nie robi (to była przyczyna niestabilności)
    await waitFor(() => expect((verifyBtn as HTMLButtonElement).disabled).toBe(false))
    fireEvent.click(verifyBtn)
    await screen.findByText(/Sprawdzono 10 kroków, w porządku 9/)
    expect(screen.getByText(/brak żywego egzemplarza/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Cofnij porządki' }))
    expect(invoked.some((i) => i.cmd === 'pelny_undo')).toBe(false)
    fireEvent.click(screen.getByRole('button', { name: 'Tak, cofnij wszystko' }))
    await screen.findByText(/Cofnięto 10 kroków/)
  })

  it('etap 3: opcja folderów wyjazdów jest wyłączona domyślnie i wysyła trips do silnika', async () => {
    view = { ...baseView, stage: 3, disks: ['ser:AAAA', 'ser:BBBB'], analysis }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    const box = (await screen.findByLabelText('Foldery wyjazdów')) as HTMLInputElement
    expect(box.checked).toBe(false)
    fireEvent.click(box)
    await waitFor(() => expect(invoked.find((i) => i.cmd === 'pelny_set_options')?.args.options.trips).toBe(true))
    await waitFor(() => expect((screen.getByLabelText('Foldery wyjazdów') as HTMLInputElement).checked).toBe(true))
  })

  it('etap 7: sprawdzanie pokazuje postęp, blokuje cofanie i da się je przerwać', async () => {
    let stop!: (e: unknown) => void
    hold = new Promise((_, no) => { stop = no })
    exec = { ...baseExec, done: 10, finished: true }
    view = { ...baseView, stage: 7, disks: ['ser:AAAA'], analysis, plan: { version: 1, moves: 4, dups: 6, notes: [], backupFiles: 1, backupBytes: 1e6, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] } }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    const b = await screen.findByRole('button', { name: 'Sprawdź wynik (SHA-256)' })
    await waitFor(() => expect((b as HTMLButtonElement).disabled).toBe(false))
    fireEvent.click(b)
    await screen.findByText(/Porzadek\/x\.jpg/)
    expect((screen.getByRole('button', { name: 'Cofnij porządki' }) as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: 'Przerwij sprawdzanie' }))
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'pelny_exec_control' && i.args.cmd === 'cancel')).toBe(true))
    stop('Sprawdzanie przerwane.')
    hold = null
    await screen.findByText(/Sprawdzanie przerwane/)
    expect(screen.queryByRole('button', { name: 'Przerwij sprawdzanie' })).toBeNull()
  })

  it('etap 7: puste foldery najpierw tylko lista, usuwa dopiero kliknięcie i tylko zaznaczone', async () => {
    exec = { ...baseExec, done: 10, finished: true }
    view = { ...baseView, stage: 7, disks: ['ser:AAAA'], analysis, plan: { version: 1, moves: 4, dups: 6, notes: [], backupFiles: 1, backupBytes: 1e6, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] } }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    const show = await screen.findByRole('button', { name: 'Pokaż puste foldery' })
    await waitFor(() => expect((show as HTMLButtonElement).disabled).toBe(false))
    fireEvent.click(show)
    await screen.findByLabelText(/Usuń pusty folder E:\\Telefon\\Stare/)
    expect(invoked.some((i) => i.cmd === 'pelny_empty_clean')).toBe(false)
    fireEvent.click(screen.getByLabelText(/Usuń pusty folder E:\\Telefon\\Stare/))
    fireEvent.click(screen.getByRole('button', { name: 'Usuń zaznaczone do Kosza' }))
    await screen.findByText(/Usunięto puste foldery: 1/)
    expect(invoked.find((i) => i.cmd === 'pelny_empty_clean')?.args).toEqual({ dirs: [['ser:AAAA', 'Telefon/DCIM/2019']] })
  })

  it('etap 4: odznaczenie kroku zapisuje pominięcie, przebudowuje plan i pokazuje listę pominiętych z możliwością przywrócenia', async () => {
    view = { ...baseView, stage: 4, disks: ['ser:AAAA'], analysis, plan: { version: 1, moves: 40, dups: 55, notes: [], backupFiles: 40, backupBytes: 1e9, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] } }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    fireEvent.click(await screen.findByLabelText('Wykonaj krok dla Telefon/DCIM/a.jpg'))
    await waitFor(() => expect(invoked.find((i) => i.cmd === 'pelny_set_skip')?.args).toEqual({ files: [['ser:AAAA', 'Telefon/DCIM/a.jpg']], skip: true }))
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'pelny_build')).toBe(true))
    await screen.findByText(/Pominięte przez Ciebie \(1\)/)
    fireEvent.click(screen.getByRole('button', { name: 'Przywróć do planu' }))
    await waitFor(() => expect(invoked.filter((i) => i.cmd === 'pelny_set_skip').pop()?.args.skip).toBe(false))
  })

  it('etap 4: propozycje wyjazdów, zmiana nazwy przebudowuje plan', async () => {
    view = { ...baseView, stage: 4, disks: ['ser:AAAA'], analysis, decisions: { ...baseView.decisions, trips: true }, plan: { version: 1, moves: 40, dups: 55, notes: [], backupFiles: 40, backupBytes: 1e9, backupMode: 'full', backupDisk: 'ser:BBBB', violations: [] } }
    const { PelnyPorzadek } = await import('../PelnyPorzadek')
    render(<PelnyPorzadek say={() => {}} />)
    const inp = (await screen.findByLabelText('Nazwa folderu dla 2025-07-12 - 2025-07-16 Split')) as HTMLInputElement
    expect(inp.value).toBe('2025-07-12 - 2025-07-16 Split')
    expect(screen.getByText('rok')).toBeTruthy()
    fireEvent.change(inp, { target: { value: 'Chorwacja 2025' } })
    fireEvent.blur(inp)
    await waitFor(() => expect(invoked.find((i) => i.cmd === 'pelny_set_folder_name')?.args).toEqual({ auto: '2025-07-12 - 2025-07-16 Split', name: 'Chorwacja 2025' }))
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'pelny_build')).toBe(true))
  })
})
