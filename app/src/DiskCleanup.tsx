import { ScanPulse } from './ScanPulse'
import { useEffect, useMemo, useRef, useState } from 'react'
import { listen } from '@tauri-apps/api/event'
import { getVersion } from '@tauri-apps/api/app'
import { Check, FolderOpen, Lock, Pause, RefreshCw, ScanSearch, Trash2, X } from './FiboIcons'
import {
  diskopsAck, diskopsBlocked, diskopsQuarantineEmpty, diskopsQuarantineList, diskopsReportSave, type QEntry, type QResult, diskopsControl, diskopsGone, diskopsDrives, diskopsState, diskopsPlan, diskopsScan, diskopsScanCancel, diskopsScanControl, diskopsSessionDiscard, diskopsSessionInfo, diskopsSessionResume, diskopsSessionSave, diskopsStart, pickFolder, type ChangedDir, type SessionInfo, type ScanEvent, type ScanFeed, type ScanGroup, type DiskAction, type DiskEvent, type DiskOp, type DiskOptions, type DiskPlan, type DiskReport,
  type DriveInfo,
} from './api'
import { dirOf, isInside } from './dupTree'

/**
 * Porządki na dysku: duplikaty całych katalogów, które można przenieść na inny dysk (główna funkcja), do Kosza albo usunąć trwale.
 * Sześć ekranów: dysk, analiza, duplikaty, plan i kontrola miejsca, centrum operacji, raport.
 * Gwarancje: nic nie jest zmieniane przed weryfikacją sum SHA-256 kopii, w każdej grupie zostaje kopia, wszystko dzieje się lokalnie (zero połączeń z internetem),
 * a każdy krok trafia do dziennika. Cała logika kopiowania i sprawdzania leży w Rust (diskops_core.rs), tu jest tylko interfejs.
 */

type Step = 1 | 2 | 3 | 4 | 5 | 6
const QUAR = '_FIBO_do_usuniecia'
const STEPS = ['Dysk', 'Analiza', 'Duplikaty', 'Plan i miejsce', 'Centrum operacji', 'Raport']

type Copy = { path: string; bytes: number; files: number; locked: boolean }
type Group = { id: string; keeper: string; keeperFiles: number; near: boolean; copies: Copy[] }
type Result = { Ok?: DiskReport; Err?: string }
/** Wybory użytkownika zapisywane na dysku, żeby po wyłączeniu programu dało się wrócić do tego samego miejsca. */
type Saved = { picked?: string[]; sel?: string[]; keepers?: [string, string][]; acts?: [string, DiskAction][]; action?: DiskAction; destRoot?: string | null; destDir?: string; after?: 'trash' | 'keep' }

const fmtB = (n: number) => n >= 1e12 ? `${(n / 1e12).toFixed(2).replace('.', ',')} TB` : n >= 1e9 ? `${(n / 1e9).toFixed(n >= 1e11 ? 0 : 1).replace('.', ',')} GB` : `${(n / 1e6).toFixed(n >= 1e8 ? 0 : 1).replace('.', ',')} MB`
const fmt = (n: number) => Math.round(n).toLocaleString('pl-PL')
const pad = (n: number) => String(n).padStart(2, '0')
const dur = (s: number) => { s = Math.max(0, Math.round(s)); const h = Math.floor(s / 3600), m = Math.floor(s % 3600 / 60); return h ? `${h} godz. ${pad(m)} min` : m ? `${m} min ${pad(s % 60)} s` : `${s} s` }
const leafOf = (p: string) => p.split(/[\\/]/).filter(Boolean).pop() ?? p
const rootOf = (p: string) => /^[A-Za-z]:/.test(p) ? p.slice(0, 2).toUpperCase() + '\\' : (p.match(/^\\\\[^\\]+\\[^\\]+/)?.[0] ?? '') + '\\'
const kindLabel = (k: DriveInfo['kind']) => k === 'network' ? 'sieć lokalna' : k === 'removable' ? 'zewnętrzny' : 'lokalny'
/** Którą kopię zostawić domyślnie: chroniona, potem ta, której ścieżka nie wygląda na kopię, potem najkrótsza. */
const COPYISH = /kopia|copy|backup|import|pobrane|download|pulpit|desktop|\(\d+\)|stary|old|tmp|temp/i
const pickKeeper = (members: string[], isLocked: (p: string) => boolean) =>
  [...members].sort((a, b) => Number(isLocked(b)) - Number(isLocked(a)) || Number(COPYISH.test(a)) - Number(COPYISH.test(b)) || a.length - b.length)[0]

/** Mały wykres obszarowy z historii wartości (np. wolne miejsce w czasie). */
function Area({ data, color = '#6d5bf0', label }: { data: number[]; color?: string; label: string }) {
  if (data.length < 2) return <div style={{ height: 44 }} />
  const mn = Math.min(...data), mx = Math.max(...data), span = Math.max(1, mx - mn)
  const pts = data.map((v, i) => [i / (data.length - 1) * 300, 40 - (v - mn) / span * 34] as const)
  const line = pts.map((p, i) => `${i ? 'L' : 'M'}${p[0].toFixed(1)} ${p[1].toFixed(1)}`).join('')
  return (
    <svg viewBox="0 0 300 44" width="100%" height="44" role="img" aria-label={label} preserveAspectRatio="none">
      <path d={`${line}L300 44L0 44Z`} fill={color} opacity=".25" /><path d={line} fill="none" stroke={color} strokeWidth="2" vectorEffect="non-scaling-stroke" />
    </svg>
  )
}

/** Pierścień z udziałami (np. gotowe, nie wykonano, pominięto). */
function Donut({ parts, label }: { parts: { v: number; c: string }[]; label: string }) {
  const sum = parts.reduce((n, p) => n + p.v, 0) || 1
  let off = 0
  return (
    <svg viewBox="0 0 120 120" width="150" height="150" role="img" aria-label={label}>
      <circle cx="60" cy="60" r="46" fill="none" stroke="color-mix(in srgb,var(--muted) 22%,transparent)" strokeWidth="14" />
      {parts.map((p, i) => { const len = p.v / sum * 289; const el = <circle key={i} cx="60" cy="60" r="46" fill="none" stroke={p.c} strokeWidth="14" strokeDasharray={`${len} 289`} strokeDashoffset={-off} transform="rotate(-90 60 60)" />; off += len; return el })}
    </svg>
  )
}

