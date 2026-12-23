import { Fragment, useCallback, useEffect, useRef, useState } from 'react'
import { listen } from '@tauri-apps/api/event'
import { quickSummary, runQuick } from './pelnyQuick'
import { ProgressPanel } from './ProgressPanel'
import { pl } from './pl'
import {
  bookControl, bookDisks, bookScan, bookState, diskopsReportSave,
  pelnyAnalyze, pelnyApplyHints, pelnyDirCopies, pelnyBackupControl, pelnyExecControl, pelnyExecDecide, pelnyExecStart, pelnyExecState, pelnyUndo, pelnyVerify, pelnyBackupStart, pelnyBackupState, pelnyBuild, pelnyCancel, pelnyDirs, pelnyDryRun, pelnyEmptyClean, pelnyEmptyList, pelnyReport, pelnyReset, pelnySetDirs, pelnySetFolderName, pelnyProposals, pelnySetSkip, pelnySetOptions, pelnyStage, pelnyState, pelnySteps,
  type BookDisk, type BookEvent, type PelnyBackup, type PelnyEmptyRow, type PelnyProposal, type PelnySweep, type PelnyExec, type PelnyDir, type PelnyDirCopies, type PelnyRole, type PelnyStep, type PelnyView,
} from './api'

/**
 * Pełny porządek, etapy 1-5: Dyski, Analiza, Decyzje, Plan (z próbą na sucho), Kopia zapasowa.
 * Kreator NIE rusza ani nie usuwa zdjęć. Czyta Księgę dysków, buduje plan, sprawdza go jako całość, robi próbę na sucho (odczyt) i kopię zapasową jedynych egzemplarzy (zapis tylko w folderze _FIBO_kopia).
 * Wybory zostają przy skakaniu między etapami, a etapy, których podstawa się zmieniła, są oznaczane jako nieaktualne.
 */
const fmt = (n: number) => Math.round(n).toLocaleString('pl-PL')
const cnt = (n: number, one: string, few: string, many: string) => `${fmt(n)} ${pl(n, one, few, many)}`
const size = (n: number) => n >= 1e12 ? `${(n / 1e12).toFixed(2).replace('.', ',')} TB` : n >= 1e9 ? `${(n / 1e9).toFixed(n >= 1e11 ? 0 : 1).replace('.', ',')} GB` : n >= 1e6 ? `${(n / 1e6).toFixed(n >= 1e8 ? 0 : 1).replace('.', ',')} MB` : `${Math.max(0, Math.round(n / 1e3))} KB`
const EMPTY_EV: BookEvent = { phase: 'list', disk: '', diskName: '', item: 0, items: 1, done: 0, total: 0, bytesDone: 0, bytesTotal: 0, current: '' }
const day = (t: number | null) => (t ? new Date(t * 1000).toLocaleDateString('pl-PL') : 'nigdy')

const STAGES: [number, string, string][] = [[1, '1. Dyski', 'które dyski'], [2, '2. Analiza', 'duplikaty i foldery'], [3, '3. Decyzje', 'Twoje wybory'], [4, '4. Plan', 'próba na sucho'], [5, '5. Kopia', 'zapasowa'], [6, '6. Wykonanie', 'partie, pauza'], [7, '7. Weryfikacja', 'raport, cofnij']]
const ROLES: [PelnyRole, string][] = [['neutral', 'bez decyzji'], ['good', 'zachowaj (najlepsze miejsce)'], ['collect', 'zbierz do uporządkowanych'], ['exclude', 'wyklucz z planu']]