export function DiskCleanup({ locked, say, onChanged, onBusy }: {
  locked: string[]
  say: (text: string, kind?: 'ok' | 'err') => void
  /** Wywoływane po zmianach na dysku, żeby biblioteka odświeżyła listę zdjęć. */
  onChanged: () => void
  /** Informuje nawigację, że trwa skan lub przenoszenie (wskaźnik na karcie Porządków). */
  onBusy?: (busy: boolean) => void
}) {
  const [step, setStep] = useState<Step>(1)
  const [drives, setDrives] = useState<DriveInfo[]>([])
  const [picked, setPicked] = useState<string[]>([])
  const [found, setFound] = useState<ScanGroup[] | null>(null)
  const [scanEv, setScanEv] = useState<ScanEvent | null>(null)
  /** Skan trwa (grupy potwierdzone dopływają na bieżąco i można je od razu przenosić lub usuwać). */
  const [scanning, setScanning] = useState(false)
  /** Grupy wstępne: zgodne nazwy i rozmiary, sumy SHA-256 jeszcze niesprawdzone. Tylko podgląd, bez akcji. */
  const [prelim, setPrelim] = useState<ScanGroup[]>([])
  /** Katalogi, które skan jeszcze porównuje: nie wolno ich ruszać, dopóki skan ich nie sprawdzi. */
  const [scanBlocked, setScanBlocked] = useState<Set<string>>(new Set())
  /** Skan skończył się błędem lub przerwaniem, a lista potwierdzonych grup jest niepełna. */
  const [partial, setPartial] = useState(false)
  /** Kolejka zatwierdzona przy starcie przenoszenia: lista grup może się w tym czasie zmieniać (skan trwa dalej). */
  const [runSel, setRunSel] = useState<Copy[] | null>(null)
  const [sel, setSel] = useState<Set<string>>(new Set())
  const [keepers, setKeepers] = useState<Map<string, string>>(new Map())
  /** Domyślna akcja dla nowo zaznaczonych katalogów. */
  const [action, setAction] = useState<DiskAction>('move')
  /** Akcja wybrana osobno dla konkretnego katalogu (brak wpisu = domyślna). Pozwala w jednym skanie robić różne rzeczy na różnych katalogach. */
  const [acts, setActs] = useState<Map<string, DiskAction>>(new Map())
  const [destRoot, setDestRoot] = useState<string | null>(null)
  const [destDir, setDestDir] = useState('')
  const [after, setAfter] = useState<'trash' | 'keep'>('trash')
  const [word, setWord] = useState('')
  const [plan, setPlan] = useState<DiskPlan | null>(null)
  const [planErr, setPlanErr] = useState<string | null>(null)
  const [dry, setDry] = useState<{ busy: boolean; report: DiskReport | null }>({ busy: false, report: null })
  const [ev, setEv] = useState<DiskEvent | null>(null)
  const [hist, setHist] = useState<number[]>([])
  const [freeHist, setFreeHist] = useState<{ src: number[]; dst: number[] }>({ src: [], dst: [] })
  const [log, setLog] = useState<string[]>([])
  const [paused, setPaused] = useState(false)
  const [scanPaused, setScanPaused] = useState(false)
  const [info, setInfo] = useState<SessionInfo | null>(null)
  const [resuming, setResuming] = useState(false)
  const [confirmDiscard, setConfirmDiscard] = useState(false)
  /** Katalogi z zapisanego wyniku, które zmieniły się lub zniknęły, gdy program był wyłączony. */
  const [changed, setChanged] = useState<Map<string, ChangedDir['status']>>(new Map())
  const [report, setReport] = useState<DiskReport | null>(null)
  const [journal, setJournal] = useState('')
  const [startedAt, setStartedAt] = useState(0)
  const [elapsed, setElapsed] = useState(0)
  const [version, setVersion] = useState('')
  const [quar, setQuar] = useState<QEntry[] | null>(null)
  const [quarSel, setQuarSel] = useState<Set<string>>(new Set())
  const [quarBusy, setQuarBusy] = useState(false)
  const [quarConfirm, setQuarConfirm] = useState(false)
  const [quarRes, setQuarRes] = useState<QResult[]>([])
  const [repOpen, setRepOpen] = useState(false)
  const [repSaved, setRepSaved] = useState('')
  const topRef = useRef<HTMLDivElement>(null)
  const dryRef = useRef(false)
  const foundRef = useRef<ScanGroup[] | null>(null)
  const stepRef = useRef<Step>(1)
  const lastPhase = useRef('')
  /** Zdarzenie z programu już dotarło: nowsze od odczytu stanu przy starcie widoku. */
  const gotEvent = useRef(false)
  foundRef.current = found
  stepRef.current = step
  const working = step === 5 || dry.busy || scanning
  useEffect(() => { onBusy?.(working) }, [working, onBusy])

  useEffect(() => { diskopsDrives().then(setDrives).catch(() => setDrives([])) }, [])
  useEffect(() => { getVersion().then(setVersion).catch(() => {}) }, [])
  // Po zmianie kroku wracamy na górę ekranu, żeby nie zostać w połowie poprzedniego widoku.
  useEffect(() => { topRef.current?.scrollIntoView?.({ block: 'start' }) }, [step])
  const loadQuar = () => diskopsQuarantineList(picked).then((q) => { setQuar(q ?? []); setQuarSel(new Set((q ?? []).filter((e) => e.copyExists).map((e) => e.path))) }).catch(() => setQuar([]))
  useEffect(() => { if (step === 1 || step === 6) { setQuarConfirm(false); loadQuar() } }, [step]) // eslint-disable-line react-hooks/exhaustive-deps
  const emptyQuar = async () => {
    if (!quarConfirm) { setQuarConfirm(true); return }
    setQuarBusy(true); setQuarConfirm(false)
    try {
      const r = await diskopsQuarantineEmpty([...quarSel])
      setQuarRes(r ?? [])
      const ok = (r ?? []).filter((x) => x.status === 'done')
      if (ok.length) say(`Opróżniono kwarantannę: ${ok.length} katalogów, ${fmtB(ok.reduce((n, x) => n + x.bytes, 0))}.`, 'ok')
      if ((r ?? []).some((x) => x.status !== 'done')) say('Część katalogów została w kwarantannie: szczegóły są pod listą.', 'err')
      onChanged()
    } catch (e) { say(`${e}`, 'err') }
    finally { setQuarBusy(false); loadQuar() }
  }
  const driveList = useMemo<DriveInfo[]>(() => {
    if (drives.length) return drives
    return []
  }, [drives])
  const drive = (root: string | null) => driveList.find((d) => root && d.root.toLowerCase() === root.toLowerCase())

  useEffect(() => {
    const a = listen<ScanEvent>('diskops-scan-progress', (e) => { gotEvent.current = true; setScanEv(e.payload) })
    const a1 = listen<ScanFeed>('diskops-scan-feed', (e) => {
      gotEvent.current = true
      const f = e.payload
      if (f.kind === 'prelim') { setPrelim(f.groups); setFound((x) => x ?? []) }
      else if (f.kind === 'resolved') {
        setPrelim((x) => x.filter((g) => g.id !== f.id))
        setFound((x) => { const have = new Set((x ?? []).map((g) => g.id)); return [...(x ?? []), ...f.groups.filter((g) => !have.has(g.id))] })
      } else if (f.kind === 'drop') setFound((x) => x && x.filter((g) => !f.ids.includes(g.id)))
    })
    const a2 = listen<{ Ok?: ScanGroup[]; Err?: string }>('diskops-scan-done', (e) => {
      gotEvent.current = true
      setScanPaused(false); setScanning(false); setPrelim([]); setScanBlocked(new Set())
      diskopsAck('scan').catch(() => {})
      if (e.payload.Ok) { setFound(e.payload.Ok); setPartial(false); setScanEv((x) => x && { ...x, phase: 'done' }) }
      else {
        if (e.payload.Err !== 'przerwano') say(`Błąd szukania: ${e.payload.Err}`, 'err')
        // Potwierdzone grupy, które już widać, zostają do pracy (lista jest niepełna); bez nich wracamy do wyboru dysku.
        if (foundRef.current?.length) { setPartial(true); if (stepRef.current === 2) setStep(3) }
        else { setFound(null); setPartial(false); if (stepRef.current < 4) setStep(1) }
      }
    })
    const b = listen<DiskEvent>('diskops-progress', (e) => {
      const p = e.payload
      gotEvent.current = true
      setEv(p)
      setFreeHist((h) => ({ src: [...h.src.slice(-69), p.freed], dst: [...h.dst.slice(-69), -p.copied] }))
      if (p.phase !== 'done') setHist((h) => [...h.slice(-69), p.phase === 'offline' ? 0 : p.rate / 1e6])
      if (p.phase !== lastPhase.current || p.phase === 'copy') {
        if (p.phase !== lastPhase.current) {
          const t = new Date()
          const stamp = `${pad(t.getHours())}:${pad(t.getMinutes())}:${pad(t.getSeconds())}`
          const msg = p.phase === 'offline' ? `Brak połączenia: ${p.message}. Czekam i ponawiam, oryginały nietknięte.` : p.phase === 'copy' ? `Kopiuję „${p.leaf}”` : p.phase === 'verify' ? `Weryfikuję sumy SHA-256 „${p.leaf}”` : p.phase === 'release' ? `Zwalniam źródło „${p.leaf}”` : 'Koniec'
          setLog((l) => [...l.slice(-60), `${stamp} ${msg}`])
        }
        lastPhase.current = p.phase
      }
    })
    const c = listen<Result>('diskops-done', (e) => {
      const r = e.payload
      gotEvent.current = true
      diskopsAck('op').catch(() => {})
      if (dryRef.current) { dryRef.current = false; setDry({ busy: false, report: r.Ok ?? null }); if (r.Err) say(r.Err, 'err'); return }
      if (r.Err) { say(`Operacja zatrzymana: ${r.Err}`, 'err'); setStep(4); return }
      setReport(r.Ok ?? null)
      setStep(6)
      onChanged()
    })
    // Widok mógł powstać już po starcie skanu lub przenoszenia (przeładowanie okna): odtwarzamy stan z programu.
    // Zdarzenia przychodzą dalej, a ten odczyt tylko ustawia punkt wyjścia, więc nie nadpisuje nowszych danych.
    let alive = true
    diskopsState().then((st) => {
      if (!alive || !st || gotEvent.current) return
      if (st.running || st.opDone) {
        setPaused(!!st.paused)
        if (st.opEvent) { setEv((x) => x ?? st.opEvent); lastPhase.current = st.opEvent.phase }
        if (st.opDone) {
          diskopsAck('op').catch(() => {})
          if (st.opDone.Ok) { setReport(st.opDone.Ok); setStep(6); onChanged() } else if (st.opDone.Err) say(`Operacja zatrzymana: ${st.opDone.Err}`, 'err')
        } else { setStartedAt((t) => t || Date.now()); setStep(5) }
        return
      }
      if (st.scanning) {
        const gs = st.scanGroups ?? []
        setScanning(true); setFound(gs); setPrelim(st.scanPrelim ?? []); setScanEv((x) => x ?? st.scanEvent); setScanPaused(!!st.scanPaused); setStep(gs.length ? 3 : 2)
      }
      else if (st.scanDone) {
        diskopsAck('scan').catch(() => {})
        if (st.scanDone.Ok) { setFound(st.scanDone.Ok); setScanEv(st.scanEvent && { ...st.scanEvent, phase: 'done' }); setStep(2) }
      }
    }).catch(() => {})
    return () => { alive = false; for (const u of [a, a1, a2, b, c]) u.then((f) => f()) }
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])
  useEffect(() => {
    if (step !== 5 || paused) return
    const t = setInterval(() => setElapsed(Date.now() - startedAt), 1000)
    return () => clearInterval(t)
  }, [step, paused, startedAt])

  /* ---------- zapis stanu i wznowienie po wyłączeniu programu ---------- */
  const refreshInfo = () => diskopsSessionInfo().then((i) => setInfo(i ?? null)).catch(() => setInfo(null))
  useEffect(() => { if (step === 1) { setConfirmDiscard(false); refreshInfo() } }, [step])

  /* ---------- dane: grupy katalogów-duplikatów ---------- */
  const groups = useMemo<Group[]>(() => (found ?? []).map((g) => {
    const keeper = pickKeeper(g.members, (p) => locked.some((l) => isInside(p, l)))
    return { id: g.id, keeper, keeperFiles: g.files, near: false, copies: g.members.filter((m) => m !== keeper).map((m) => ({ path: m, bytes: g.bytes, files: g.files, locked: locked.some((l) => isInside(m, l)) })) }
  }), [found, locked])
  const keeperOf = (g: Group) => keepers.get(g.id) ?? g.keeper
  /** Wszystkie katalogi grupy: oryginał (wskazany jako ten, który zostaje) pierwszy, potem kopie. */
  const copyList = (g: Group): Copy[] => {
    const k = keeperOf(g)
    const orig: Copy = { path: g.keeper, bytes: g.copies[0]?.bytes ?? 0, files: g.keeperFiles, locked: locked.some((l) => isInside(g.keeper, l)) }
    const members = [orig, ...g.copies]
    return [...members.filter((c) => c.path === k), ...members.filter((c) => c.path !== k)]
  }
  const allCopies = useMemo(() => groups.flatMap((g) => copyList(g).map((c) => ({ ...c, g }))), [groups, keepers, locked]) // eslint-disable-line react-hooks/exhaustive-deps
  const selected = allCopies.filter((c) => sel.has(c.path))
  const selBytes = selected.reduce((n, c) => n + c.bytes, 0)
  const actOf = (p: string): DiskAction => acts.get(p) ?? action
  const nOf = (a: DiskAction, list: Copy[] = selected) => list.filter((c) => actOf(c.path) === a).length
  const anyMove = nOf('move') > 0, anyTrash = nOf('trash') > 0, anyDelete = nOf('delete') > 0
  const actLabel = (a: DiskAction) => a === 'move' ? 'Przeniesienie' : a === 'trash' ? 'Do Kosza' : 'Usunięcie trwałe'
  const reclaim = groups.reduce((n, g) => n + g.copies.reduce((m, c) => m + c.bytes, 0), 0)
  const srcRoot = rootOf((step >= 5 && runSel ? runSel : selected)[0]?.path ?? picked[0] ?? '')
  const srcLabel = picked.join(', ')
  const srcDrive = drive(srcRoot)
  const srcRoots = useMemo(() => [...new Set(selected.map((c) => rootOf(c.path).toLowerCase()))], [selected])
  const isSrcRoot = (root: string) => srcRoots.includes(root.toLowerCase())
  const noBinFor = (c: Copy) => { const d = drive(rootOf(c.path)); return !!d && d.kind !== 'fixed' }
  /** Bez Kosza: dysk zewnętrzny lub sieciowy. „Do Kosza” jest tam zablokowane, a po przeniesieniu oryginał trafia do kwarantanny. */
  const noBin = selected.some(noBinFor)
  const trashNoBin = selected.some((c) => actOf(c.path) === 'trash' && noBinFor(c))
  const destDrive = drive(destRoot)
  /** Wszystkie katalogi grup, w których coś się zmieniło od zapisu: nie wolno ich zaznaczać, dopóki nie zostaną przeskanowane. */
  const blockedChanged = useMemo(() => {
    const b = new Set<string>()
    if (!changed.size) return b
    for (const g of found ?? []) if (g.members.some((m) => changed.has(m))) for (const m of g.members) b.add(m)
    return b
  }, [found, changed])
  /** Katalogi zablokowane do zaznaczenia: zmienione od zapisu albo jeszcze porównywane przez trwający skan. */
  const blocked = useMemo(() => scanBlocked.size ? new Set([...blockedChanged, ...scanBlocked]) : blockedChanged, [blockedChanged, scanBlocked])
  const blockedGroups = (found ?? []).filter((g) => g.members.some((m) => changed.has(m)))

  // W trakcie skanu pytamy program, które katalogi skan jeszcze porównuje (sama pamięć, bez dysku). Lista tylko się kurczy, więc zaznaczone katalogi nie wrócą na zablokowane.
  useEffect(() => {
    if (!scanning) { setScanBlocked((x) => x.size ? new Set() : x); return }
    let off = false
    const ask = () => {
      const all = (foundRef.current ?? []).flatMap((g) => g.members)
      if (!all.length) return
      diskopsBlocked(all).then((r) => { const b = r ?? []; if (!off) setScanBlocked((x) => x.size === b.length && b.every((p) => x.has(p)) ? x : new Set(b)) }).catch(() => {})
    }
    ask()
    const t = setInterval(ask, 2000)
    return () => { off = true; clearInterval(t) }
  }, [scanning, found?.length])

  // Wybory trafiają na dysk na bieżąco (z krótkim opóźnieniem), więc zamknięcie programu w dowolnej chwili niczego nie gubi.
  useEffect(() => {
    if (!found || scanning || step === 6) return
    const t = setTimeout(() => {
      const ui: Saved = { picked, sel: [...sel], keepers: [...keepers], acts: [...acts], action, destRoot, destDir, after }
      diskopsSessionSave(ui).catch(() => {})
    }, 500)
    return () => clearTimeout(t)
  }, [found, scanning, step, picked, sel, keepers, acts, action, destRoot, destDir, after])

  /* ---------- akcje ---------- */
  const startScan = async (roots: string[]) => {
    setFound(null); setScanEv(null); setSel(new Set()); setKeepers(new Map()); setActs(new Map()); setChanged(new Map()); setScanPaused(false); setPrelim([]); setPartial(false); setScanning(true); setStep(2)
    try { await diskopsScan(roots) } catch (e) { setScanning(false); say(`${e}`, 'err'); setStep(1) }
  }
  /** Po wznowieniu: skan tylko katalogów z grup, w których coś się zmieniło. Reszta wyniku zostaje, niezmienione pliki nie są czytane drugi raz. */
  const rescanChanged = async () => {
    const keep = (found ?? []).filter((g) => !blockedGroups.includes(g))
    const roots = [...new Set(blockedGroups.flatMap((g) => g.members).filter((m) => changed.get(m) !== 'missing'))]
    if (!roots.length) { setFound(keep); setChanged(new Map()); return }
    setFound(keep); setScanEv(null); setChanged(new Map()); setScanPaused(false); setPrelim([]); setPartial(false); setScanning(true); setStep(3)
    try { await diskopsScan(roots, keep) } catch (e) { setScanning(false); say(`${e}`, 'err'); setStep(3) }
  }
  const applySaved = (ui: Saved | null, ch: ChangedDir[], groupsIn: ScanGroup[]) => {
    const chm = new Map(ch.map((c) => [c.path, c.status] as const))
    const bl = new Set<string>()
    for (const g of groupsIn) if (g.members.some((m) => chm.has(m))) for (const m of g.members) bl.add(m)
    if (ui?.action) setAction(ui.action)
    if (ui?.destRoot !== undefined) setDestRoot(ui.destRoot ?? null)
    if (ui?.destDir) setDestDir(ui.destDir)
    if (ui?.after) setAfter(ui.after)
    setKeepers(new Map(ui?.keepers ?? []))
    setActs(new Map(ui?.acts ?? []))
    setSel(new Set((ui?.sel ?? []).filter((p) => !bl.has(p))))
    setChanged(chm)
  }
  const resume = async () => {
    setResuming(true)
    try {
      const r = await diskopsSessionResume()
      const ui = (r.ui ?? null) as Saved | null
      setInfo(null)
      setPicked(ui?.picked?.length ? ui.picked : r.roots)
      setRunSel(null)
      if (r.kind === 'scan') { setFound(null); setScanEv(null); setSel(new Set()); setKeepers(new Map()); setChanged(new Map()); setScanPaused(false); setPrelim([]); setPartial(false); setScanning(true); setStep(2); return }
      setFound(r.groups)
      applySaved(ui, r.kind === 'select' ? r.changed : [], r.groups)
      if (r.kind === 'select') { setStep(3); if (r.changed.length) say(`Od zapisu zmieniło się lub zniknęło ${r.changed.length} katalogów. Pominąłem je przy zaznaczeniu.`) }
      else { setEv(null); setHist([]); setFreeHist({ src: [], dst: [] }); setLog([]); setPaused(false); setReport(null); lastPhase.current = ''; setStartedAt(Date.now()); setElapsed(0); setJournal(r.journal); setStep(5) }
    } catch (e) { say(`${e}`, 'err'); refreshInfo() }
    finally { setResuming(false) }
  }
  const discard = async () => {
    if (!confirmDiscard) { setConfirmDiscard(true); return }
    try { await diskopsSessionDiscard(); setInfo(null); setConfirmDiscard(false) } catch (e) { say(`${e}`, 'err') }
  }
  /** Po przenoszeniu lub usuwaniu wracamy do listy: znikają katalogi, których już nie ma, i grupy, w których zostało jedno miejsce. Skan (jeśli trwa) działa dalej. */
  const backToList = async () => {
    const list = foundRef.current ?? []
    let gone: string[] = []
    try { gone = await diskopsGone([...new Set(list.flatMap((g) => g.members))]) } catch { /* bez sprawdzenia lista zostaje, a kolejna operacja i tak sprawdza wszystko od nowa */ }
    const g = new Set(gone)
    setFound((x) => (x ?? []).map((grp) => ({ ...grp, members: grp.members.filter((m) => !g.has(m)) })).filter((grp) => grp.members.length > 1))
    setSel((x) => new Set([...x].filter((p) => !g.has(p))))
    setKeepers((k) => new Map([...k].filter(([, p]) => !g.has(p))))
    setRunSel(null); setReport(null); setActs((m) => new Map([...m].filter(([p]) => !g.has(p)))); setStep(3)
  }
  const scanCtl = async (c: 'pause' | 'resume') => { await diskopsScanControl(c); setScanPaused(c === 'pause') }
  const togglePick = (root: string) => setPicked((p) => p.includes(root) ? p.filter((x) => x !== root) : [...p, root])
  const addFolder = async () => { const d = await pickFolder('Wybierz folder do przeszukania'); if (d) setPicked((p) => p.includes(d) ? p : [...p, d]) }
  const toggle = (g: Group, path: string) => {
    const n = new Set(sel)
    if (n.has(path)) n.delete(path)
    else {
      const c = copyList(g).find((x) => x.path === path)
      if (!c || c.locked) return say('Ten folder jest chroniony w FIBO i nie można go zaznaczyć.')
      if (scanBlocked.has(path)) return say('Skan jeszcze porównuje ten katalog z innymi. Za chwilę ta grupa się odblokuje.')
      if (blocked.has(path)) return say('Ten katalog (albo jego kopia) zmienił się od zapisu wyniku. Najpierw przeskanuj zmienione.')
      if (g.near && actOf(path) === 'delete') return say('Katalogi, które nie są w pełni identyczne, można tylko przenieść, nigdy usunąć.')
      n.add(path)
    }
    setSel(n)
  }
  const selectGroup = (g: Group) => { const n = new Set(sel); for (const c of copyList(g)) if (c.path !== keeperOf(g) && !c.locked && !blocked.has(c.path)) n.add(c.path); setSel(n) }
  const suggest = () => { const n = new Set<string>(); for (const g of groups.filter((x) => !x.near)) for (const c of copyList(g)) if (c.path !== keeperOf(g) && !c.locked && !blocked.has(c.path)) n.add(c.path); setSel(n) }
  /** Zmiana akcji jednego katalogu. Usunięcie trwałe jest zablokowane tam, gdzie katalogi nie są w pełni identyczne albo kopii nie da się porównać. */
  const setAct = (g: Group, path: string, a: DiskAction) => {
    if (a === 'delete' && g.near) return say('Katalogi, które nie są w pełni identyczne, można tylko przenieść, nigdy usunąć.')
    setActs((m) => new Map(m).set(path, a))
  }
  /** Ta sama akcja dla wszystkich zaznaczonych i dla kolejnych zaznaczeń. */
  const setAll = (a: DiskAction) => { setAction(a); setActs(new Map()) }
  const chooseKeeper = (g: Group, path: string) => { setKeepers(new Map(keepers).set(g.id, path)); const n = new Set(sel); n.delete(path); setSel(n) }

  const ops = (): DiskOp[] => selected.map((c) => ({ source: c.path, keeper: keeperOf(c.g), action: actOf(c.path) }))
  const options = (dryRun: boolean): DiskOptions => ({ destDir: anyMove ? destDir : null, afterMove: after, dryRun, confirm: word || null })

  const chooseDestFolder = async () => {
    const d = await pickFolder('Wybierz lub utwórz folder docelowy')
    if (d) { setDestDir(d); setDestRoot(rootOf(d)) }
  }
  const goPlan = () => {
    if (anyMove && !destRoot) {
      const byFree = [...driveList].sort((x, y) => y.free - x.free)
      const d = byFree.find((x) => !isSrcRoot(x.root)) ?? byFree[0]
      if (d) { setDestRoot(d.root); setDestDir(`${d.root}FIBO_Duplikaty`) }
    }
    setDry({ busy: false, report: null }); setStep(4)
  }
  useEffect(() => {
    if (step !== 4) return
    let off = false
    setPlanErr(null)
    diskopsPlan(ops(), options(true)).then((p) => { if (!off) setPlan(p) }).catch((e) => { if (!off) { setPlan(null); setPlanErr(String(e)) } })
    return () => { off = true }
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [step, action, acts, destDir, word, after, sel])

  const runDry = async () => {
    dryRef.current = true; setDry({ busy: true, report: null })
    try { await diskopsStart(ops(), options(true)) } catch (e) { dryRef.current = false; setDry({ busy: false, report: null }); say(`${e}`, 'err') }
  }
  const start = async () => {
    setEv(null); setHist([]); setFreeHist({ src: [], dst: [] }); setLog([]); setPaused(false); setReport(null); lastPhase.current = ''
    setStartedAt(Date.now()); setElapsed(0)
    try { setJournal(await diskopsStart(ops(), options(false))); setRunSel(selected); setStep(5) } catch (e) { say(`${e}`, 'err') }
  }
  const ctl = async (c: 'pause' | 'resume' | 'cancel') => { await diskopsControl(c); if (c !== 'cancel') setPaused(c === 'pause') }

  /* ---------- widoki ---------- */
  const hasErr = !!plan?.checks.some((c) => c.level === 'err') || plan?.space?.level === 'err'
  const needWord = anyDelete && !['USUŃ', 'USUN'].includes(word.trim().toUpperCase())
  const stepper = (
    <div className="stepper">{STEPS.map((t, i) => <span key={t} className={i + 1 === step ? 'on' : i + 1 < step ? 'done' : ''}><b>{i + 1 < step ? '✓' : i + 1}</b>{t}</span>)}</div>
  )


  const inQuar = report && !report.dryRun ? report.results.filter((r) => r.status === 'done' && r.message.includes(QUAR)).reduce((n, r) => n + r.bytes, 0) : 0
  /* ---------- kwarantanna ---------- */
  const quarantinePanel = (step === 1 || step === 6) && quar && (quar.length > 0 || quarRes.length > 0) ? (
    <div className="sec" role="region" aria-label="Kwarantanna" style={{ borderColor: 'var(--warn)' }}>
      <h3>Kwarantanna „{QUAR}”: {quar.length} {quar.length === 1 ? 'katalog' : 'katalogów'}, {fmtB(quar.reduce((n, e) => n + e.bytes, 0))}</h3>
      <p className="muted" style={{ margin: '0 0 8px', fontSize: 13 }}>Na dyskach bez Kosza oryginał po przeniesieniu nie jest kasowany, tylko odkładany tutaj. FIBO nigdy nie czyści tego folderu sam. Opróżnienie usuwa trwale tylko te katalogi, których kopia docelowa istnieje i ma identyczne sumy SHA-256 (sprawdzam to tuż przed usunięciem).</p>
      {quar.map((e) => (
        <label key={e.path} className="copy" style={{ display: 'flex', gap: 10, alignItems: 'center', cursor: e.copyExists ? 'pointer' : 'default' }}>
          <input type="checkbox" checked={quarSel.has(e.path)} disabled={!e.copyExists || quarBusy} onChange={() => setQuarSel((x) => { const n = new Set(x); if (n.has(e.path)) n.delete(e.path); else n.add(e.path); return n })} />
          <div className="info" style={{ flex: 1, minWidth: 0 }}><div className="path mono" title={e.path}><bdi>{e.path}</bdi></div>
            <div className="facts"><span>{fmtB(e.bytes)}</span><span>{fmt(e.files)} plików</span>{e.orig && <span title={e.orig}>było w: <bdi>{e.orig}</bdi></span>}</div>
            {e.copy && <div className="muted" style={{ fontSize: 12.5 }}>kopia: <bdi>{e.copy}</bdi></div>}</div>
          {e.copyExists ? <span className="chip ok sm">kopia jest</span> : <span className="chip err sm">{e.copy ? 'brak kopii' : 'brak w dzienniku'}</span>}
        </label>
      ))}
      <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', marginTop: 10 }}>
        <button className="danger" disabled={quarBusy || quarSel.size === 0 || working} onClick={emptyQuar}>{quarBusy ? 'Porównuję i usuwam…' : quarConfirm ? `Na pewno? Usunę trwale ${quarSel.size} katalogów po porównaniu z kopią` : `Opróżnij kwarantannę (${quarSel.size})`}</button>
        {quarConfirm && <button onClick={() => setQuarConfirm(false)}>Anuluj</button>}
        <button onClick={loadQuar} disabled={quarBusy}><RefreshCw size={15} /> Odśwież</button>
      </div>
      {quarRes.length > 0 && <ul style={{ margin: '10px 0 0', paddingLeft: 18, fontSize: 13 }}>{quarRes.map((r) => <li key={r.path}><span className={`chip sm ${r.status === 'done' ? 'ok' : 'err'}`}>{r.status === 'done' ? 'usunięto' : r.status === 'refused' ? 'nie ruszono' : 'błąd'}</span> <bdi className="mono">{leafOf(r.path)}</bdi> <span className="muted">{r.message}</span></li>)}</ul>}
    </div>
  ) : null

  /* ---------- raport tekstowy ---------- */
  const buildReport = () => {
    const L: string[] = []
    const t = new Date()
    L.push(`RAPORT FIBO / Porządki na dysku`)
    L.push(`Wersja FIBO: ${version || 'nieznana'} · ${t.toLocaleString('pl-PL')} · ekran: ${step} (${STEPS[step - 1]})`)
    L.push(`Dyski: ${driveList.map((d) => `${d.root} ${kindLabel(d.kind)} wolne ${fmtB(d.free)} z ${fmtB(d.total)}`).join('; ') || 'brak danych'}`)
    L.push(`Przeszukiwane: ${picked.join(', ') || '-'}`)
    L.push(`Skan: ${scanning ? (scanPaused ? 'wstrzymany' : 'trwa') : found ? (partial ? 'przerwany, lista niepełna' : 'zakończony') : 'nie uruchomiono'}${found ? `, grup potwierdzonych: ${groups.length}, do odzyskania ${fmtB(reclaim)}` : ''}${prelim.length ? `, wstępnych: ${prelim.length}` : ''}`)
    if (changed.size) L.push(`Zmienione od zapisu: ${changed.size}`)
    const q = runSel ?? selected
    if (q.length) {
      L.push('', `ZAZNACZONE (${q.length}, ${fmtB(q.reduce((n, c) => n + c.bytes, 0))}); cel: ${anyMove ? destDir || '-' : '-'}; po weryfikacji oryginał: ${after === 'trash' ? (noBin ? 'kwarantanna' : 'Kosz') : 'zostaje'}`)
      for (const c of q) L.push(`- [${actLabel(actOf(c.path))}] ${c.path} (${fmtB(c.bytes)}, ${fmt(c.files)} plików) · zostaje: ${(() => { const g = allCopies.find((x) => x.path === c.path)?.g; return g ? keeperOf(g) : '?' })()}`)
    }
    if (plan) {
      L.push('', 'PLAN I KONTROLE')
      if (plan.space) L.push(`Miejsce: potrzeba ${fmtB(plan.space.need)}, wolne ${fmtB(plan.space.free)}, rezerwa ${fmtB(plan.space.margin)}: ${plan.space.level}`)
      for (const c of plan.checks) L.push(`- [${c.level}] ${c.title}: ${c.text}`)
    }
    if (planErr) L.push(`Błąd planu: ${planErr}`)
    if (dry.report) L.push('', `TRYB PRÓBNY: ${dry.report.results.length} katalogów, ${fmtB(dry.report.bytesDone)}; wyniki: ${dry.report.results.map((r) => `${leafOf(r.source)}=${r.status}`).join(', ')}`)
    if (ev && step === 5) L.push('', `W TOKU: faza ${ev.phase}, katalog ${ev.item + 1}/${ev.items} „${ev.leaf}”, zweryfikowano ${fmtB(ev.verified)} z ${fmtB(ev.totalBytes)}, pliki ${fmt(ev.filesDone)}/${fmt(ev.filesTotal)}${ev.message ? `, komunikat: ${ev.message}` : ''}`)
    if (report) {
      const ok = report.results.filter((r) => r.status === 'done'), bad = report.results.filter((r) => r.status !== 'done')
      L.push('', `WYNIK${report.dryRun ? ' (symulacja)' : ''}: udało się ${ok.length}, nie udało się / pominięto ${bad.length}${report.aborted ? ', przerwano' : ''}${report.resumable ? ', można wznowić' : ''}; przetworzono ${fmtB(report.bytesDone)}, zwolniono ${fmtB(Math.max(0, report.freed - inQuar))}${inQuar ? `, w kwarantannie ${fmtB(inQuar)}` : ''}`)
      for (const r of report.results) L.push(`- ${r.status === 'done' ? 'OK' : r.status === 'failed' ? 'BŁĄD' : r.status === 'changed' ? 'ZMIENIONY' : 'POMINIĘTO'} [${actLabel(actOf(r.source))}] ${r.source}${r.dest ? ` -> ${r.dest}` : ''} · ${fmtB(r.bytes)}, ${fmt(r.files)} plików · ${r.message}`)
    }
    if (quar && quar.length) {
      L.push('', `KWARANTANNA (${QUAR}): ${quar.length} katalogów, ${fmtB(quar.reduce((n, e) => n + e.bytes, 0))}`)
      for (const e of quar) L.push(`- ${e.path} (${fmtB(e.bytes)}) było w: ${e.orig ?? '?'} · kopia: ${e.copy ?? 'brak w dzienniku'} ${e.copyExists ? '(jest)' : '(NIE MA)'}`)
    }
    if (quarRes.length) { L.push('', 'OPRÓŻNIANIE KWARANTANNY'); for (const r of quarRes) L.push(`- ${r.status} ${r.path}: ${r.message}`) }
    if (log.length) { L.push('', 'OSTATNIE WPISY (ekran operacji)'); L.push(...log.slice(-15).map((x) => `  ${x}`)) }
    if (journal) L.push('', `Pełny dziennik: ${journal}`)
    return L.join('\n')
  }
  const copyText = async (text: string) => {
    try { await navigator.clipboard.writeText(text); return true } catch { /* awaryjnie: zaznaczenie i kopiowanie polecenia systemu */ }
    const a = document.createElement('textarea'); a.value = text; document.body.appendChild(a); a.select()
    try { return document.execCommand('copy') } finally { a.remove() }
  }
  const reportText = repOpen ? buildReport() : ''
  const reportPanel = (
    <details className="sec" open={repOpen} onToggle={(e) => setRepOpen((e.currentTarget as HTMLDetailsElement).open)}>
      <summary><b>Raport tekstowy</b> <span className="muted">(co się udało, co nie, z przyczynami: do wklejenia w czacie)</span></summary>
      {repOpen && <div className="sec-body">
        <textarea className="mono" readOnly aria-label="Treść raportu" value={reportText} style={{ width: '100%', minHeight: 180, maxHeight: 360, fontSize: 12.5 }} onFocus={(e) => e.currentTarget.select()} />
        <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', marginTop: 8 }}>
          <button className="hook" onClick={async () => say((await copyText(reportText)) ? 'Raport skopiowany do schowka. Wklej go w czacie.' : 'Nie udało się skopiować: zaznacz tekst i skopiuj ręcznie.', 'ok')}>Kopiuj do schowka</button>
          <button onClick={async () => { try { const f = await diskopsReportSave(reportText); setRepSaved(f); say('Raport zapisany.', 'ok') } catch (e) { say(`${e}`, 'err') } }}>Zapisz do pliku</button>
        </div>
        {repSaved && <p className="muted" style={{ fontSize: 12.5, margin: '8px 0 0' }}>Zapisano: <span className="mono">{repSaved}</span></p>}
      </div>}
    </details>
  )

  let body = null
  if (step === 1) body = (
    <>
      <div className="head"><div><h1 className="h1">Porządki na dysku: zduplikowane katalogi</h1><p className="sub">Zaznacz jeden lub kilka dysków (albo foldery). FIBO przeszuka je bezpośrednio i porówna katalogi także między dyskami, bez dodawania ich do biblioteki zdjęć. Skan tylko czyta i niczego nie zmienia. Wszystko dzieje się na tym komputerze i w sieci lokalnej, bez internetu.</p></div></div>
      {info && (
        <div className="sec" role="status" aria-label="Niedokończona praca" style={{ borderColor: 'var(--accent)' }}>
          <h3>Niedokończona praca z {new Date(info.savedAt * 1000).toLocaleString('pl-PL')}</h3>
          <p style={{ margin: '0 0 10px' }}>
            {info.stage === 'scan' && `Przeszukiwanie (${info.roots.join(', ')}) nie zostało skończone. Wznowienie nie czyta drugi raz plików, które się nie zmieniły.`}
            {info.stage === 'select' && `Wynik wyszukiwania (${info.groups} grup) i Twoje zaznaczenia są zapisane. Przed dalszą pracą sprawdzę, czy katalogi się nie zmieniły.`}
            {info.stage === 'run' && `Przenoszenie zostało przerwane: gotowe ${info.opsDone} z ${info.opsTotal} katalogów (${fmtB(info.bytesDone)}). Wznowienie ponownie sprawdzi sumy SHA-256 już skopiowanych plików, a zmienione od tamtej pory pominie.`}
          </p>
          {info.missing.length > 0 && <p style={{ color: 'var(--err)', margin: '0 0 10px' }}>Niedostępne teraz: {info.missing.join(', ')}. Podłącz dysk i wybierz „Sprawdź ponownie”. Zapisany stan jest zachowany, nic nie zostało skasowane.</p>}
          <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap' }}>
            <button className="hook" disabled={info.missing.length > 0 || resuming} onClick={resume}><RefreshCw size={15} /> Wznów</button>
            {info.missing.length > 0 && <button onClick={refreshInfo}>Sprawdź ponownie</button>}
            <button className="danger" onClick={discard}>{confirmDiscard ? (info.stage === 'run' ? 'Na pewno odrzucić? Niepełne kopie w miejscu docelowym zostaną na dysku' : 'Na pewno odrzucić?') : 'Odrzuć'}</button>
          </div>
        </div>
      )}
      {driveList.length === 0 && <div className="sec">Nie wykryto dysków. Użyj przycisku „Dodaj folder”, żeby wskazać miejsce do przeszukania.</div>}
      <div className="grid drives">
        {driveList.map((d) => {
          const used = d.total ? Math.round((d.total - d.free) / d.total * 100) : 0
          const on = picked.includes(d.root)
          return (
            <button key={d.root} className={`drive ${on ? 'sel' : ''}`} aria-pressed={on} onClick={() => togglePick(d.root)}>
              <span className="tick"><Check size={16} /></span>
              <div className="dn"><i><FolderOpen size={22} /></i><div>{d.root}<div className="muted" style={{ font: '400 12.5px system-ui' }}>{kindLabel(d.kind)}{d.kind === 'network' ? ' · wolniejszy odczyt, możliwe zerwania' : ''}</div></div></div>
              {d.total > 0 && <><div className="bar tall" style={{ marginTop: 14 }}><span style={{ width: `${used}%`, background: used > 85 ? 'var(--hook)' : 'var(--accent)' }} /></div>
                <div className="meta"><span>Zajęte {fmtB(d.total - d.free)} ({used}%)</span><span>Wolne {fmtB(d.free)}</span></div></>}
              {d.kind === 'network' && <div className="chip acc sm" style={{ marginTop: 8 }}>Sieć lokalna, bez internetu</div>}
            </button>
          )
        })}
      </div>
      <div className="sec"><h3>Wybrane miejsca ({picked.length})</h3>
        <div className="chips" style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          {picked.map((p) => <span key={p} className="chip acc">{p}<button className="bare" aria-label={`Usuń ${p}`} onClick={() => togglePick(p)} style={{ minHeight: 0, padding: 0, border: 0, background: 'transparent' }}><X size={14} /></button></span>)}
          {picked.length === 0 && <span className="muted">Nic nie wybrano.</span>}
        </div>
        <div style={{ display: 'flex', gap: 10, marginTop: 12, flexWrap: 'wrap' }}>
          <button onClick={addFolder}><FolderOpen size={15} /> Dodaj folder…</button>
          <button className="hook" title="Czyta wybrane dyski i szuka identycznych plików. Tylko odczyt, nic nie jest zmieniane." disabled={picked.length === 0} onClick={() => startScan(picked)}><ScanSearch size={16} /> Szukaj duplikatów ({picked.length})</button>
        </div>
        <p className="muted" style={{ fontSize: 13, margin: '10px 0 0' }}>Katalogi są uznane za identyczne dopiero po porównaniu sum SHA-256 każdego pliku. Pomijamy Kosz, foldery systemowe i dyski spoza komputera i sieci lokalnej.</p></div>
    </>
  )
  if (step === 2) {
    const walking = scanEv?.phase !== 'hash' && scanEv?.phase !== 'done'
    const finished = !scanning && found !== null
    const p = finished ? 100 : scanEv && scanEv.phase === 'hash' && scanEv.total ? Math.min(99, Math.round(scanEv.done / scanEv.total * 100)) : 0
    body = (
      <>
        <div className="head"><div><h1 className="h1">Przeszukuję: {srcLabel || picked.join(', ')}</h1><p className="sub">Tryb tylko do odczytu. Można wstrzymać lub przerwać w dowolnej chwili, nic nie zostało zmienione.</p></div>
          {finished && <button onClick={() => setStep(1)}>Wstecz</button>}
          {!finished && <div style={{ display: 'flex', gap: 10 }}>
            <button onClick={() => scanCtl(scanPaused ? 'resume' : 'pause')}>{scanPaused ? <><RefreshCw size={15} /> Wznów</> : <><Pause size={15} /> Wstrzymaj</>}</button>
            <button className="danger" onClick={() => { diskopsScanCancel() }}>Przerwij</button></div>}</div>
        {scanPaused && !finished && <div className="verdict warn" role="status"><span style={{ fontSize: 22 }}>❚❚</span><div><b>Wstrzymano.</b><div className="muted">Postęp jest zapisany na dysku. Możesz zamknąć program i wrócić później: pojawi się „Wznów”, a niezmienionych plików nie trzeba czytać drugi raz.</div></div></div>}
        <div className="sec"><div className="scan">
          <div className="dcring"><svg viewBox="0 0 120 120" width="220" height="220"><circle cx="60" cy="60" r="52" fill="none" stroke="color-mix(in srgb,var(--muted) 22%,transparent)" strokeWidth="10" /><circle cx="60" cy="60" r="52" fill="none" stroke="var(--accent)" strokeWidth="10" strokeLinecap="round" strokeDasharray={`${326.7 * p / 100} 326.7`} transform="rotate(-90 60 60)" /></svg><div className="c"><div><b>{walking && !finished ? '…' : `${p}%`}</b><div className="muted" style={{ fontSize: 13 }}>{fmt(scanEv?.files ?? 0)} plików<br />{fmt(scanEv?.dirs ?? 0)} folderów</div></div></div></div>
          <div>
            <div className="stages">
              <div className={`stage ${!walking || finished ? 'done' : 'act'}`}><span className="si">{!walking || finished ? '✓' : 1}</span><div><b>Przeglądanie katalogów</b><br /><small>Nazwy i rozmiary plików, bez czytania ich zawartości</small></div></div>
              <div className={`stage ${finished ? 'done' : !walking ? 'act' : ''}`}><span className="si">{finished ? '✓' : 2}</span><div><b>Potwierdzanie sumami SHA-256</b><br /><small>Tylko katalogi, które wyglądają na kopie: czytamy ich pliki</small>{!walking && !finished && <div className="comet-track" style={{ height: 8, margin: '8px 8px 0 0' }}><div className="comet" style={{ width: `${p}%` }} /></div>}</div></div>
            </div>
            {!finished && <ScanPulse ev={scanEv} running />}
            {scanEv?.current && !finished && <p className="muted mono scan-path" title={scanEv.current} style={{ fontSize: 12 }}><bdi>{scanEv.current}</bdi></p>}
            {!finished && groups.length > 0 && <div className="verdict ok" role="status" style={{ marginTop: 12 }}><span style={{ fontSize: 22 }}>✓</span><div><b>Już {groups.length} potwierdzonych grup (do odzyskania {fmtB(reclaim)}).</b><div className="muted">Nie musisz czekać na koniec skanu: te grupy możesz od razu przenieść lub usunąć.{prelim.length > 0 ? ` Kolejne ${prelim.length} czekają na sprawdzenie sum.` : ''}</div><button className="hook" style={{ marginTop: 8 }} onClick={() => setStep(3)}>Zobacz i działaj już teraz</button></div></div>}
            {!finished && !walking && groups.length === 0 && <div className="verdict warn" role="status" style={{ marginTop: 12 }}><span style={{ fontSize: 22 }}>…</span><div><b>{prelim.length > 0 ? `Znaleziono ${prelim.length} wstępnych grup, jeszcze żadna nie jest potwierdzona.` : 'Na razie nie znaleziono żadnych podejrzanych katalogów.'}</b><div className="muted">{prelim.length > 0 ? 'Skan czyta najpierw katalogi o największym zysku, a grupa pojawia się na liście dopiero po sprawdzeniu wszystkich jej kopii. Procent liczy przeczytane dane, więc przy dużych katalogach długo nie widać nic nowego. To nie jest błąd.' : 'Jeśli skan skończy z tym samym wynikiem, na tym dysku nie ma zduplikowanych katalogów.'}</div>{prelim.length > 0 && <button className="hook" style={{ marginTop: 8 }} onClick={() => setStep(3)}>Zobacz wstępne grupy</button>}</div></div>}
            {finished && <><b>Gotowe: {groups.length} grup zduplikowanych katalogów.</b><div className="muted">Do odzyskania do {fmtB(reclaim)}, jeśli zostanie po jednej kopii.</div>
              <button className="primary" style={{ marginTop: 12, width: 'auto' }} onClick={() => setStep(3)}>Zobacz duplikaty</button></>}
          </div>
        </div></div>
      </>
    )
  }
  if (step === 3) body = (
    <>
      <div className="head"><div><h1 className="h1">Zduplikowane katalogi: {srcLabel}</h1><p className="sub">Zaznacz ptaszkiem katalogi, którymi chcesz się zająć. W każdej grupie jedna kopia zawsze zostaje.</p></div>
        <button disabled={scanning} title={scanning ? 'Najpierw zakończ lub przerwij skan' : undefined} onClick={() => setStep(1)}>← Wstecz: inny dysk</button></div>
      <div className="kpis">
        <div className="kpi"><small>GRUP DUPLIKATÓW</small><b>{groups.length}</b><em>{allCopies.length - groups.length} zbędnych kopii</em></div>
        <div className="kpi"><small>DO ODZYSKANIA</small><b>{fmtB(reclaim)}</b></div>
        <div className="kpi"><small>ZAZNACZONO</small><b>{selected.length} katalogów</b><em>{fmtB(selBytes)}</em></div>
      </div>
      {scanning && (() => {
        const sp = scanEv && scanEv.phase === 'hash' && scanEv.total ? Math.min(99, Math.round(scanEv.done / scanEv.total * 100)) : 0
        const wait = scanBlocked.size ? groups.filter((g) => g.copies.some((c) => scanBlocked.has(c.path)) || scanBlocked.has(g.keeper)).length : 0
        return (
          <div className="sec" role="status" aria-label="Skan trwa" style={{ borderColor: 'var(--accent)' }}>
            <div style={{ display: 'flex', gap: 12, alignItems: 'center', flexWrap: 'wrap' }}>
              <div style={{ flex: '1 1 320px' }}>
                <h3 style={{ margin: '0 0 4px' }}>Skan trwa: {scanEv?.phase === 'hash' ? `potwierdzam sumami SHA-256 (${sp}%)` : 'przeglądam katalogi'}</h3>
                <div className="muted" style={{ fontSize: 13 }}>Poniższe grupy są już potwierdzone sumami SHA-256 i nie mogą się powiększyć, więc można je przenieść lub usunąć od razu. Skan działa dalej i dopisuje kolejne grupy.{wait > 0 ? ` Grupy oznaczone „czeka na skan” (${wait}) odblokują się same, gdy skan sprawdzi pokrewne katalogi.` : ''}</div>
                <div className="comet-track" style={{ height: 8, margin: '8px 8px 0 0' }}><div className={`comet${scanPaused ? ' pd-halted' : ''}`} style={{ width: `${sp}%` }} /></div>
                {scanEv?.current && <p className="muted mono scan-path" title={scanEv.current} style={{ fontSize: 12, margin: '6px 0 0' }}><bdi>{scanEv.current}</bdi></p>}
              </div>
              <div style={{ display: 'flex', gap: 10 }}>
                <button onClick={() => scanCtl(scanPaused ? 'resume' : 'pause')}>{scanPaused ? <><RefreshCw size={15} /> Wznów skan</> : <><Pause size={15} /> Wstrzymaj skan</>}</button>
                <button className="danger" onClick={() => { diskopsScanCancel() }}>Przerwij skan</button>
              </div>
            </div>
            {scanPaused && <p className="muted" style={{ margin: '8px 0 0', fontSize: 13 }}>Skan wstrzymany, postęp jest zapisany. Grupy z listy nadal można przenosić.</p>}
          </div>
        )
      })()}
      {partial && !scanning && (
        <div className="verdict warn" role="status"><span style={{ fontSize: 22 }}>!</span><div><b>Skan nie został dokończony, więc lista jest niepełna.</b><div className="muted">Poniższe grupy są potwierdzone i można nimi zająć się normalnie. Po powrocie do „Wybór dysku” zapisany skan (jeśli jest) można wznowić.</div></div></div>
      )}
      {scanning && prelim.length > 0 && (
        <details className="sec" open={groups.length === 0}>
          <summary><b>Wstępne grupy: {prelim.length}</b> <span className="muted">(zgodne nazwy i rozmiary, sumy SHA-256 jeszcze nie sprawdzone, bez akcji)</span></summary>
          <ul style={{ margin: '8px 0 0', paddingLeft: 18, fontSize: 13 }}>
            {prelim.slice(0, 40).map((g) => <li key={g.id}><span className="chip warn sm">wstępna</span> <span className="mono" title={g.members.join('\n')}><bdi>{leafOf(g.members[0])}</bdi></span> <span className="muted">· {g.members.length} katalogi · {fmtB(g.bytes)} · czeka na potwierdzenie</span></li>)}
            {prelim.length > 40 && <li className="muted">… i {prelim.length - 40} kolejnych</li>}
          </ul>
        </details>
      )}
      {blockedGroups.length > 0 && (
        <div className="sec" role="alert" style={{ borderColor: 'var(--warn)' }}>
          <h3>Zmienione od zapisu: {changed.size} {changed.size === 1 ? 'katalog' : 'katalogów'}</h3>
          <p style={{ margin: '0 0 8px' }}>Te katalogi zmieniły się albo zniknęły, gdy program był wyłączony, więc wynik dla {blockedGroups.length} grup może już nie być prawdziwy. Pominąłem je przy zaznaczaniu. Przeskanowanie zajmie niewiele czasu, bo niezmienione pliki nie są czytane ponownie.</p>
          <ul className="mono" style={{ fontSize: 12.5, margin: '0 0 10px', paddingLeft: 18 }}>{[...changed].slice(0, 6).map(([p, st]) => <li key={p}><bdi>{p}</bdi> <span className="muted">({st === 'missing' ? 'brak' : 'zmieniony'})</span></li>)}{changed.size > 6 && <li>… i {changed.size - 6} kolejnych</li>}</ul>
          <button className="hook" onClick={rescanChanged}><ScanSearch size={15} /> Przeskanuj tylko zmienione</button>
        </div>
      )}
      <div className="tools"><button className="tonal" title="Tylko zaznacza pola w liście. Nic nie jest przenoszone ani usuwane, dopóki nie zatwierdzisz planu." onClick={suggest}><ScanSearch size={15} /> Zaznacz podpowiedzi (kopie oprócz oryginałów, tylko identyczne)</button><button className="text" onClick={() => setSel(new Set())}>Wyczyść zaznaczenie</button></div>
      {groups.length === 0 && !scanning && !partial && <div className="sec">Nie znaleziono zduplikowanych katalogów na tym dysku.</div>}
      {groups.length === 0 && scanning && <div className="sec muted">Jeszcze żadna grupa nie została potwierdzona. Pojawią się tutaj, gdy tylko skan sprawdzi ich sumy.</div>}
      {groups.map((g) => (
        <div className="group" key={g.id}>
          <div className="gh">
            <div className="gt">{leafOf(g.keeper)}<small>{copyList(g).length} katalogi · {fmt(g.keeperFiles)} plików w oryginale</small></div>
            {g.near ? <span className="chip warn sm">część zdjęć tylko w jednym z katalogów: tylko przeniesienie</span> : <span className="chip ok sm"><Check size={12} /> potwierdzona (SHA-256)</span>}
            {scanning && (scanBlocked.has(g.keeper) || g.copies.some((c) => scanBlocked.has(c.path))) && <span className="chip warn sm" title="Skan jeszcze porównuje ten lub pokrewny katalog">czeka na skan</span>}
            <button className="tonal" style={{ minHeight: 34, padding: '4px 12px' }} onClick={() => selectGroup(g)}>Zaznacz kopie</button>
          </div>
          {copyList(g).map((c) => {
            const keep = c.path === keeperOf(g)
            return (
              <div key={c.path} className={`copy ${sel.has(c.path) ? 'sel' : ''} ${keep ? 'keep' : ''}`}>
                <button className="cb" aria-label={`Zaznacz ${leafOf(c.path)}`} disabled={keep || c.locked || blocked.has(c.path)} onClick={() => toggle(g, c.path)}><Check size={18} /></button>
                <div className="info"><div className="path" title={c.path}><span className="pd"><bdi>{dirOf(c.path)}\</bdi></span><span className="pl">{leafOf(c.path)}</span></div>
                  <div className="facts"><span>{fmtB(c.bytes)}</span><span>{fmt(c.files)} plików</span>{c.locked && <span><Lock size={12} /> chroniony</span>}{changed.has(c.path) && <span style={{ color: 'var(--warn)' }}>{changed.get(c.path) === 'missing' ? 'brak katalogu' : 'zmieniony od zapisu'}</span>}{scanBlocked.has(c.path) && <span style={{ color: 'var(--warn)' }}>czeka na skan</span>}{blocked.has(c.path) && !scanBlocked.has(c.path) && !changed.has(c.path) && <span style={{ color: 'var(--warn)' }}>kopia zmieniona: przeskanuj</span>}</div></div>
                <div className="rt">{keep ? <span className="chip ok sm">Oryginał (zostaje)</span> : <>
                  {sel.has(c.path) && <div className="seg" role="group" aria-label={`Akcja dla ${leafOf(c.path)}`}>
                    <button className={actOf(c.path) === 'move' ? 'on mv' : ''} aria-pressed={actOf(c.path) === 'move'} onClick={() => setAct(g, c.path, 'move')}>Przenieś</button>
                    <button className={actOf(c.path) === 'trash' ? 'on tr' : ''} aria-pressed={actOf(c.path) === 'trash'} disabled={noBinFor(c)} title={noBinFor(c) ? 'Ten dysk nie ma Kosza Windows' : undefined} onClick={() => setAct(g, c.path, 'trash')}>Kosz</button>
                    <button className={actOf(c.path) === 'delete' ? 'on dl' : ''} aria-pressed={actOf(c.path) === 'delete'} disabled={g.near} onClick={() => setAct(g, c.path, 'delete')}>Usuń trwale</button>
                  </div>}
                  {!c.locked && <button className="text" style={{ minHeight: 32, fontSize: 13 }} onClick={() => chooseKeeper(g, c.path)}>Ten zostaje</button>}</>}</div>
              </div>
            )
          })}
        </div>
      ))}
      <div className="dock glass"><div className="row">
        <div className="sticky-sum"><b>{selected.length}</b><span>katalogi<br /><span className="muted">{fmtB(selBytes)}</span></span></div>
        <div className="seg" role="group" aria-label="Akcja dla wszystkich zaznaczonych">
          <button className={action === 'move' && !acts.size ? 'on mv' : ''} onClick={() => setAll('move')}>Wszystkie: przenieś <small>zalecane</small></button>
          <button className={action === 'trash' && !acts.size ? 'on tr' : ''} onClick={() => setAll('trash')}><Trash2 size={15} /> Wszystkie: do Kosza</button>
          <button className={action === 'delete' && !acts.size ? 'on dl' : ''} onClick={() => setAll('delete')} disabled={selected.some((c) => c.g.near)}><X size={15} /> Wszystkie: usuń trwale</button>
        </div>
        {selected.length > 0 && <span className="muted" style={{ fontSize: 13 }}>Przenieś {nOf('move')} · Kosz {nOf('trash')} · Usuń trwale {nOf('delete')}. Akcję każdego katalogu zmienisz przy nim.</span>}
        {trashNoBin && <span style={{ color: 'var(--err)', fontSize: 13 }}>Któryś katalog „do Kosza” leży na dysku bez Kosza Windows, więc skasowałoby to pliki od razu. Wybierz dla niego „Przenieś”.</span>}
        <button className="hook" title="Pokazuje plan do sprawdzenia. Na tym kroku nic jeszcze nie jest zmieniane." disabled={selected.length === 0 || trashNoBin || (anyMove && driveList.length === 0)} onClick={goPlan}>Dalej: plan i kontrola</button>
      </div></div>
    </>
  )
  if (step === 4) {
    const sp = plan?.space
    const free = sp?.free ?? destDrive?.free ?? 0
    body = (
      <>
        <div className="head"><div><h1 className="h1">Plan i kontrola przed startem</h1><p className="sub">Nic jeszcze się nie dzieje. Sprawdź plan i uruchom najpierw tryb próbny.</p></div><button onClick={() => setStep(3)}>← Wstecz: wybór katalogów</button></div>
        {anyMove && (
          <div className="sec"><h3>Miejsce docelowe (dla katalogów do przeniesienia: {nOf('move')})</h3>
            <div className="opts">
              <div><label className="muted" style={{ fontSize: 12, fontWeight: 650 }}>Dysk docelowy</label>
                <select aria-label="Dysk docelowy" value={destRoot ?? ''} onChange={(e) => { setDestRoot(e.target.value); setDestDir(`${e.target.value}FIBO_Duplikaty`) }} style={{ width: '100%', minHeight: 44, borderRadius: 14 }}>
                  {destRoot && !drive(destRoot) && <option value={destRoot}>{destRoot} (wybrany folder)</option>}
                  {driveList.map((d) => <option key={d.root} value={d.root}>{d.root} ({kindLabel(d.kind)}){isSrcRoot(d.root) ? ', zawiera duplikaty' : ''}{d.total ? `, wolne ${fmtB(d.free)}` : ''}</option>)}
                </select></div>
              <div><label className="muted" style={{ fontSize: 12, fontWeight: 650 }}>Folder docelowy</label><div style={{ display: 'flex', gap: 8 }}><input className="dir" aria-label="Folder docelowy" type="text" value={destDir} onChange={(e) => { setDestDir(e.target.value); if (/^([A-Za-z]:|\\\\)/.test(e.target.value)) setDestRoot(rootOf(e.target.value)) }} style={{ flex: 1 }} />
                  <button type="button" onClick={chooseDestFolder}>Wybierz folder…</button></div>
                <p className="muted" style={{ fontSize: 12, margin: '6px 0 0' }}>W oknie wyboru użyj „Utwórz nowy folder”, albo wpisz nową nazwę w polu. Brakujące foldery zostaną utworzone.</p></div>
            </div>
            {sp && <div className={`verdict ${sp.level}`} style={{ marginTop: 12 }}><span style={{ fontSize: 26 }}>{sp.level === 'ok' ? '✓' : sp.level === 'warn' ? '!' : '✗'}</span>
              <div style={{ flex: 1 }}><b>{sp.level === 'ok' ? 'Miejsca wystarczy.' : sp.level === 'warn' ? 'Zmieści się, ale zapas jest mały.' : 'Nie ma wystarczająco miejsca.'}</b><div className="muted">Potrzeba {fmtB(sp.need)} · wolne {fmtB(sp.free)} · rezerwa {fmtB(sp.margin)}</div></div>
              <div style={{ flex: 1, maxWidth: 420 }}><div className="bar tall"><span style={{ width: `${destDrive?.total ? (destDrive.total - free) / destDrive.total * 100 : 0}%`, background: 'var(--accent)' }} /><span style={{ width: `${destDrive?.total ? Math.min(sp.need, free) / destDrive.total * 100 : 0}%`, background: sp.level === 'err' ? 'var(--err)' : 'var(--hook)' }} /></div></div></div>}
          </div>
        )}
        <div className="cols">
          <div className="sec"><h3>Co zostanie zrobione ({selected.length} katalogów)</h3>
            <table><thead><tr><th>Katalog</th><th>Działanie</th><th className="n">Rozmiar</th></tr></thead><tbody>
              {selected.map((c) => <tr key={c.path}><td className="mono" title={c.path}>{c.path}</td><td>{actOf(c.path) === 'move' ? <span className="mono" title={`${destDir}\\${leafOf(c.path)}`}>→ {destDir}\{leafOf(c.path)}</span> : actOf(c.path) === 'trash' ? 'Do Kosza' : <span style={{ color: 'var(--err)' }}>Usunięcie trwałe</span>}</td><td className="n"><b>{fmtB(c.bytes)}</b></td></tr>)}
            </tbody></table>
            {anyMove && <div className="opt" style={{ marginTop: 12 }}><div style={{ flex: 1 }}><b>Po weryfikacji, oryginały:</b><p>{noBin ? 'Dysk nie ma Kosza, więc oryginały trafią do folderu „_FIBO_do_usuniecia” na tym samym dysku. Miejsce zwolni się dopiero po opróżnieniu kwarantanny (przycisk „Opróżnij kwarantannę” w widoku „Dysk” i w raporcie).' : 'Idą do Kosza Windows, skąd można je przywrócić.'}</p></div>
              <div className="seg"><button className={after === 'trash' ? 'on tr' : ''} onClick={() => setAfter('trash')}>{noBin ? 'Do kwarantanny' : 'Do Kosza'}</button><button className={after === 'keep' ? 'on' : ''} onClick={() => setAfter('keep')}>Zostaw</button></div></div>}
          </div>
          <div className="sec"><h3>Kontrole bezpieczeństwa</h3><div className="check">
            {planErr && <div className="ck err"><span className="ci">✗</span><div><b>Nie udało się sprawdzić planu</b><p>{planErr}</p></div></div>}
            {plan?.checks.map((c, i) => <div key={i} className={`ck ${c.level}`}><span className="ci">{c.level === 'ok' ? '✓' : c.level === 'warn' ? '!' : '✗'}</span><div><b>{c.title}</b><p>{c.text}</p></div></div>)}
            {anyMove && <div className="ck ok"><span className="ci">✓</span><div><b>Jak działa przeniesienie</b><p>Najpierw kopia, potem sprawdzenie sum SHA-256 każdego pliku, dopiero wtedy źródło. Do końca weryfikacji oryginał nie jest ruszany.</p></div></div>}
            {(srcDrive?.kind === 'network' || destDrive?.kind === 'network') && <div className="ck warn"><span className="ci">!</span><div><b>Dysk sieciowy</b><p>Odczyt jest wolniejszy. Po zerwaniu połączenia operacja czeka i wznawia się od ostatniego zweryfikowanego pliku. Tylko sieć lokalna, bez internetu.</p></div></div>}
            <div className="ck ok"><span className="ci">✓</span><div><b>Brak internetu</b><p>Ta operacja nie łączy się z internetem. Każdy krok trafia do dziennika na tym komputerze.</p></div></div>
          </div></div>
        </div>
        <div className="sec"><h3>Tryb próbny (symulacja)</h3><p className="muted" style={{ margin: '0 0 10px' }}>Przechodzi przez cały plan bez kopiowania i bez usuwania. Wynik trafia do dziennika. Przycisk „Uruchom tryb próbny” jest na dolnym pasku, który zawsze widać.</p>
          <div style={{ display: 'flex', gap: 12, alignItems: 'center', flexWrap: 'wrap' }}>{dry.busy && <span className="muted">Symuluję…</span>}
            {dry.report && <span className="chip ok"><Check size={14} /> Próba zakończona: {dry.report.results.length} katalogów, {fmt(dry.report.results.reduce((n, r) => n + r.files, 0))} plików, {fmtB(dry.report.bytesDone)}, 0 błędów</span>}</div></div>
        {anyDelete && <div className="sec" style={{ borderColor: 'var(--err)' }}><h3 style={{ color: 'var(--err)' }}>Potwierdź trwałe usunięcie ({nOf('delete')} {nOf('delete') === 1 ? 'katalog' : 'katalogów'})</h3><p className="muted" style={{ margin: '0 0 8px' }}>Trwale zniknie: <span className="mono">{selected.filter((c) => actOf(c.path) === 'delete').slice(0, 5).map((c) => leafOf(c.path)).join(', ')}{nOf('delete') > 5 ? ` i ${nOf('delete') - 5} kolejnych` : ''}</span>. Przed usunięciem FIBO porówna zawartość każdego z nich z kopią, która zostaje (w każdej grupie zostaje co najmniej jedna). Wpisz słowo <b>USUŃ</b> (może być bez ogonka: USUN). Tego nie da się cofnąć.</p><input className="dir" aria-label="Słowo potwierdzające usunięcie" style={{ maxWidth: 240 }} type="text" value={word} onChange={(e) => setWord(e.target.value)} placeholder="USUŃ" /></div>}
        <div className="dock glass"><div className="row" style={{ justifyContent: 'flex-end' }}>
          <button onClick={() => setStep(3)}>← Wstecz</button>
          <button className="tonal" title="Symuluje plan bez zmian na dyskach." disabled={dry.busy || hasErr} onClick={runDry}>{dry.busy ? 'Symuluję…' : 'Uruchom tryb próbny'}</button>
          <button className={anyDelete ? 'danger' : 'hook'} disabled={hasErr || needWord || !plan} onClick={start}>{anyDelete ? `Wykonaj plan (w tym trwałe usunięcie: ${nOf('delete')})` : anyMove && !anyTrash ? 'Rozpocznij przenoszenie z weryfikacją' : !anyMove ? 'Przenieś do Kosza' : 'Wykonaj plan'}</button>
        </div></div>
      </>
    )
  }
  if (step === 5) {
    const queue = runSel ?? selected
    const total = ev?.totalBytes ?? queue.reduce((n, c) => n + c.bytes, 0)
    const verified = ev?.verified ?? 0
    const copied = Math.min(total, ev?.copied ?? 0)
    const pct = total ? Math.min(100, ((copied + verified) / 2) / total * 100) : 0
    const left = Math.max(0, total - verified)
    const rate = (ev?.rate ?? 0) / 1e6
    const eta = rate > 0 ? left / (rate * 1e6) : 0
    const offline = ev?.phase === 'offline'
    const mx = Math.max(120, Math.ceil(Math.max(...hist, 60) * 1.3 / 20) * 20)
    const pts = hist.map((v, i) => [i / 69 * 560, 112 - v / mx * 100] as const)
    const line = pts.map((p, i) => `${i ? 'L' : 'M'}${p[0].toFixed(1)} ${p[1].toFixed(1)}`).join('')
    const sfree = (srcDrive?.free ?? 0) + (ev?.freed ?? 0)
    const dfree = Math.max(0, (destDrive?.free ?? 0) - copied)
    return (
      <div className="dc" ref={topRef}>{stepper}
        <div className="head"><div><h1 className="h1">Centrum operacji</h1><p className="sub">{`Wykonuję plan: przenieś ${nOf('move', queue)}, Kosz ${nOf('trash', queue)}, usuń trwale ${nOf('delete', queue)}. Oryginał jest ruszany dopiero po potwierdzeniu kopii lub porównaniu z zachowanym katalogiem.`}</p></div>
          <span className="chip ok">Internet: 0 B wysłano · 0 połączeń zewnętrznych</span></div>
        <div className="ops">
          <div className="hero">
            <div className="dcring"><svg viewBox="0 0 120 120" width="230" height="230"><circle cx="60" cy="60" r="52" fill="none" stroke="#2a2766" strokeWidth="11" /><circle cx="60" cy="60" r="52" fill="none" stroke="#6d5bf0" strokeWidth="11" strokeLinecap="round" strokeDasharray={`${326.7 * pct / 100} 326.7`} transform="rotate(-90 60 60)" /><circle cx="60" cy="60" r="40" fill="none" stroke="#4cc38a" strokeWidth="6" strokeLinecap="round" strokeDasharray={`${251.3 * (total ? verified / total : 0)} 251.3`} transform="rotate(-90 60 60)" /></svg>
              <div className="c"><div><b>{Math.floor(pct)}%</b><div style={{ fontSize: 12, color: 'var(--muted)' }}>{paused ? 'wstrzymano' : offline ? 'brak połączenia' : 'w toku'}</div></div></div></div>
            <div>
              {paused && <div className="verdict warn" role="status" style={{ marginBottom: 12 }}><span style={{ fontSize: 22 }}>❚❚</span><div><b>Wstrzymano.</b><div className="muted">Postęp jest zapisany na dysku po każdym pliku. Możesz też zamknąć program: po ponownym uruchomieniu wybierz „Wznów”. Oryginały są nietknięte do końca weryfikacji.</div></div></div>}
              {offline && <div className="verdict warn" style={{ marginBottom: 12 }}><span style={{ fontSize: 24 }}>!</span><div><b>Brak połączenia z dyskiem. Czekam i ponawiam…</b><div className="muted">Operacja wstrzymana. Oryginały są nietknięte, nic nie zostało utracone.</div></div></div>}
              <div className="kpis" style={{ marginTop: 0 }}>
                <div className="kpi"><small>PRZENIESIONO (ZWERYFIKOWANE)</small><b style={{ color: 'var(--ok)' }}>{fmtB(verified)}</b><em>z {fmtB(total)}</em></div>
                <div className="kpi"><small>POZOSTAŁO</small><b>{fmtB(left)}</b><em>{ev ? ev.items - ev.item : queue.length} z {ev?.items ?? queue.length} katalogów</em></div>
                <div className="kpi"><small>PRĘDKOŚĆ</small><b>{Math.round(rate)} MB/s</b><em>pozostało ~ {dur(eta)}</em></div>
                <div className="kpi"><small>PLIKI</small><b>{fmt(ev?.filesDone ?? 0)}</b><em>z {fmt(ev?.filesTotal ?? 0)}</em></div>
                <div className="kpi"><small>BŁĘDY / NIEZGODNOŚCI</small><b style={{ color: 'var(--ok)' }}>0</b><em>w razie niezgodności kopia jest kasowana i powtarzana</em></div>
                <div className="kpi"><small>UPŁYNĘŁO</small><b>{dur(elapsed / 1000)}</b></div>
              </div>
              <div className="comet-track" style={{ height: 12, margin: '0 8px 12px 0', background: '#2a2766' }} aria-hidden><div className={`comet${paused ? ' pd-halted' : ev?.phase === 'done' ? ' pd-done' : ''}`} style={{ width: `${pct}%` }} /></div>
              <div className="stack"><span className="c-ver" style={{ width: `${total ? verified / total * 100 : 0}%` }} /><span className={`c-cpy ${paused ? '' : 'pulse-b'}`} style={{ width: `${total ? Math.max(0, copied - verified) / total * 100 : 0}%` }} /></div>
              <div className="lg"><span><i className="c-ver" />Zweryfikowane i przeniesione</span><span><i className="c-cpy" />Skopiowane, czeka na weryfikację</span><span><i style={{ background: '#2a2766' }} />Czeka</span></div>
              <div style={{ display: 'flex', gap: 10, marginTop: 12, flexWrap: 'wrap' }}>
                <button onClick={() => ctl(paused ? 'resume' : 'pause')}>{paused ? <><RefreshCw size={15} /> Wznów</> : <><Pause size={15} /> Wstrzymaj (można wznowić)</>}</button>
                <button className="danger" onClick={() => ctl('cancel')}><X size={15} /> Przerwij bezpiecznie</button>
                <span className="muted" style={{ alignSelf: 'center', fontSize: 12.5 }}>„Przerwij” niczego nie niszczy: niezweryfikowane kopie są kasowane z celu, oryginały zostają.</span>
              </div>
            </div>
          </div>
          <div className="cols" style={{ marginTop: 14 }}>
            <div className="sec"><h3>Prędkość w czasie</h3>
              <svg viewBox="0 0 560 120" width="100%" height="120" role="img" aria-label="Wykres prędkości kopiowania w czasie">
                {[1, 2, 3, 4].map((k) => { const v = Math.round(mx * k / 5); const y = 112 - v / mx * 100; return <g key={k}><line x1="0" x2="560" y1={y} y2={y} stroke="#34306b" strokeDasharray="3 5" /><text x="4" y={y - 3} fill="#7e7ab0" fontSize="10">{v} MB/s</text></g> })}
                {pts.length > 1 && <><path d={`${line}L${pts[pts.length - 1][0]} 120L${pts[0][0]} 120Z`} fill="#6d5bf0" opacity=".3" /><path d={line} fill="none" stroke="#ffb627" strokeWidth="2.4" strokeLinejoin="round" /></>}
              </svg></div>
            <div className="sec"><h3>Wolne miejsce na dyskach</h3><div className="grid" style={{ gap: 10 }}>
              {srcDrive && srcDrive.total > 0 && <div className="kpi"><small>Źródło · {srcDrive.root}</small><div className="bar tall" style={{ margin: '8px 0 6px', background: '#2a2766' }}><span style={{ width: `${(srcDrive.total - sfree) / srcDrive.total * 100}%`, background: 'var(--accent)' }} /></div><b>{fmtB(sfree)}</b> <em>wolne{ev?.freed ? ` (+${fmtB(ev.freed)})` : ''}</em><Area data={freeHist.src} color="#4cc38a" label="Wolne miejsce na dysku źródłowym w czasie" /></div>}
              {anyMove && destDrive && destDrive.total > 0 && <div className="kpi"><small>Cel · {destDrive.root}</small><div className="bar tall" style={{ margin: '8px 0 6px', background: '#2a2766' }}><span style={{ width: `${(destDrive.total - dfree) / destDrive.total * 100}%`, background: 'var(--accent)' }} /></div><b>{fmtB(dfree)}</b> <em>wolne (−{fmtB(copied)})</em><Area data={freeHist.dst} color="#ffb627" label="Wolne miejsce na dysku docelowym w czasie" /></div>}
            </div></div>
          </div>
          <div className="cols">
            <div className="sec"><h3>Kolejka katalogów</h3><div className="q">
              {queue.map((c, i) => {
                const cur = ev ? ev.item : 0
                const dn = ev ? i < cur || ev.phase === 'done' : false
                const act = i === cur && !dn
                return <div key={c.path} className={`qi ${act ? 'act' : ''} ${dn ? 'done' : ''}`}><span className="st">{dn ? '✓' : i + 1}</span>
                  <div><div className="nm" title={c.path}>{leafOf(c.path)}</div>
                    {actOf(c.path) === 'move' ? <div className="ph"><span className={act && ev?.phase === 'copy' ? 'on' : dn || (act && ev?.phase !== 'copy') ? 'ok' : ''}>1 Kopiuję</span>›<span className={act && ev?.phase === 'verify' ? 'on' : dn || (act && ev?.phase === 'release') ? 'ok' : ''}>2 Weryfikuję SHA-256</span>›<span className={dn ? 'ok' : act && ev?.phase === 'release' ? 'on' : ''}>3 Zwalniam źródło</span></div> : <div className="ph"><span className={dn ? 'ok' : act ? 'on' : ''}>Porównanie z kopią → {actOf(c.path) === 'trash' ? 'Kosz' : 'usunięcie'}</span></div>}
                  </div><div className="sz"><b style={{ color: 'var(--text)' }}>{dn ? 100 : act ? Math.round(pct) : 0}%</b><br />{fmtB(c.bytes)}</div></div>
              })}
            </div></div>
            <div className="sec"><h3>Dziennik operacji <span className="chip sm" style={{ marginLeft: 'auto' }}>tylko lokalnie</span></h3>
              <div className="log">{log.map((l, i) => <div key={i}>{l}</div>)}</div>
              <div className="muted" style={{ fontSize: 12.5, marginTop: 8 }}>Pełny dziennik (skąd, dokąd, rozmiar, SHA-256, czas): <span className="mono">{journal}</span></div></div>
          </div>
        </div>
        {reportPanel}
      </div>
    )
  }
  const doneOf = (a: DiskAction) => report?.results.filter((r) => r.status === 'done' && (runSel ?? []).some((c) => c.path === r.source && actOf(c.path) === a)).length ?? 0
  if (step === 6 && report) body = (
    <>
      <div className="head"><div><h1 className="h1">{report.resumable ? 'Wstrzymano, bo dysk przestał odpowiadać: postęp zapisany' : report.aborted ? 'Przerwano: nic nie zginęło' : report.results.some((r) => r.status === 'failed') ? 'Zakończono z uwagami: nic nie zginęło' : 'Gotowe: nic nie zginęło'}</h1></div></div>
      {report.resumable && <div className="verdict warn" role="status"><span style={{ fontSize: 24 }}>!</span><div><b>Podłącz dysk i wróć do zakładki Porządki: pojawi się „Wznów”.</b><div className="muted">Skopiowane i zweryfikowane pliki są zapisane, oryginały nietknięte. Wznowienie ponownie sprawdzi sumy już skopiowanych plików.</div></div></div>}
      <div className="donebox"><span style={{ color: 'var(--ok)', fontSize: 38 }}>✓</span><div style={{ flex: 1 }}>
        <b style={{ fontSize: 18 }}>{report.dryRun ? 'Symulacja zakończona.' : `Wykonano ${fmtB(report.bytesDone)}: przeniesiono ${doneOf('move')}, do Kosza ${doneOf('trash')}, usunięto trwale ${doneOf('delete')}.`}</b>
        <div className="muted">Zwolniono {fmtB(Math.max(0, report.freed - inQuar))} na dyskach źródłowych{inQuar > 0 ? `, a ${fmtB(inQuar)} czeka w kwarantannie` : ''} · 0 B wysłano do internetu</div></div></div>
      {inQuar > 0 && <div className="verdict warn" role="status"><span style={{ fontSize: 22 }}>!</span><div><b>Oryginały są w folderze „{QUAR}” na dysku źródłowym.</b><div className="muted">To zamierzone: dysk nie ma Kosza, więc po zweryfikowanej kopii oryginał jest tylko odłożony na bok, a miejsce nie zostało jeszcze zwolnione. Kiedy będziesz pewien kopii, użyj „Opróżnij kwarantannę” poniżej.</div></div></div>}
      <div className="sec"><h3>Podsumowanie w wykresach</h3>
        <div style={{ display: 'flex', gap: 24, flexWrap: 'wrap', alignItems: 'center' }}>
          <div style={{ textAlign: 'center' }}><Donut label="Udział katalogów: gotowe, nie wykonano, pominięto" parts={[
            { v: report.results.filter((r) => r.status === 'done').reduce((n, r) => n + r.bytes, 0), c: 'var(--ok)' },
            { v: report.results.filter((r) => r.status === 'failed').reduce((n, r) => n + r.bytes, 0), c: 'var(--err)' },
            { v: report.results.filter((r) => r.status === 'skipped').reduce((n, r) => n + r.bytes, 0), c: 'var(--warn)' }]} />
            <div className="lg" style={{ justifyContent: 'center' }}><span><i style={{ background: 'var(--ok)' }} />gotowe</span><span><i style={{ background: 'var(--err)' }} />nie wykonano</span><span><i style={{ background: 'var(--warn)' }} />pominięto</span></div></div>
          <div style={{ flex: '1 1 320px' }}>
            {report.results.map((r) => { const mx = Math.max(1, ...report.results.map((x) => x.bytes)); return (
              <div key={r.source} style={{ margin: '6px 0' }}><div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 13 }}><span className="mono">{leafOf(r.source)}</span><span className="muted">{fmtB(r.bytes)}</span></div>
                <div className="bar"><span style={{ width: `${r.bytes / mx * 100}%`, background: r.status === 'done' ? 'var(--ok)' : r.status === 'failed' ? 'var(--err)' : 'var(--warn)' }} /></div></div>) })}
          </div>
        </div></div>
      <div className="sec"><h3>Wyniki katalogów</h3>{report.results.some((r) => r.status === 'changed') && <p className="muted" style={{ margin: '0 0 8px' }}>Katalogi oznaczone jako zmienione były modyfikowane po zapisie postępu. Ich oryginały zostały nietknięte; wybierz „Szukaj ponownie”, żeby sprawdzić je na nowo.</p>}<table><thead><tr><th>Katalog</th><th>Wynik</th><th className="n">Rozmiar</th></tr></thead><tbody>
        {report.results.map((r) => <tr key={r.source}><td className="mono">{r.source} <span className="chip sm">{actLabel(actOf(r.source))}</span>{r.dest ? <><br /><span className="muted">→ {r.dest}</span></> : null}</td><td><span className={`chip sm ${r.status === 'done' ? 'ok' : r.status === 'failed' ? 'err' : 'warn'}`}>{r.status === 'done' ? 'gotowe' : r.status === 'failed' ? 'nie wykonano' : r.status === 'changed' ? 'zmieniony, pominięto' : 'pominięto'}</span> <span className="muted">{r.message}</span></td><td className="n">{fmtB(r.bytes)}</td></tr>)}
      </tbody></table>
        <p className="muted" style={{ fontSize: 13 }}>Dziennik: <span className="mono">{journal}</span>. Oryginały przeniesione do Kosza lub kwarantanny można stamtąd przywrócić.</p></div>
      <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap' }}>{(found?.length ?? 0) > 0 && !report.resumable && <button className="hook" onClick={backToList}>Wróć do listy duplikatów{scanning ? ' (skan trwa dalej)' : ''}</button>}<button className={(found?.length ?? 0) > 0 && !report.resumable ? '' : 'hook'} disabled={scanning} title={scanning ? 'Skan jeszcze trwa' : undefined} onClick={() => { setSel(new Set()); startScan(picked) }}>Szukaj ponownie</button><button onClick={() => { setSel(new Set()); setStep(1) }}>Wybór dysku</button></div>
    </>
  )
  return <div className="dc" ref={topRef}>{stepper}{body}{quarantinePanel}{reportPanel}</div>
}