export function PelnyPorzadek({ say, onBusy }: { say: (m: string, kind?: 'ok' | 'err') => void; onBusy?: (b: boolean) => void }) {
  const [view, setView] = useState<PelnyView | null>(null)
  const [disks, setDisks] = useState<BookDisk[]>([])
  const [pick, setPick] = useState<Set<string>>(new Set())
  const [busy, setBusy] = useState('')
  const [err, setErr] = useState('')
  const [scan, setScan] = useState<BookEvent | null>(null)
  const [scanPaused, setScanPaused] = useState(false)
  const [rep, setRep] = useState('')
  const [repSaved, setRepSaved] = useState('')
  const [resetAsk, setResetAsk] = useState(false)
  const [quickStep, setQuickStep] = useState('')
  const [quickNote, setQuickNote] = useState('')
  const [loadSecs, setLoadSecs] = useState(0)
  const alive = useRef(true)

  const names = (id: string | null) => (id ? disks.find((d) => d.id === id)?.name ?? id : '')
  const stage = view?.stage ?? 1

  const reloadDisks = useCallback(async () => { try { setDisks(await bookDisks()) } catch (e) { setErr(String(e)) } }, [])
  useEffect(() => {
    alive.current = true
    pelnyState().then((v) => { if (alive.current) { setView(v); setPick(new Set(v.disks)) } }).catch((e) => setErr(String(e)))
    reloadDisks()
    bookState().then((s) => { if (alive.current && s?.scanning) { setScan(s.event ?? EMPTY_EV); setScanPaused(!!s.paused) } }).catch(() => {})
    const subs = [
      listen<BookEvent>('book-progress', (e) => setScan(e.payload)),
      listen('book-done', () => { setScan(null); setScanPaused(false); reloadDisks() }),
    ]
    return () => { alive.current = false; subs.forEach((p) => p.then((f) => f())) }
  }, [reloadDisks])
  useEffect(() => { onBusy?.(!!busy) }, [busy, onBusy])
  // Licznik czasu wczytywania: po kilku sekundach pojawia się wyjście („Zacznij od nowa”), żeby ekran nigdy nie wisiał bez drogi dalej.
  useEffect(() => { if (view) return; const t = setInterval(() => setLoadSecs((x) => x + 1), 1000); return () => clearInterval(t) }, [view])

  const run = async <T,>(label: string, f: () => Promise<T>): Promise<T | undefined> => {
    setErr(''); setBusy(label)
    try { return await f() } catch (e) { setErr(String(e)); return undefined } finally { if (alive.current) setBusy('') }
  }
  const apply = (v?: PelnyView) => { if (v) setView(v) }
  const go = async (s: number) => { const v = await run('stage', () => pelnyStage(s)); apply(v) }

  // Pasek pojawia się od razu po kliknięciu, nie dopiero po pierwszym zdarzeniu ze skanera.
  const startScan = async (root: string, name: string) => {
    setErr(''); setScanPaused(false); setScan({ ...EMPTY_EV, diskName: name })
    try { await bookScan([root], false) } catch (e) { setScan(null); setErr(String(e)) }
  }
  const scanControl = (cmd: 'pause' | 'resume' | 'cancel') => { bookControl(cmd); if (cmd === 'pause') setScanPaused(true); if (cmd === 'resume') setScanPaused(false) }

  const analyze = async () => {
    const v = await run('Analizuję spis dysków…', () => pelnyAnalyze([...pick]))
    apply(v)
  }

  // „Jedno kliknięcie”: tylko skan, analiza i plan (odczyt). Wykonanie, kopia zapasowa i usuwanie pozostają osobnymi, jawnymi krokami.
  const quick = async () => {
    setErr(''); setQuickNote(''); setBusy('Jedno kliknięcie…')
    try {
      const r = await runQuick({
        disks: () => bookDisks(),
        scan: async (roots) => { let fin: () => void = () => {}; const done = new Promise<void>((res) => { fin = res }); const un = await listen('book-done', () => fin()); try { await bookScan(roots, false); await done } finally { un() } },
        analyze: (ids) => pelnyAnalyze(ids),
        hints: () => pelnyApplyHints(),
        options: (o) => pelnySetOptions(o),
        build: () => pelnyBuild(),
        dry: () => pelnyDryRun(),
      }, setQuickStep)
      if (r.ok) { apply(r.view); const q = quickSummary(r, names); setQuickNote(q.text); if (q.blocked) setErr('Plan z jednego kliknięcia jest zablokowany: sprawdź etap 4.') }
      else setErr(r.reason)
      await reloadDisks()
    } catch (e) { setErr(String(e)) } finally { setQuickStep(''); if (alive.current) setBusy('') }
  }

  const copyText = async (text: string) => {
    try { await navigator.clipboard.writeText(text); return true } catch { /* awaryjnie */ }
    const a = document.createElement('textarea'); a.value = text; document.body.appendChild(a); a.select()
    try { return document.execCommand('copy') } finally { a.remove() }
  }
  const showReport = async () => { try { setRep(await pelnyReport()) } catch (e) { setRep(`Nie udało się zrobić raportu: ${e}`) } }

  if (!view) return (
    <div className="dc">
      <div className="head"><div><h1 className="h1">Pełny porządek</h1><p className="sub">Wczytuję zapisany stan kreatora… ({loadSecs} s)</p></div></div>
      <ProgressPanel title="Wczytuję zapisany stan kreatora" indeterminate note="Program odczytuje zapisany wcześniej spis i Twoje wybory z dysku tego komputera. Nic nie jest zmieniane na Twoich dyskach. Przy bardzo dużych spisach to może potrwać." />
      {err && <div className="verdict warn" role="alert"><div>{err}</div></div>}
      {(loadSecs >= 6 || err) && (
        <div className="sec" role="note">
          <b>Wczytywanie trwa dłużej niż zwykle.</b>
          <p className="muted" style={{ margin: '6px 0' }}>Możesz poczekać albo zacząć kreator od nowa. „Zacznij od nowa” kasuje tylko Twoje wybory i plan w kreatorze. Dyski, pliki, kopie zapasowe i Księga dysków zostają bez żadnych zmian.</p>
          <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap' }}>
            <button title="Próbuje jeszcze raz odczytać zapisany stan. Niczego nie zmienia." onClick={() => { setErr(''); setLoadSecs(0); pelnyState().then((v) => { if (alive.current) { setView(v); setPick(new Set(v.disks)) } }).catch((e) => setErr(String(e))) }}>Spróbuj ponownie</button>
            <button className="danger" title="Czyści wybory i plan w kreatorze. Dyski, pliki i Księga dysków zostają bez zmian." onClick={() => { setErr(''); pelnyReset().then((v) => { if (alive.current) { setView(v); setPick(new Set()) } }).catch((e) => setErr(String(e))) }}>Zacznij od nowa</button>
          </div>
        </div>
      )}
    </div>
  )

  const stale = (s: number) => (s === 2 && view.stale.analysis) || (s === 4 && (view.stale.plan || (view.plan && view.stale.dry && !!view.dry)))
  const reached = (s: number) => s === 1 || (s >= 2 && !!view.analysis) || (s >= 4 && !!view.plan)
  const stepper = (
    <div className="pp-steps" role="navigation" aria-label="Etapy">
      {STAGES.map(([n, t, sub]) => (
        <button key={n} className={`${stage === n ? 'cur' : ''}${stale(n) ? ' stale' : ''}`} disabled={!!busy || (n > 1 && !view.analysis && n !== stage) || (n >= 5 && !view.plan)} aria-current={stage === n ? 'step' : undefined} onClick={() => go(n)}>
          <b>{t}</b><small>{stale(n) ? 'nieaktualny po zmianie' : reached(n) ? sub : sub}</small>
        </button>
      ))}
    </div>
  )
  const banner = (
    <div className="verdict ok" role="note"><span style={{ fontSize: 20 }}>✓</span><div>Etapy 1-5 niczego nie ruszają: plan jest sprawdzany na papierze i w próbie na sucho (sam odczyt), a jedyne, co zapisują na dysku, to kopia zapasowa jedynych egzemplarzy w folderze „_FIBO_kopia”. Zdjęcia zaczynają się przenosić dopiero w etapie 6, po Twoim wyraźnym potwierdzeniu. Niczego nie kasujemy: oryginały i duplikaty idą do kwarantanny, którą można cofnąć.</div></div>
  )

  /* ===== Etap 1: Dyski ===== */
  const online = disks.filter((d) => d.online)
  const stage1 = (
    <>
      <div className="head"><div><h1 className="h1">Pełny porządek</h1><p className="sub">Wybierz dyski, które mają wziąć udział. Kopie na dyskach odłączonych nie są ruszane i nie liczą się jako kopie (nie da się ich sprawdzić).</p></div></div>
      <div className="sec" style={{ borderColor: 'var(--accent)' }}>
        <b>Jedno kliknięcie</b>
        <p className="muted" style={{ margin: '4px 0 8px', fontSize: 13 }}>Program zeskanuje wszystkie podłączone dyski, znajdzie duplikaty i foldery zbiorcze, zaproponuje wyjazdy, wydarzenia i foldery lat i zrobi próbę na sucho. Tylko odczyt i plan: nic nie jest przenoszone, kopiowane ani usuwane, dopóki sam tego nie zatwierdzisz w kolejnych etapach.</p>
        <button className="hook" title="Skanuje podłączone dyski, szuka duplikatów i buduje plan z próbą na sucho. Tylko odczyt, nic nie jest zmieniane." disabled={!!busy || !!scan || online.length === 0} onClick={quick}>Przeanalizuj wszystko i przygotuj plan</button>
        {quickStep && <span className="muted" role="status" style={{ marginLeft: 10, fontSize: 13 }}>{quickStep}</span>}
        {quickNote && <p role="status" style={{ margin: '8px 0 0' }}>{quickNote}</p>}
      </div>
      {banner}
      {disks.length === 0 && <div className="sec"><b>Księga dysków jest pusta.</b><p className="muted" style={{ margin: '6px 0 0' }}>Zeskanuj dyski w zakładce „Księga dysków” albo przyciskiem poniżej, gdy dysk jest podłączony.</p></div>}
      <div style={{ display: 'grid', gap: 12 }}>
        {disks.map((d) => (
          <div key={d.id} className="sec" style={{ margin: 0, opacity: d.online ? 1 : 0.65 }}>
            <h3 style={{ marginBottom: 4 }}>
              <label style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                <input type="checkbox" disabled={!d.online || !d.lastScan} checked={pick.has(d.id)} aria-label={`Użyj dysku ${d.name}`} onChange={(e) => setPick((p) => { const n = new Set(p); if (e.target.checked) n.add(d.id); else n.delete(d.id); return n })} />
                <span>{d.name}</span>
              </label>
              <span className={`chip sm ${d.online ? 'ok' : ''}`} style={{ marginLeft: 'auto' }}>{d.online ? `podłączony ${d.nowAt ?? ''}` : 'odłączony'}</span>
            </h3>
            <div className="muted" style={{ fontSize: 13 }}>{cnt(d.files, 'plik', 'pliki', 'plików')} · {size(d.bytes)} · ostatni skan: {day(d.lastScan)} {d.lastScan ? (d.complete ? '(cały dysk)' : '(niepełny)') : ''}</div>
            <div style={{ margin: '8px 0', display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              {!d.lastScan && <span className="chip sm warn">jeszcze nieskanowany</span>}
              {d.lastScan && !d.complete && <span className="chip sm warn">skan niepełny: kopie mogą być niewidoczne</span>}
              {d.unresolved > 0 && <span className="chip sm warn">{fmt(d.unresolved)} czeka na potwierdzenie SHA-256 (nie ruszane)</span>}
              {d.cloud > 0 && <span className="chip sm">{fmt(d.cloud)} tylko w chmurze (nie ruszane)</span>}
              {!d.online && <span className="chip sm">nie weźmie udziału</span>}
            </div>
            <button className={d.lastScan ? undefined : 'hook'} disabled={!d.online || !!scan || !d.nowAt} title="Czyta ten dysk i zapisuje jego spis. Nie zmienia, nie przenosi i nie usuwa żadnego pliku." onClick={() => startScan(d.nowAt as string, d.name)}>{d.lastScan ? 'Skanuj ponownie' : 'Skanuj'}</button>
          </div>
        ))}
      </div>
      {scan && (
        <ProgressPanel
          title={`${scan.phase === 'list' ? 'Szukam plików' : scan.phase === 'read' ? 'Czytam zmienione pliki' : scan.phase === 'confirm' ? 'Potwierdzam kopie (SHA-256)' : scan.phase === 'save' ? 'Zapisuję spis' : 'Przygotowuję skan'}${scan.items > 1 ? ` (dysk ${scan.item + 1} z ${scan.items})` : ''}${scan.diskName ? `: ${scan.diskName}` : ''}`}
          done={scan.done} total={scan.phase === 'list' ? 0 : scan.total} bytesDone={scan.bytesDone} bytesTotal={scan.phase === 'list' ? 0 : scan.bytesTotal}
          indeterminate={scan.phase === 'list' || (!scan.total && !scan.bytesTotal)} current={scan.current} paused={scanPaused}
          onPause={() => scanControl('pause')} onResume={() => scanControl('resume')} onCancel={() => scanControl('cancel')} cancelLabel="Przerwij skan"
          note="Tylko odczyt. Przerwanie, wyłączenie komputera albo odłączenie dysku niczego nie psuje: zapisany spis zostaje, a kolejny skan nie czyta ponownie niezmienionych plików."
        />
      )}
      {online.length > 0 && pick.size === 0 && <p className="muted">Zaznacz co najmniej jeden podłączony, zeskanowany dysk.</p>}
    </>
  )

  /* ===== Etap 2 i 3: foldery ===== */
  const a = view.analysis
  const stage2 = a && (
    <>
      <div className="head"><div><h1 className="h1">Analiza</h1><p className="sub">Co jest na wybranych dyskach i gdzie są kopie. Kopią jest plik o identycznym pełnym SHA-256 na podłączonym dysku; kwarantanna, folder kopii zapasowej, kosz i pliki tylko w chmurze kopią nie są.</p></div></div>
      {view.stale.analysis && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>Księga dysków zmieniła się po tej analizie (nowy skan). Wyniki mogą być nieaktualne. Twoje wybory zostały zachowane. <button className="hook" disabled={!!busy} onClick={analyze}>Przelicz analizę</button></div></div>}
      <div style={{ display: 'grid', gap: 12, gridTemplateColumns: 'repeat(auto-fill,minmax(210px,1fr))' }}>
        <div className="kpi"><small>Pliki w analizie</small><b>{fmt(a.files)}</b><em>{size(a.bytes)} na {fmt(a.disks)} dyskach</em></div>
        <div className="kpi"><small>Duplikaty</small><b>{fmt(a.dupExtraFiles)}</b><em>nadmiarowych plików w {fmt(a.dupGroups)} zdjęciach, {size(a.dupExtraBytes)} do odzyskania. Gdzie dokładnie leżą kopie, pokaże tabela poniżej (przycisk „Gdzie są kopie”).</em></div>
        <div className="kpi"><small>Jedyne egzemplarze</small><b>{fmt(a.singleFiles)}</b><em>{size(a.singleBytes)}: tych pilnujemy najbardziej</em></div>
        <div className="kpi"><small>Nie ruszane</small><b>{fmt(a.unchecked + a.cloud)}</b><em>{fmt(a.unchecked)} bez pełnego SHA-256, {fmt(a.cloud)} tylko w chmurze</em></div>
      </div>
      {a.special > 0 && <p className="muted" style={{ fontSize: 13 }}>{fmt(a.special)} plików leży w kwarantannie, folderze kopii zapasowej albo koszu. Nie są kopiami i nie są ruszane.</p>}
      <div className="sec"><h3>Foldery z kopiami</h3><p className="muted" style={{ margin: '0 0 8px' }}>Tu już możesz coś zdecydować (zachować, zebrać, wykluczyć, nazwać). Decyzje zostają przy przechodzeniu między etapami.</p>
        <DirTable view={view} disks={disks} onView={setView} onErr={setErr} onlyCopiesDefault /></div>
    </>
  )

  const d = view.decisions
  const selDisks = disks.filter((x) => view.disks.includes(x.id))
  const stage3 = (
    <>
      <div className="head"><div><h1 className="h1">Decyzje</h1><p className="sub">Powiedz, które foldery są najlepszym miejscem, które zbierać i gdzie, a które w ogóle zostawić. Każda zmiana unieważnia plan i próbę na sucho (zobaczysz to w etapie 4).</p></div></div>
      <div className="sec">
        <h3>Ustawienia ogólne</h3>
        <div style={{ display: 'grid', gap: 10, gridTemplateColumns: 'repeat(auto-fill,minmax(260px,1fr))' }}>
          <label>Dysk docelowy dla zbieranych plików<br />
            <select aria-label="Dysk docelowy" value={d.targetDisk ?? ''} onChange={async (e) => apply(await run('opt', () => pelnySetOptions({ targetDisk: e.target.value || null, destRoot: d.destRoot, dedupe: d.dedupe, backupMode: d.backupMode, backupDisk: d.backupDisk })))}>
              <option value="">Każdy plik zostaje na swoim dysku</option>
              {selDisks.map((x) => <option key={x.id} value={x.id}>{x.name}</option>)}
            </select></label>
          <label>Folder główny porządku<br />
            <input aria-label="Folder główny porządku" defaultValue={d.destRoot} key={d.destRoot} onBlur={async (e) => { if (e.target.value !== d.destRoot) apply(await run('opt', () => pelnySetOptions({ targetDisk: d.targetDisk, destRoot: e.target.value, dedupe: d.dedupe, backupMode: d.backupMode, backupDisk: d.backupDisk }))) }} /></label>
        </div>
        <label style={{ display: 'flex', gap: 8, alignItems: 'center', margin: '10px 0 0' }}><input type="checkbox" aria-label="Foldery wyjazdów" checked={!!d.trips} onChange={async (e) => apply(await run('opt', () => pelnySetOptions({ targetDisk: d.targetDisk, destRoot: d.destRoot, dedupe: d.dedupe, backupMode: d.backupMode, backupDisk: d.backupDisk, trips: e.target.checked })))} /> Układaj zdjęcia po wyjazdach i wydarzeniach: wyjazd (miejsce z GPS i data, np. „2025-07-12 - 2025-07-16 Split”), dzień z wieloma zdjęciami (np. „2025-05-24 Gliwice”), a pozostałe do folderu roku. Wyłączone = foldery miesięcy.</label>
        <label style={{ display: 'flex', gap: 8, alignItems: 'center', margin: '10px 0 0' }}><input type="checkbox" checked={d.dedupe} onChange={async (e) => apply(await run('opt', () => pelnySetOptions({ targetDisk: d.targetDisk, destRoot: d.destRoot, dedupe: e.target.checked, backupMode: d.backupMode, backupDisk: d.backupDisk })))} /> Duplikaty trafiają do kwarantanny (zostaje zawsze jedna kopia, nic nie jest kasowane)</label>
      </div>
      <div className="sec">
        <h3>Kopia zapasowa przed ruszeniem plików</h3>
        <label style={{ display: 'flex', gap: 8, alignItems: 'flex-start', margin: '4px 0' }}><input type="radio" name="bm" checked={d.backupMode === 'full'} onChange={async () => apply(await run('opt', () => pelnySetOptions({ targetDisk: d.targetDisk, destRoot: d.destRoot, dedupe: d.dedupe, backupMode: 'full', backupDisk: d.backupDisk })))} /> <span><b>Pełna kopia jedynych kopii</b> (domyślnie). Każdy plik, który ma tylko jeden egzemplarz i zostanie przeniesiony, dostaje przed ruszeniem kopię na wskazanym dysku, sprawdzoną SHA-256.</span></label>
        <label style={{ display: 'flex', gap: 8, alignItems: 'flex-start', margin: '4px 0' }}><input type="radio" name="bm" checked={d.backupMode === 'index'} onChange={async () => apply(await run('opt', () => pelnySetOptions({ targetDisk: d.targetDisk, destRoot: d.destRoot, dedupe: d.dedupe, backupMode: 'index', backupDisk: d.backupDisk })))} /> <span><b>Tylko spis</b>. Dozwolone wyłącznie, gdy wszystkie przenosiny zostają na jednym dysku (na przykład dysk docelowy to „każdy plik zostaje na swoim dysku”).</span></label>
        {d.backupMode === 'full' && (
          <label style={{ display: 'block', marginTop: 8 }}>Dysk na kopię zapasową (musi być inny niż dysk kopiowanych plików)<br />
            <select aria-label="Dysk kopii zapasowej" value={d.backupDisk ?? ''} onChange={async (e) => apply(await run('opt', () => pelnySetOptions({ targetDisk: d.targetDisk, destRoot: d.destRoot, dedupe: d.dedupe, backupMode: d.backupMode, backupDisk: e.target.value || null })))}>
              <option value="">Wybierz dysk…</option>
              {online.map((x) => <option key={x.id} value={x.id}>{x.name}</option>)}
            </select></label>
        )}
      </div>
      <div className="sec">
        <h3>Foldery</h3>
        <div style={{ marginBottom: 8 }}><button disabled={!!busy} onClick={async () => { apply(await run('hints', pelnyApplyHints)); say('Zastosowano podpowiedzi tam, gdzie nie było jeszcze decyzji.', 'ok') }}>Zastosuj podpowiedzi (nazwy i zawartość folderów)</button> <span className="muted" style={{ fontSize: 13 }}>(DCIM, Telefon, Pobrane oraz foldery ze zdjęciami z wielu miejsc i dat, nawet o przypadkowej nazwie → zbierz; nazwa z rokiem i miejscem → zachowaj; tylko tam, gdzie nie ma jeszcze Twojej decyzji)</span></div>
        <DirTable view={view} disks={disks} onView={setView} onErr={setErr} />
      </div>
    </>
  )

  /* ===== Etap 4: Plan ===== */
  const p = view.plan
  const dry = view.dry
  const planFresh = p && !view.stale.plan
  const stage4 = (
    <>
      <div className="head"><div><h1 className="h1">Plan</h1><p className="sub">Plan jest wersjonowany i sprawdzany jako całość: po jego wykonaniu każde zdjęcie musi mieć żywy egzemplarz. Próba na sucho sprawdza dyski, pliki i miejsce, nic nie zmienia. Pełną zawartość każdej kopii (SHA-256) program sprawdza przy wykonaniu, tuż przed ruszeniem duplikatu.</p></div></div>
      {p && view.stale.plan && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>Ten plan powstał przed ostatnią zmianą decyzji albo analizy. Zbuduj go ponownie, zanim uwierzysz w liczby poniżej.</div></div>}
      <div className="sec">
        <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', alignItems: 'center' }}>
          <button className={planFresh ? undefined : 'hook'} title="Układa listę kroków na papierze i sprawdza ją. Nie rusza żadnych plików." disabled={!!busy} onClick={async () => apply(await run('Buduję plan…', pelnyBuild))}>{p ? 'Zbuduj plan ponownie' : 'Zbuduj plan'}</button>
          <button className={planFresh && (!dry || view.stale.dry) ? 'hook' : undefined} title="Sprawdza na dyskach, czy każdy krok planu da się wykonać. Niczego nie zmienia." disabled={!!busy || !p} onClick={async () => { const v = await run('Próba na sucho: czytam dyski…', pelnyDryRun); apply(v) }}>Próba na sucho</button>
          {busy.startsWith('Próba') && <button className="danger" onClick={() => pelnyCancel()}>Przerwij</button>}
          {busy && busy !== 'stage' && busy !== 'opt' && <span className="muted" role="status">{busy}</span>}
        </div>
      </div>
      {p && (
        <>
          <div style={{ display: 'grid', gap: 12, gridTemplateColumns: 'repeat(auto-fill,minmax(210px,1fr))' }}>
            <div className="kpi"><small>Wersja planu</small><b>{p.version}</b><em>{planFresh ? 'aktualny' : 'nieaktualny'}</em></div>
            <div className="kpi"><small>Przeniesienia</small><b>{fmt(p.moves)}</b><em>jedyne egzemplarze do uporządkowanych folderów</em></div>
            <div className="kpi"><small>Duplikaty do kwarantanny</small><b>{fmt(p.dups)}</b><em>zostaje zawsze świadek (kopia)</em></div>
            <div className="kpi"><small>Kopia zapasowa</small><b>{fmt(p.backupFiles)}</b><em>{p.backupMode === 'full' ? `${size(p.backupBytes)} na dysku ${names(p.backupDisk) || '(nie wybrano)'}` : 'tylko spis'}</em></div>
          </div>
          {p.violations.length > 0 && (
            <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div><b>Plan jest zablokowany (nic nie zostało ruszone):</b>
              <ul style={{ margin: '6px 0 0', paddingLeft: 20 }}>{p.violations.slice(0, 12).map((v, i) => <li key={i}>{v.message}</li>)}</ul>
              {p.violations.length > 12 && <div className="muted">… i {p.violations.length - 12} kolejnych</div>}</div></div>
          )}
          {p.violations.length === 0 && <div className="verdict ok" role="status"><span style={{ fontSize: 20 }}>✓</span><div>Kontrola całości planu: żadne zdjęcie nie straci ostatniego egzemplarza.</div></div>}
          {p.notes.map((n, i) => <p key={i} className="muted" style={{ fontSize: 13 }}>{n}</p>)}
        </>
      )}
      {dry && (
        <div className="sec" role="status" style={{ borderColor: dry.canRun && !view.stale.dry ? 'var(--ok)' : 'var(--warn)' }}>
          <h3>Wynik próby na sucho{view.stale.dry ? ' (nieaktualny: plan się zmienił)' : ''}</h3>
          <div>W porządku: <b>{fmt(dry.ok)}</b> · pominięte (zmienione albo zajęte): <b>{fmt(dry.skipped)}</b> · zablokowane: <b>{fmt(dry.blocked)}</b> · pliki towarzyszące: {fmt(dry.sidecars)}</div>
          {Object.entries(dry.space).map(([disk, [need, free]]) => <div key={disk} className="muted" style={{ fontSize: 13 }}>Miejsce na {names(disk)}: potrzeba {size(need)} (z zapasem 5%), wolne {free == null ? 'nieznane' : size(free)}</div>)}
          {dry.warnings.map((w, i) => <div key={i} className="muted" style={{ fontSize: 13 }}>Uwaga: {w}</div>)}
          {dry.violations.length > 0 && <ul style={{ margin: '8px 0 0', paddingLeft: 20 }}>{dry.violations.slice(0, 12).map((v, i) => <li key={i}>{v.message}</li>)}</ul>}
          <p style={{ margin: '8px 0 0' }}><b>{dry.canRun ? 'Plan przeszedł próbę. Następny krok: kopia zapasowa (etap 5).' : 'Plan nie przeszedł próby: popraw decyzje i zbuduj go ponownie.'}</b></p>
        </div>
      )}
      {p && view.decisions.trips && <Proposals view={view} busy={!!busy} onName={async (auto, name) => { const v = await run('Aktualizuję plan…', async () => { await pelnySetFolderName(auto, name); return pelnyBuild() }); apply(v) }} />}
      {p && <StepList view={view} names={names} onSkip={async (files, skip) => { const v = await run('Aktualizuję plan…', async () => { await pelnySetSkip(files, skip); return pelnyBuild() }); apply(v) }} />}
      {p && (view.decisions.skip?.length ?? 0) > 0 && (
        <div className="sec">
          <h3>Pominięte przez Ciebie ({view.decisions.skip!.length})</h3>
          <p className="muted" style={{ fontSize: 13, margin: '0 0 6px' }}>Te pliki zostają dokładnie tam, gdzie są: nie zostaną przeniesione ani odłożone do kwarantanny.</p>
          <ul style={{ listStyle: 'none', padding: 0, margin: 0 }}>
            {view.decisions.skip!.slice(0, 200).map((k) => { const [disk, ...rest] = k.split('|'); const rel = rest.join('|'); return (
              <li key={k} style={{ display: 'flex', gap: 8, alignItems: 'center' }}><bdi className="mono" style={{ fontSize: 13 }}>{names(disk)}: {rel}</bdi><button disabled={!!busy} onClick={async () => { const v = await run('Aktualizuję plan…', async () => { await pelnySetSkip([[disk, rel]], false); return pelnyBuild() }); apply(v) }}>Przywróć do planu</button></li>
            ) })}
          </ul>
        </div>
      )}
    </>
  )

  const body = !view.analysis && stage > 1 ? stage1 : stage === 1 ? stage1 : stage === 2 ? stage2 : stage === 3 ? stage3 : stage === 4 ? stage4 : stage === 5 ? <BackupStage view={view} names={names} onErr={setErr} /> : <ExecStage view={view} stage={stage} onErr={setErr} onReport={showReport} />
  const next = stage === 1
    ? <button className="hook" disabled={!!busy || pick.size === 0 || !!scan} onClick={analyze}>Dalej: analiza</button>
    : stage === 2 ? <button className="hook" disabled={!!busy} onClick={() => go(3)}>Dalej: decyzje</button>
    : stage === 3 ? <button className="hook" disabled={!!busy} onClick={async () => apply(await run('Buduję plan…', pelnyBuild))}>Dalej: zbuduj plan</button>
    : stage === 4 ? <button className={dry && !view.stale.dry ? 'hook' : undefined} disabled={!!busy || !view.plan} onClick={() => go(5)}>Dalej: kopia zapasowa</button>
    : stage === 5 ? <button disabled={!!busy} onClick={() => go(6)}>Dalej: wykonanie</button>
    : stage === 6 ? <button disabled={!!busy} onClick={() => go(7)}>Dalej: weryfikacja</button>
    : null

  return (
    <div className="dc pp" style={{ paddingBottom: 90 }}>
      {stepper}
      <StageGuide stage={stage} />
      {busy.endsWith('…') && !scan && (
        <ProgressPanel key={busy} title={quickStep ? `${busy} ${quickStep}` : busy} indeterminate
          onCancel={busy.startsWith('Próba') ? () => pelnyCancel() : undefined} cancelLabel="Przerwij próbę"
          note="To etap tylko do odczytu: nic nie jest zmieniane na dyskach. Jeśli zamkniesz program albo wyłączysz komputer, nic się nie stanie, a wyniki tego kroku po prostu policzysz ponownie."
        />
      )}
      {body}
      {err && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>{err}</div></div>}
      {rep && (
        <div className="sec">
          <b>Raport tekstowy</b> <span className="muted">(do wklejenia w czacie)</span>
          <textarea className="mono" readOnly aria-label="Treść raportu" value={rep} style={{ width: '100%', minHeight: 180, maxHeight: 360, fontSize: 12.5, marginTop: 8 }} onFocus={(e) => e.currentTarget.select()} />
          <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', marginTop: 8 }}>
            <button className="hook" onClick={async () => say((await copyText(rep)) ? 'Raport skopiowany do schowka.' : 'Nie udało się skopiować: zaznacz tekst i skopiuj ręcznie.', 'ok')}>Kopiuj do schowka</button>
            <button onClick={async () => { try { setRepSaved(await diskopsReportSave(rep)); say('Raport zapisany.', 'ok') } catch (e) { say(`${e}`, 'err') } }}>Zapisz do pliku</button>
            <button onClick={() => setRep('')}>Zamknij</button>
          </div>
          {repSaved && <p className="muted" style={{ fontSize: 12.5, margin: '8px 0 0' }}>Zapisano: <span className="mono">{repSaved}</span></p>}
        </div>
      )}
      <div className="dock glass"><div className="row">
        {stage > 1 && <button disabled={!!busy} onClick={() => go(stage - 1)}>← Wstecz</button>}
        <span className="muted" style={{ fontSize: 13, flex: '1 1 0', minWidth: 160 }}>
          {view.analysis ? `${cnt(view.analysis.files, 'plik', 'pliki', 'plików')} · ${cnt(view.analysis.dupExtraFiles, 'duplikat', 'duplikaty', 'duplikatów')}` : 'wybierz dyski'}
          {view.plan ? ` · plan v${view.plan.version}: ${cnt(view.plan.moves, 'przeniesienie', 'przeniesienia', 'przeniesień')}, ${cnt(view.plan.dups, 'duplikat', 'duplikaty', 'duplikatów')} do kwarantanny` : ''}
        </span>
        {view.plan && <button title="Pokazuje raport do skopiowania. Nic nie zmienia." disabled={!!busy} onClick={showReport}>Raport tekstowy</button>}
        {view.analysis && !resetAsk && <button title="Czyści wybory i plan w kreatorze. Dyski, pliki i Księga dysków zostają bez zmian." disabled={!!busy} onClick={() => setResetAsk(true)}>Zacznij od nowa</button>}
        {resetAsk && <><span className="muted" style={{ fontSize: 13 }}>Wybory i plan znikną (dyski i księga zostają bez zmian).</span><button className="danger" onClick={async () => { setResetAsk(false); apply(await run('reset', pelnyReset)); setPick(new Set()) }}>Tak, zacznij od nowa</button><button onClick={() => setResetAsk(false)}>Nie</button></>}
        {next}
      </div></div>
    </div>
  )
}

/* ===== Na każdym etapie: co się dzieje, co zrobi następny krok, czy coś zostanie zmienione ===== */
const GUIDE: Record<number, [string, string, string, boolean]> = {
  1: ['Wybierasz dyski do porządkowania. „Skanuj” czyta wskazany dysk i zapisuje jego spis (nazwy, rozmiary, odciski SHA-256).', '„Dalej: analiza” porównuje pliki z zapisanego spisu i szuka duplikatów. Nie czyta dysków od nowa.', 'Nic na dyskach nie zostanie zmienione. Skan i analiza tylko czytają.', false],
  2: ['Oglądasz wyniki analizy: ile jest plików, duplikatów i jedynych egzemplarzy oraz w których folderach są kopie.', '„Dalej: decyzje” otwiera ustawienia. Nic jeszcze nie liczy ani nie rusza.', 'Nic na dyskach nie zostanie zmienione.', false],
  3: ['Decydujesz, które foldery zachować, które zbierać do uporządkowanych folderów, a które wykluczyć.', '„Dalej: zbuduj plan” układa listę kroków na papierze (przeniesienia i duplikaty) i sprawdza ją jako całość.', 'Nic na dyskach nie zostanie zmienione. Decyzje są zapisane tylko w programie.', false],
  4: ['Plan to lista kroków do wykonania. „Próba na sucho” zagląda na dyski i sprawdza, czy każdy krok dałoby się wykonać.', '„Dalej: kopia zapasowa” przygotowuje zapasową kopię jedynych egzemplarzy, które plan przeniesie.', 'Nic na dyskach nie zostanie zmienione. Plan i próba działają tylko na papierze i w odczycie.', false],
  5: ['Kopia zapasowa kopiuje jedyne egzemplarze, które plan przeniesie, na wskazany dysk i sprawdza je SHA-256.', '„Dalej: wykonanie” pozwala wreszcie ruszyć zdjęcia, ale dopiero po Twoim potwierdzeniu.', 'Zapisujemy tylko nowe kopie w folderze „_FIBO_kopia”. Oryginały nie są ruszane ani usuwane.', false],
  6: ['Tu plan jest wykonywany: zdjęcia są przenoszone, a duplikaty odkładane do kwarantanny. Start dopiero po zaznaczeniu zgody.', '„Dalej: weryfikacja” sprawdza wynik i pozwala wszystko cofnąć.', 'TAK, po kliknięciu „Zacznij wykonanie” pliki zostaną przeniesione, a duplikaty trafią do folderu „_FIBO_do_usuniecia”. Nic nie jest kasowane na stałe i można to cofnąć.', true],
  7: ['Weryfikacja sprawdza SHA-256 przeniesionych plików. Tu też możesz cofnąć wykonanie i posprzątać puste foldery.', 'To ostatni etap. Trwałe kasowanie kwarantanny jest osobną, jawną decyzją poza kreatorem.', 'Weryfikacja i raport tylko czytają. „Cofnij” przywraca pliki na stare miejsca. „Usuń zaznaczone do Kosza” usuwa tylko puste foldery z Twojej listy.', true],
}
function StageGuide({ stage }: { stage: number }) {
  const g = GUIDE[stage]
  if (!g) return null
  return (
    <div className={`verdict ${g[3] ? 'warn' : 'ok'}`} role="note" aria-label="Co dzieje się na tym etapie" style={{ display: 'block', marginBottom: 16 }}>
      <div><b>Co się teraz dzieje:</b> {g[0]}</div>
      <div><b>Co zrobi następny krok:</b> {g[1]}</div>
      <div><b>Czy coś zostanie zmienione:</b> {g[2]}</div>
    </div>
  )
}

/* ===== Gdzie są kopie plików z folderu ===== */
function CopiesPanel({ disk, dir, dname, onErr, planStamp }: { disk: string; dir: string; dname: (id: string) => string; onErr: (e: string) => void; planStamp: string }) {
  const [c, setC] = useState<PelnyDirCopies | null>(null)
  useEffect(() => { let on = true; setC(null); pelnyDirCopies(disk, dir).then((x) => { if (on) setC(x) }).catch((e) => onErr(String(e))); return () => { on = false } }, [disk, dir, planStamp, onErr])
  if (!c) return <p className="muted" role="status">Szukam, gdzie leżą kopie…</p>
  const here = `${dname(disk)}: ${dir || '(korzeń dysku)'}`
  return (
    <div className="sec" style={{ margin: '4px 0' }}>
      <b>{fmt(c.filesWithCopy)} {c.filesWithCopy === 1 ? 'plik' : 'plików'} z folderu „{here}” ma kopie w tych miejscach:</b>
      {c.places.length === 0 && <p className="muted" style={{ margin: '6px 0 0' }}>Brak kopii na podłączonych dyskach.</p>}
      <table style={{ marginTop: 6 }}>
        <thead><tr><th scope="col">Dysk i folder z kopiami</th><th scope="col" className="n">Plików z tego folderu</th>{c.planKnown && <th scope="col">Co zrobi plan</th>}</tr></thead>
        <tbody>
          {c.places.map((p) => (
            <tr key={`${p.disk}|${p.dir}`}>
              <td><bdi className="mono">{dname(p.disk)}: {p.dir || '(korzeń dysku)'}</bdi>{p.disk === disk && p.dir === dir && <span className="chip sm" style={{ marginLeft: 6 }}>ten sam folder</span>}</td>
              <td className="n">{fmt(p.files)} ({size(p.bytes)})</td>
              {c.planKnown && <td style={{ fontSize: 13 }}>
                {p.quarantineHere > 0 && <div>{fmt(p.quarantineHere)} z oglądanego folderu pójdzie do kwarantanny, a kopia zostaje tam.</div>}
                {p.quarantineThere > 0 && <div>{fmt(p.quarantineThere)} z tamtego folderu pójdzie do kwarantanny, a kopia zostaje w oglądanym folderze.</div>}
                {p.quarantineHere === 0 && p.quarantineThere === 0 && <span className="muted">nic nie jest ruszane</span>}
              </td>}
            </tr>
          ))}
        </tbody>
      </table>
      {!c.planKnown && <p className="muted" style={{ fontSize: 13, margin: '6px 0 0' }}>Plan jeszcze nie jest zbudowany albo jest nieaktualny, więc nie wiadomo, które kopie zostaną, a które pójdą do kwarantanny. Zobaczysz to w etapie „Plan”. Nic nie jest teraz zmieniane.</p>}
      {c.samples.length > 0 && <>
        <p style={{ margin: '10px 0 4px' }}><b>Przykładowe pliki i pełne ścieżki ich kopii</b> <span className="muted">(pierwsze {c.samples.length})</span></p>
        <ul style={{ margin: 0, paddingLeft: 18 }}>
          {c.samples.map((s) => <li key={s.name} style={{ fontSize: 13 }}><bdi className="mono">{s.name}</bdi> ({size(s.size)}) ma kopię w: {s.others.map(([d, r], i) => <span key={i}>{i > 0 ? '; ' : ''}<bdi className="mono">{dname(d)}: {r}</bdi></span>)}</li>)}
        </ul></>}
    </div>
  )
}

/* ===== Tabela folderów (etapy 2 i 3) ===== */
function DirTable({ view, disks, onView, onErr, onlyCopiesDefault }: { view: PelnyView; disks: BookDisk[]; onView: (v: PelnyView) => void; onErr: (e: string) => void; onlyCopiesDefault?: boolean }) {
  const [rows, setRows] = useState<PelnyDir[]>([])
  const [total, setTotal] = useState(0)
  const [q, setQ] = useState('')
  const [disk, setDisk] = useState('')
  const [copies, setCopies] = useState(!!onlyCopiesDefault)
  const [decided, setDecided] = useState(false)
  const [open, setOpen] = useState<string | null>(null)
  const PAGE = 100
  const load = useCallback(async (offset: number) => {
    try {
      const r = await pelnyDirs({ query: q, disk, onlyCopies: copies, onlyDecided: decided, offset, limit: PAGE })
      setTotal(r.total); setRows((x) => (offset === 0 ? r.rows : [...x, ...r.rows]))
    } catch (e) { onErr(String(e)) }
  }, [q, disk, copies, decided, onErr])
  useEffect(() => { const t = setTimeout(() => load(0), 150); return () => clearTimeout(t) }, [load])
  const dname = (id: string) => disks.find((d) => d.id === id)?.name ?? id
  const change = async (r: PelnyDir, role: PelnyRole, name: string | null) => {
    try {
      const v = await pelnySetDirs([{ disk: r.disk, dir: r.dir, role, name }])
      onView(v)
      setRows((x) => x.map((y) => (y.disk === r.disk && y.dir === r.dir ? { ...y, role, name } : y)))
    } catch (e) { onErr(String(e)) }
  }
  return (
    <>
      <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', alignItems: 'center', marginBottom: 8 }}>
        <input aria-label="Szukaj folderu" placeholder="Szukaj folderu…" value={q} onChange={(e) => setQ(e.target.value)} />
        <select aria-label="Dysk" value={disk} onChange={(e) => setDisk(e.target.value)}><option value="">Wszystkie dyski</option>{view.disks.map((id) => <option key={id} value={id}>{dname(id)}</option>)}</select>
        <label style={{ display: 'flex', gap: 6, alignItems: 'center' }}><input type="checkbox" checked={copies} onChange={(e) => setCopies(e.target.checked)} /> tylko z kopiami</label>
        <label style={{ display: 'flex', gap: 6, alignItems: 'center' }}><input type="checkbox" checked={decided} onChange={(e) => setDecided(e.target.checked)} /> tylko z moją decyzją</label>
        <span className="muted" style={{ fontSize: 13 }}>{cnt(total, 'folder', 'foldery', 'folderów')}</span>
      </div>
      {rows.length === 0 && <p className="muted">Brak folderów dla tego filtra.</p>}
      <table>
        <caption className="muted" style={{ textAlign: 'left', fontSize: 13, paddingBottom: 6 }}>Liczby przy folderze to liczby plików. „Z kopią” to pliki, które mają identyczną kopię (ten sam SHA-256) w innym miejscu, „bez kopii” to jedyne egzemplarze. Kliknij „Gdzie są kopie”, żeby zobaczyć dokładnie gdzie.</caption>
        <thead><tr><th scope="col">Folder</th><th scope="col" className="n" title="Wszystkie pliki w tym folderze, bez podfolderów">Plików w folderze</th><th scope="col" className="n" title="Pliki mające identyczną kopię w innym miejscu">Z kopią gdzie indziej</th><th scope="col" className="n" title="Pliki, których nie ma nigdzie indziej">Bez kopii</th><th scope="col" style={{ width: 230 }}>Decyzja</th></tr></thead>
        <tbody>
          {rows.map((r) => (
            <Fragment key={`${r.disk}|${r.dir}`}>
            <tr>
              <td><bdi className="mono">{r.dir || '(korzeń dysku)'}</bdi><div className="muted" style={{ fontSize: 12 }}>{dname(r.disk)}{r.hint && r.role === 'neutral' ? ` · podpowiedź: ${r.hint === 'collect' ? 'zbierz' : 'zachowaj'}` : ''}</div>
                {r.role === 'collect' && <input aria-label={`Nazwa folderu docelowego dla ${r.dir}`} placeholder="własna nazwa (domyślnie rok-miesiąc)" defaultValue={r.name ?? ''} style={{ marginTop: 4, width: '100%' }} onBlur={(e) => { if ((e.target.value || null) !== (r.name || null)) change(r, r.role, e.target.value || null) }} />}
              </td>
              <td className="n">{fmt(r.files)}<div className="muted" style={{ fontSize: 12 }}>{size(r.bytes)}</div></td>
              <td className="n">{fmt(r.withCopy)}{r.withCopy > 0 && <div><button style={{ fontSize: 12 }} aria-expanded={open === `${r.disk}|${r.dir}`} aria-label={`Gdzie są kopie plików z ${r.dir || 'korzenia'}`} onClick={() => setOpen(open === `${r.disk}|${r.dir}` ? null : `${r.disk}|${r.dir}`)}>{open === `${r.disk}|${r.dir}` ? 'Ukryj' : 'Gdzie są kopie'}</button></div>}</td>
              <td className="n">{fmt(r.unique)}</td>
              <td><select aria-label={`Decyzja dla ${r.dir || 'korzenia'}`} value={r.role} onChange={(e) => change(r, e.target.value as PelnyRole, r.name)}>
                {ROLES.map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></td>
            </tr>
            {open === `${r.disk}|${r.dir}` && <tr><td colSpan={5}><CopiesPanel disk={r.disk} dir={r.dir} dname={dname} onErr={onErr} planStamp={view.plan ? `${view.plan.version}${view.stale.plan ? 's' : ''}` : ''} /></td></tr>}
            </Fragment>
          ))}
        </tbody>
      </table>
      {rows.length < total && <button style={{ marginTop: 8 }} onClick={() => load(rows.length)}>Pokaż więcej</button>}
    </>
  )
}

function Proposals({ view, busy, onName }: { view: PelnyView; busy: boolean; onName: (auto: string, name: string | null) => void }) {
  const [rows, setRows] = useState<PelnyProposal[] | null>(null)
  const ver = view.plan?.version
  useEffect(() => { let on = true; pelnyProposals().then((r) => { if (on) setRows(r) }).catch(() => { if (on) setRows([]) }); return () => { on = false } }, [ver])
  if (!rows || rows.length === 0) return null
  return (
    <div className="sec">
      <h3>Proponowane foldery ({rows.length})</h3>
      <p className="muted" style={{ fontSize: 13, margin: '0 0 6px' }}>Wyjazdy (miejsce z GPS i data), wydarzenia (dzień z wieloma zdjęciami) i lata. Możesz zmienić nazwę. Ta sama nazwa dla dwóch folderów scala je w jeden. Pusta nazwa wraca do propozycji. Zmiana tylko przebudowuje plan, nic nie rusza plików.</p>
      <table><thead><tr><th scope="col">Propozycja</th><th scope="col" className="n">Zdjęcia</th><th scope="col">Przykłady</th><th scope="col" style={{ width: 280 }}>Nazwa folderu</th></tr></thead>
        <tbody>
          {rows.slice(0, 200).map((r) => (
            <tr key={r.auto}>
              <td><bdi>{r.auto}</bdi>{r.year && <span className="chip sm" style={{ marginLeft: 6 }}>rok</span>}</td>
              <td className="n">{r.files}</td>
              <td className="muted" style={{ fontSize: 12 }}><bdi>{r.sample.join(', ')}</bdi></td>
              <td><input aria-label={`Nazwa folderu dla ${r.auto}`} defaultValue={r.name} key={`${r.auto}|${r.name}`} disabled={busy} onBlur={(e) => { const v = e.target.value.trim(); if (v !== r.name) onName(r.auto, v === '' || v === r.auto ? null : v) }} style={{ width: '100%' }} /></td>
            </tr>
          ))}
        </tbody>
      </table>
      {rows.length > 200 && <p className="muted" style={{ fontSize: 13 }}>Pokazano 200 pierwszych z {rows.length}.</p>}
    </div>
  )
}

function StepList({ view, names, onSkip }: { view: PelnyView; names: (id: string | null) => string; onSkip: (files: [string, string][], skip: boolean) => void }) {
  const [kind, setKind] = useState<string>('')
  const [steps, setSteps] = useState<PelnyStep[]>([])
  const [total, setTotal] = useState(0)
  const ver = view.plan?.version
  const dryKey = view.dry ? view.dry.ok + view.dry.skipped + view.dry.blocked : -1
  const load = useCallback(async (offset: number) => {
    try { const [t, r] = await pelnySteps(kind || null, offset, 50); setTotal(t); setSteps((s) => (offset === 0 ? r : [...s, ...r])) } catch { /* plan jeszcze nie gotowy */ }
  }, [kind])
  useEffect(() => { load(0) }, [load, ver, dryKey])
  return (
    <div className="sec">
      <h3>Kroki planu</h3>
      <label>Pokaż: <select aria-label="Rodzaj kroków" value={kind} onChange={(e) => setKind(e.target.value)}><option value="">wszystkie</option><option value="move">przeniesienia</option><option value="dup">duplikaty do kwarantanny</option></select></label>
      <table style={{ marginTop: 8 }}><thead><tr><th scope="col">Co</th><th scope="col">Skąd</th><th scope="col">Dokąd / co zostaje</th><th scope="col" className="n">Rozmiar</th><th scope="col"></th><th scope="col">Wykonać?</th></tr></thead>
        <tbody>
          {steps.map((s) => (
            <tr key={s.i}>
              <td>{s.kind === 'move' ? 'przenieś' : 'duplikat do kwarantanny'}</td>
              <td><bdi className="mono">{s.src.rel}</bdi><div className="muted" style={{ fontSize: 12 }}>{names(s.src.disk)}</div></td>
              <td>{s.kind === 'move' && s.dst ? <><bdi className="mono">{s.dst.rel}</bdi><div className="muted" style={{ fontSize: 12 }}>{names(s.dst.disk)}</div></> : s.wit ? <>zostaje: <bdi className="mono">{s.wit.rel}</bdi><div className="muted" style={{ fontSize: 12 }}>{names(s.wit.disk)}</div></> : null}</td>
              <td className="n">{size(s.size)}</td>
              <td>{s.status && <span className={`chip sm ${s.status === 'ok' ? 'ok' : 'warn'}`} title={s.why}>{s.status === 'ok' ? 'ok' : s.status === 'skip' ? 'pominięty' : 'zablokowany'}</span>}{s.why && <div className="muted" style={{ fontSize: 12 }}>{s.why}</div>}</td>
              <td><input type="checkbox" aria-label={`Wykonaj krok dla ${s.src.rel}`} checked onChange={() => onSkip([[s.src.disk, s.src.rel]], true)} /></td>
            </tr>
          ))}
        </tbody></table>
      {steps.length < total && <button style={{ marginTop: 8 }} onClick={() => load(steps.length)}>Pokaż więcej ({fmt(total - steps.length)})</button>}
      {total === 0 && <p className="muted">Plan nie ma kroków: nic do zrobienia przy tych decyzjach.</p>}
    </div>
  )
}

/* ===== Etap 5: kopia zapasowa jedynych egzemplarzy ===== */
function BackupStage({ view, names, onErr }: { view: PelnyView; names: (id: string | null) => string; onErr: (e: string) => void }) {
  const [b, setB] = useState<PelnyBackup | null>(null)
  const alive = useRef(true)
  const refresh = useCallback(async () => { try { const x = await pelnyBackupState(); if (alive.current) setB(x) } catch (e) { onErr(String(e)) } }, [onErr])
  useEffect(() => { alive.current = true; refresh(); return () => { alive.current = false } }, [refresh, view.plan?.version, view.stale.plan, view.stale.dry])
  useEffect(() => { if (!b?.running) return; const t = setInterval(refresh, 1000); return () => clearInterval(t) }, [b?.running, refresh])
  const p = view.plan
  const pr = b?.progress
  const out = b?.outcome
  return (
    <>
      <div className="head"><div><h1 className="h1">Kopia zapasowa</h1><p className="sub">Zanim program ruszy jakikolwiek plik, każdy jedyny egzemplarz, który plan przeniesie, dostaje kopię na wskazanym dysku, sprawdzoną SHA-256 (przy zapisie i jeszcze raz na końcu). Oryginałów ta faza nie rusza.</p></div></div>
      <div className="verdict ok" role="note"><span style={{ fontSize: 20 }}>✓</span><div>Nie rusza ani nie usuwa Twoich zdjęć. Kopie lądują w folderze „_FIBO_kopia” na dysku {names(p?.backupDisk ?? null) || '(nie wybrano)'} i nigdy nie są liczone jako „druga kopia” przy ocenie bezpieczeństwa.</div></div>
      {p && <div className="sec"><b>{fmt(p.backupFiles)}</b> plików do skopiowania ({size(p.backupBytes)}){p.backupMode === 'index' ? ' (tryb „tylko spis”: nic nie jest kopiowane)' : ''}.</div>}
      {b?.whyNot && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>{b.whyNot}</div></div>}
      <div className="sec">
        <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', alignItems: 'center' }}>
          {!b?.running && <button className="hook" title="Kopiuje jedyne egzemplarze na wskazany dysk do folderu „_FIBO_kopia” i sprawdza je SHA-256. Oryginałów nie rusza." disabled={!b?.canStart} onClick={async () => { try { setB(await pelnyBackupStart()) } catch (e) { onErr(String(e)) } }}>{b && b.done > 0 && !b.ready ? 'Wznów kopię zapasową' : 'Zacznij kopię zapasową'}</button>}
          {b?.running && <button onClick={async () => { await pelnyBackupControl(b.paused ? 'resume' : 'pause'); refresh() }}>{b.paused ? 'Wznów' : 'Wstrzymaj'}</button>}
          {b?.running && <button className="danger" onClick={async () => { await pelnyBackupControl('cancel'); refresh() }}>Przerwij</button>}
        </div>
        {b?.running && pr && (
          <ProgressPanel
            title={pr.phase === 'verify' ? 'Sprawdzam kopie jeszcze raz (SHA-256)' : pr.phase === 'preflight' ? 'Sprawdzam dyski i miejsce' : 'Kopiuję'}
            done={pr.filesDone} total={pr.filesTotal} bytesDone={pr.bytesDone} bytesTotal={pr.bytesTotal} current={pr.current}
            paused={b.paused} indeterminate={pr.phase === 'preflight'}
            note="Przerwanie, wyłączenie komputera albo zanik prądu niczego nie psuje: to, co skopiowano i sprawdzono, zostaje, a „Wznów” dokończy od miejsca przerwania. Oryginały nie są ruszane."
          />
        )}
      </div>
      {!b?.running && out?.kind === 'Halted' && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div><b>Wstrzymano (nic nie zostało ruszone):</b> {out.value}</div></div>}
      {!b?.running && out?.kind === 'Cancelled' && <div className="verdict warn" role="status"><span style={{ fontSize: 22 }}>!</span><div>Przerwano. To, co skopiowano, zostaje; „Wznów” dokończy od miejsca przerwania.</div></div>}
      {!b?.running && b?.ready && p && p.backupFiles > 0 && (
        <div className="verdict ok" role="status"><span style={{ fontSize: 20 }}>✓</span><div><b>Kopia zapasowa gotowa i sprawdzona ponownie.</b> {fmt(b.done)} plików skopiowanych{b.skipped ? `, ${fmt(b.skipped)} pominiętych (zmienione od analizy albo tylko w chmurze: ich przeniesienie też zostanie pominięte)` : ''}. Możesz przejść do wykonania (etap 6).</div></div>
      )}
      {!b?.running && b && !b.ready && b.halted && !out && <p className="muted" style={{ fontSize: 13 }}>Poprzednia próba została wstrzymana: {b.halted}</p>}
    </>
  )
}

/* ===== Etap 6 i 7: wykonanie, weryfikacja, cofanie ===== */
function ExecStage({ view, stage, onErr, onReport }: { view: PelnyView; stage: number; onErr: (e: string) => void; onReport: () => void }) {
  const [x, setX] = useState<PelnyExec | null>(null)
  const [sure, setSure] = useState(false)
  const [all, setAll] = useState(false)
  const [undoAsk, setUndoAsk] = useState(false)
  const [empties, setEmpties] = useState<PelnyEmptyRow[] | null>(null)
  const [emptyOff, setEmptyOff] = useState<Set<string>>(new Set())
  const [swept, setSwept] = useState<PelnySweep | null>(null)
  const alive = useRef(true)
  const refresh = useCallback(async () => { try { const r = await pelnyExecState(); if (alive.current) setX(r) } catch (e) { onErr(String(e)) } }, [onErr])
  useEffect(() => { alive.current = true; refresh(); return () => { alive.current = false } }, [refresh, view.plan?.version])
  useEffect(() => { if (!x?.running) return; const t = setInterval(refresh, 1000); return () => clearInterval(t) }, [x?.running, refresh])
  // Sprawdzanie i cofanie potrafią trwać godzinami: do końca polecenia odpytujemy postęp i blokujemy przyciski.
  const [long, setLong] = useState<'' | 'verify' | 'undo'>('')
  useEffect(() => { if (!long) return; const t = setInterval(refresh, 1000); return () => clearInterval(t) }, [long, refresh])
  const pr = x?.progress
  const actLong = async (what: 'verify' | 'undo', f: () => Promise<PelnyExec>) => { setLong(what); await act(f); setLong('') }
  const act = async (f: () => Promise<PelnyExec>) => { try { const r = await f(); setX(r) } catch (e) { onErr(String(e)) } }
  const out = x?.outcome
  if (stage === 6) return (
    <>
      <div className="head"><div><h1 className="h1">Wykonanie</h1><p className="sub">Plan jest wykonywany partiami. Przed KAŻDYM krokiem program sprawdza, że plik się nie zmienił, a przed każdym duplikatem, że kopia, która zostaje, istnieje i ma tę samą zawartość (SHA-256 liczone na bieżąco).</p></div></div>
      <div className="verdict warn" role="note"><span style={{ fontSize: 22 }}>!</span><div>
        <b>Co się stanie po starcie:</b> jedyne egzemplarze z folderów zbiorczych zostaną przeniesione do uporządkowanych folderów, a ich oryginały oraz zbędne duplikaty trafią do folderu „_FIBO_do_usuniecia” na swoim dysku. <b>Nic nie jest kasowane</b>, a całość można cofnąć w etapie 7. Zdjęcia z biblioteki FIBO zachowują opisy, tagi i albumy; te, których biblioteka nie mogłaby potem znaleźć, zostają na miejscu i zobaczysz je na liście pominiętych.</div></div>
      {x?.whyNot && !x.running && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>{x.whyNot}</div></div>}
      <div className="sec">
        {!x?.running && x?.canStart && !sure && <p className="muted" style={{ margin: '0 0 8px', fontSize: 13 }}>Przycisk „Zacznij wykonanie” jest nieaktywny, dopóki nie zaznaczysz zgody poniżej.</p>}
        {!x?.running && x?.canStart && <label style={{ display: 'flex', gap: 8, alignItems: 'center', marginBottom: 10 }}><input type="checkbox" checked={sure} onChange={(e) => setSure(e.target.checked)} /> Rozumiem: pliki zostaną przeniesione, a oryginały odłożone do kwarantanny (z możliwością cofnięcia).</label>}
        <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap' }}>
          {!x?.running && <button className="hook" title={sure ? 'Przenosi zdjęcia według planu, a duplikaty odkłada do kwarantanny. Nic nie kasuje, można cofnąć.' : 'Najpierw zaznacz zgodę powyżej.'} disabled={!x?.canStart || !sure} onClick={() => act(pelnyExecStart)}>{x && x.done + x.skipped > 0 && !x.finished ? 'Wznów wykonanie' : 'Zacznij wykonanie'}</button>}
          {x?.running && <button onClick={async () => { await pelnyExecControl(x.paused ? 'resume' : 'pause'); refresh() }}>{x.paused ? 'Wznów' : 'Wstrzymaj'}</button>}
          {x?.running && <button className="danger" onClick={async () => { await pelnyExecControl('cancel'); refresh() }}>Przerwij</button>}
        </div>
        {x?.running && pr && (
          <ProgressPanel
            title={`${x.paused ? 'Wstrzymano (dokończy bieżący krok)' : 'Wykonuję'} · partia ${pr.batch + 1}`}
            done={pr.done} total={pr.total} current={pr.current} paused={x.paused}
            note="Każdy krok jest zapisywany w dzienniku przed i po wykonaniu. Po zaniku prądu albo zamknięciu programu „Wznów wykonanie” uzgodni dziennik ze stanem dysku i dokończy bez utraty plików."
          />
        )}
      </div>
      {x?.decision && !x.running && (
        <div className="sec" role="alert" style={{ borderColor: 'var(--warn)' }}>
          <b>Program pyta:</b> {x.decision.detail}
          <label style={{ display: 'flex', gap: 8, alignItems: 'center', margin: '8px 0' }}><input type="checkbox" checked={all} onChange={(e) => setAll(e.target.checked)} /> Tak samo dla wszystkich takich przypadków</label>
          <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap' }}>
            <button className="hook" onClick={() => act(() => pelnyExecDecide(x.decision!.what, 'rename', all, x.decision!.step))}>Zapisz pod nową nazwą</button>
            <button onClick={() => act(() => pelnyExecDecide(x.decision!.what, 'skip', all, x.decision!.step))}>Pomiń ten plik</button>
          </div>
          <p className="muted" style={{ fontSize: 13, margin: '8px 0 0' }}>Po odpowiedzi kliknij „Wznów wykonanie”. Istniejący plik w miejscu docelowym nigdy nie jest nadpisywany.</p>
        </div>
      )}
      {!x?.running && out?.kind === 'Halted' && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div><b>Wstrzymano (nic nie zostało utracone):</b> {out.value}</div></div>}
      {!x?.running && out?.kind === 'Cancelled' && <div className="verdict warn" role="status"><span style={{ fontSize: 22 }}>!</span><div>Przerwano. Wykonane kroki zostają, „Wznów wykonanie” dokończy od miejsca przerwania.</div></div>}
      {!x?.running && x?.finished && (
        <div className="verdict ok" role="status"><span style={{ fontSize: 20 }}>✓</span><div><b>Wykonanie zakończone:</b> {cnt(x.done, 'krok', 'kroki', 'kroków')}, pominięte: {fmt(x.skipped)}. Przejdź do weryfikacji.</div></div>
      )}
      {x && x.skipReasons.length > 0 && <div className="sec"><b>Pominięte kroki</b><ul style={{ margin: '6px 0 0', paddingLeft: 20 }}>{x.skipReasons.map(([w, n]) => <li key={w}>{fmt(n)}: {w}</li>)}</ul></div>}
    </>
  )
  return (
    <>
      <div className="head"><div><h1 className="h1">Weryfikacja i raport</h1><p className="sub">Sprawdzam, że każdy wykonany krok ma żywy egzemplarz o właściwym SHA-256, a oryginały leżą w kwarantannie. Stąd można też cofnąć porządki.</p></div></div>
      <div className="sec">
        <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', alignItems: 'center' }}>
          <button className="hook" title="Liczy SHA-256 przeniesionych plików i porównuje z oryginałem. Tylko odczyt." disabled={!x || x.running || !!long || x.done === 0} onClick={() => actLong('verify', pelnyVerify)}>Sprawdź wynik (SHA-256)</button>
          <button onClick={onReport}>Raport tekstowy</button>
          {!undoAsk && <button title="Przywraca przeniesione pliki na stare miejsca. Najpierw poprosi o potwierdzenie." disabled={!x || x.running || !!long || x.done === 0} onClick={() => setUndoAsk(true)}>Cofnij porządki</button>}
          {undoAsk && <><span className="muted" style={{ fontSize: 13 }}>Oryginały wrócą na dawne miejsca; nowe egzemplarze trafią do kwarantanny cofnięcia (nic nie jest kasowane).</span><button className="danger" onClick={async () => { setUndoAsk(false); await actLong('undo', () => pelnyUndo(null)) }}>Tak, cofnij wszystko</button><button onClick={() => setUndoAsk(false)}>Nie</button></>}
        </div>
        {long && (
          <ProgressPanel key={long}
            title={long === 'verify' ? 'Sprawdzam pliki (SHA-256)' : 'Cofam porządki'} indeterminate={pr?.phase !== 'verify'}
            done={pr?.done} total={pr?.total} bytesDone={pr?.bytesDone} bytesTotal={pr?.bytesTotal} current={pr?.current}
            onCancel={long === 'verify' ? () => pelnyExecControl('cancel') : undefined} cancelLabel="Przerwij sprawdzanie"
            note={long === 'verify' ? 'Tylko odczyt. Program czyta każdy uporządkowany plik w całości, więc przy dużym archiwum potrwa to długo.' : 'Pliki wracają na dawne miejsca, nic nie jest kasowane.'}
          />
        )}
        {x && <p className="muted" style={{ margin: '8px 0 0', fontSize: 13 }}>Wykonane kroki: {fmt(x.done)}, pominięte: {fmt(x.skipped)}, cofnięte: {fmt(x.undone)} z {fmt(x.total)}.</p>}
      </div>
      <div className="sec">
        <h2 className="h2" style={{ margin: '0 0 6px' }}>Puste foldery</h2>
        <p className="muted" style={{ fontSize: 13, margin: '0 0 8px' }}>Po przeniesieniach zostają puste foldery źródłowe. Pokażę tylko te, które są naprawdę puste (bez żadnego pliku, także ukrytego). Nic nie zniknie, dopóki nie klikniesz „Usuń zaznaczone do Kosza”.</p>
        <button disabled={!x || x.running || !!long || x.done === 0} onClick={async () => { try { setSwept(null); const r = await pelnyEmptyList(); setEmpties(r); setEmptyOff(new Set()) } catch (e) { onErr(String(e)) } }}>Pokaż puste foldery</button>
        {empties && empties.length === 0 && <p className="muted" style={{ fontSize: 13 }}>Nie ma pustych folderów do sprzątnięcia.</p>}
        {empties && empties.length > 0 && (
          <>
            <ul style={{ listStyle: 'none', padding: 0, margin: '8px 0' }}>
              {empties.map((r) => { const id = `${r.disk}|${r.rel}`; return (
                <li key={id}><label style={{ display: 'flex', gap: 8, alignItems: 'center' }}><input type="checkbox" aria-label={`Usuń pusty folder ${r.path}`} checked={!emptyOff.has(id)} onChange={(e) => setEmptyOff((o) => { const n = new Set(o); if (e.target.checked) n.delete(id); else n.add(id); return n })} /> <bdi className="mono" style={{ fontSize: 13 }}>{r.path}</bdi></label></li>
              ) })}
            </ul>
            <button className="danger" disabled={empties.every((r) => emptyOff.has(`${r.disk}|${r.rel}`))} onClick={async () => { try { const pick = empties.filter((r) => !emptyOff.has(`${r.disk}|${r.rel}`)).map((r) => [r.disk, r.rel] as [string, string]); setSwept(await pelnyEmptyClean(pick)); setEmpties(null) } catch (e) { onErr(String(e)) } }}>Usuń zaznaczone do Kosza</button>
          </>
        )}
        {swept && <p role="status" style={{ fontSize: 13 }}>Usunięto puste foldery: {fmt(swept.removed)}.{swept.skipped.length > 0 && <> Pominięto: {swept.skipped.slice(0, 5).join('; ')}</>}</p>}
      </div>
      {x?.verify && (
        <div className={`verdict ${x.verify.problems.length ? 'warn' : 'ok'}`} role="status"><span style={{ fontSize: 22 }}>{x.verify.problems.length ? '!' : '✓'}</span><div>
          <b>Sprawdzono {fmt(x.verify.checked)} kroków, w porządku {fmt(x.verify.ok)}.</b>
          {x.verify.problems.length > 0 && <ul style={{ margin: '6px 0 0', paddingLeft: 20 }}>{x.verify.problems.slice(0, 30).map((p, i) => <li key={i}>{p}</li>)}</ul>}
        </div></div>
      )}
      {x?.undo && (
        <div className={`verdict ${x.undo.problems.length ? 'warn' : 'ok'}`} role="status"><span style={{ fontSize: 22 }}>{x.undo.problems.length ? '!' : '✓'}</span><div>
          <b>Cofnięto {cnt(x.undo.restored, 'krok', 'kroki', 'kroków')}.</b>
          {x.undo.problems.length > 0 && <ul style={{ margin: '6px 0 0', paddingLeft: 20 }}>{x.undo.problems.slice(0, 30).map((p, i) => <li key={i}>{p}</li>)}</ul>}
        </div></div>
      )}
      <p className="muted" style={{ fontSize: 13 }}>Foldery „_FIBO_do_usuniecia” (kwarantanna) i „_FIBO_kopia” (kopie zapasowe) FIBO sam nigdy nie czyści. Kiedy będziesz pewien porządków, opróżnisz kwarantannę w zakładce „Porządki” (kasuje tylko po zgodnej sumie SHA-256 z kopią).</p>
    </>
  )
}
