import { useCallback, useEffect, useRef, useState } from 'react'
import { listen } from '@tauri-apps/api/event'
import { Pause, RefreshCw } from './FiboIcons'
import {
  bookAck, bookConnected, bookControl, bookCopies, bookDisks, bookForget, bookRename, bookReport, bookScan, bookSearch, bookSingles, bookState, bookSummary,
  diskopsReportSave, pickFolder,
  type BookConnected, type BookCopy, type BookDisk, type BookFound, type BookEvent, type BookMap, type BookOutcome, type BookSingle, type BookState, type BookSummaryRun,
} from './api'

/**
 * Księga dysków i Mapa kopii. Księga to stały spis zdjęć z wielu dysków (także odłączonych), zapisany tylko lokalnie.
 * Mapa kopii pokazuje, ile identycznych kopii (ten sam SHA-256) ma każde zdjęcie i na ilu dyskach, i które są w jednym egzemplarzu.
 * Zakładka tylko czyta dyski i zapisuje własną bazę; niczego nie przenosi ani nie usuwa.
 */
type Step = 1 | 2 | 3
const fmt = (n: number) => Math.round(n).toLocaleString('pl-PL')
export const fmtSize = (n: number) => n >= 1e12 ? `${(n / 1e12).toFixed(2).replace('.', ',')} TB` : n >= 1e9 ? `${(n / 1e9).toFixed(n >= 1e11 ? 0 : 1).replace('.', ',')} GB` : n >= 1e6 ? `${(n / 1e6).toFixed(n >= 1e8 ? 0 : 1).replace('.', ',')} MB` : `${Math.max(0, Math.round(n / 1e3))} KB`
const day = (t: number | null) => (t ? new Date(t * 1000).toLocaleDateString('pl-PL') : 'nigdy')
const secs = (s: number) => (s >= 90 ? `${Math.round(s / 60)} min` : `${s.toFixed(1).replace('.', ',')} s`)

/** Zdanie o ostatnim skanie dysku: czasy i ile pracy oszczędzono (pliki niezmienione i duże pliki znane z odcisku nie są czytane w całości). */
export function statsLine(stats: string | null): string {
  if (!stats) return ''
  try {
    const o = JSON.parse(stats) as BookOutcome
    const all = o.readBytes + o.skippedBytes
    const pct = all > 0 ? Math.round((o.skippedBytes * 100) / all) : 0
    return `Ostatni skan: spis ${secs(o.listSecs)}, czytanie ${secs(o.readSecs)}. Przeczytano ${fmtSize(o.readBytes)}, pominięto ${fmtSize(o.skippedBytes)} (${pct}% pracy zaoszczędzone). Nowe ${fmt(o.added)}, zmienione ${fmt(o.changed)}, bez zmian ${fmt(o.unchanged)}.`
  } catch { return '' }
}

const PHASE: Record<string, string> = { list: 'Przeglądam foldery', read: 'Liczę odciski plików', confirm: 'Potwierdzam kopie pełnym SHA-256', save: 'Zapisuję' }

export function DiskBook({ say, onBusy }: { say: (m: string, kind?: 'ok' | 'err') => void; onBusy?: (b: boolean) => void }) {
  const [step, setStep] = useState<Step>(1)
  const [disks, setDisks] = useState<BookDisk[]>([])
  const [conn, setConn] = useState<BookConnected[]>([])
  const [map, setMap] = useState<BookMap | null>(null)
  const [singles, setSingles] = useState<BookSingle[]>([])
  const [filterDisk, setFilterDisk] = useState('')
  const [more, setMore] = useState(true)
  const [open, setOpen] = useState<string | null>(null)
  const [copies, setCopies] = useState<BookCopy[]>([])
  const [scanning, setScanning] = useState(false)
  const [paused, setPaused] = useState(false)
  const [ev, setEv] = useState<BookEvent | null>(null)
  const [run, setRun] = useState<BookSummaryRun | null>(null)
  const [err, setErr] = useState('')
  const [note, setNote] = useState('')
  const [similar, setSimilar] = useState(false)
  const [rename, setRename] = useState<{ id: string; v: string } | null>(null)
  const [forgetId, setForgetId] = useState<string | null>(null)
  const [rep, setRep] = useState('')
  const [repOpen, setRepOpen] = useState(false)
  const [repSaved, setRepSaved] = useState('')
  const [q, setQ] = useState({ text: '', disk: '', kind: 0 as 0 | 1 | 2, from: '', to: '' })
  const [found, setFound] = useState<BookFound[] | null>(null)
  const [foundMore, setFoundMore] = useState(false)
  const alive = useRef(true)
  const PAGE = 50

  const reload = useCallback(async () => {
    try {
      const [d, c, m] = await Promise.all([bookDisks(), bookConnected(), bookSummary()])
      if (!alive.current) return
      setDisks(d); setConn(c); setMap(m)
    } catch (e) { if (alive.current) setErr(String(e)) }
  }, [])
  const loadSingles = useCallback(async (disk: string, offset: number) => {
    try {
      const rows = await bookSingles(disk || null, PAGE, offset)
      if (!alive.current) return
      setSingles((s) => (offset === 0 ? rows : [...s, ...rows])); setMore(rows.length === PAGE)
    } catch (e) { if (alive.current) setErr(String(e)) }
  }, [])
  const search = async (offset = 0) => {
    const t = (d: string, end: boolean) => (d ? Math.floor(new Date(`${d}T${end ? '23:59:59' : '00:00:00'}`).getTime() / 1000) : null)
    try {
      const rows = await bookSearch(q.text, q.disk || null, q.kind, t(q.from, false), t(q.to, true), PAGE, offset)
      if (!alive.current) return
      setErr(''); setFound((f) => (offset === 0 || !f ? rows : [...f, ...rows])); setFoundMore(rows.length === PAGE)
    } catch (e) { if (alive.current) setErr(String(e)) }
  }
  useEffect(() => { onBusy?.(scanning) }, [scanning, onBusy])

  const finished = useCallback((d: BookState['done']) => {
    setScanning(false); setPaused(false); setEv(null)
    if (!d) return
    bookAck().catch(() => {})
    if ('Err' in d) { setErr(d.Err === 'przerwano' ? 'Skan przerwany. To, co zdążono zapisać, zostało w księdze.' : d.Err); return }
    setErr(''); setRun(d.Ok)
    reload()
  }, [reload])

  useEffect(() => {
    alive.current = true
    // Po powrocie do zakładki (albo przeładowaniu okna) pytamy program, co się dzieje.
    reload()
    bookState().then((s) => {
      if (!alive.current || !s) return
      setScanning(s.scanning); setPaused(s.paused); setEv(s.event)
      if (s.note) setNote(s.note)
      if (s.done) finished(s.done)
    }).catch(() => {})
    const subs = [
      listen<BookEvent>('book-progress', (e) => setEv(e.payload)),
      listen<{ Ok: BookSummaryRun } | { Err: string }>('book-done', (e) => finished(e.payload)),
    ]
    return () => { alive.current = false; subs.forEach((p) => p.then((f) => f())) }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])
  useEffect(() => { if (step === 2) { reload(); loadSingles(filterDisk, 0) } }, [step, filterDisk, loadSingles, reload])

  const start = async (roots: string[]) => {
    setErr(''); setRun(null)
    try { setScanning(true); setPaused(false); setEv({ phase: 'list', disk: '', diskName: '', item: 0, items: roots.length, done: 0, total: 0, bytesDone: 0, bytesTotal: 0, current: '' }); await bookScan(roots, similar) }
    catch (e) { setScanning(false); setEv(null); setErr(String(e)) }
  }
  const addFolder = async () => { const d = await pickFolder('Wybierz dysk lub folder ze zdjęciami do spisania'); if (d) start([d]) }
  const copyText = async (text: string) => {
    try { await navigator.clipboard.writeText(text); return true } catch { /* awaryjnie */ }
    const a = document.createElement('textarea'); a.value = text; document.body.appendChild(a); a.select()
    try { return document.execCommand('copy') } finally { a.remove() }
  }
  const showReport = async () => { setRepOpen(true); try { setRep(await bookReport()) } catch (e) { setRep(`Nie udało się zrobić raportu: ${e}`) } }
  const showCopies = async (s: BookSingle) => {
    const k = `${s.disk}|${s.rel}`
    if (open === k) { setOpen(null); return }
    setOpen(k); setCopies([])
    try { setCopies(await bookCopies(s.disk, s.rel)) } catch { setCopies([]) }
  }

  const pct = ev && ev.bytesTotal ? Math.min(99, Math.round((ev.bytesDone / ev.bytesTotal) * 100)) : ev && ev.total ? Math.min(99, Math.round((ev.done / ev.total) * 100)) : 0
  const bar = scanning && (
    <div className="sec" role="status" style={{ borderColor: 'var(--accent)' }}>
      <b>{ev ? PHASE[ev.phase] ?? 'Pracuję' : 'Pracuję'}{ev && ev.items > 1 ? ` (dysk ${ev.item + 1} z ${ev.items})` : ''}{ev?.diskName ? `: ${ev.diskName}` : ''}</b>
      {ev?.phase === 'list' && <span className="muted"> · znaleziono {fmt(ev.done)} plików</span>}
      {ev && (ev.phase === 'read' || ev.phase === 'confirm') && <span className="muted"> · {fmt(ev.done)} z {fmt(ev.total)} plików do przeczytania ({pct}%)</span>}
      <div className="comet-track" style={{ height: 8, margin: '8px 0' }}><div className={`comet${paused ? ' pd-halted' : ''}${ev?.phase === 'list' ? ' pd-indet' : ''}`} style={{ width: `${pct}%` }} /></div>
      {ev?.current && <p className="muted mono scan-path" style={{ fontSize: 12, margin: '0 0 8px' }}><bdi>{ev.current}</bdi></p>}
      <div style={{ display: 'flex', gap: 10 }}>
        <button onClick={() => { bookControl(paused ? 'resume' : 'pause'); setPaused(!paused) }}>{paused ? <><RefreshCw size={15} /> Wznów</> : <><Pause size={15} /> Wstrzymaj</>}</button>
        <button className="danger" onClick={() => bookControl('cancel')}>Przerwij</button>
      </div>
      <p className="muted" style={{ fontSize: 13, margin: '8px 0 0' }}>Tylko odczyt. Przerwanie, odłączenie dysku albo zamknięcie programu niczego nie psuje: skan wznowi się od miejsca przerwania, a niezmienionych plików nie czyta drugi raz.</p>
    </div>
  )

  const stale = (d: BookDisk) => !d.online && d.lastScan != null && Date.now() / 1000 - d.lastScan > 90 * 86400
  const newOnes = conn.filter((c) => !c.knownAs)

  let body: React.ReactNode
  if (step === 1) body = (
    <>
      <div className="head"><div><h1 className="h1">Księga dysków</h1><p className="sub">Stały spis zdjęć i filmów z wszystkich Twoich dysków, także tych, które teraz są odłączone. Skanujesz dysk, gdy jest podłączony, a księga pamięta go dalej. Dane zostają tylko na tym komputerze.</p></div></div>
      {note && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>{note}</div></div>}
      {disks.length === 0 && !scanning && <div className="sec"><b>Księga jest jeszcze pusta.</b><p className="muted" style={{ margin: '6px 0 0' }}>Podłącz dysk ze zdjęciami i kliknij „Dodaj do księgi i skanuj” albo wskaż folder. Pierwszy skan dużego dysku trwa dłużej, kolejne tylko dla zmian.</p></div>}
      <div className="grid drives" style={{ display: 'grid', gap: 12 }}>
        {disks.map((d) => (
          <div key={d.id} className="sec" style={{ margin: 0 }}>
            <h3 style={{ marginBottom: 4 }}>
              {rename?.id === d.id
                ? <input aria-label="Nowa nazwa dysku" value={rename.v} autoFocus onChange={(e) => setRename({ id: d.id, v: e.target.value })} onKeyDown={async (e) => { if (e.key === 'Enter') { try { await bookRename(d.id, rename.v); setRename(null); reload() } catch (x) { say(String(x), 'err') } } if (e.key === 'Escape') setRename(null) }} />
                : <span>{d.name}</span>}
              <span className={`chip sm ${d.online ? 'ok' : ''}`} style={{ marginLeft: 'auto' }}>{d.online ? `podłączony ${d.nowAt ?? ''}` : 'odłączony'}</span>
            </h3>
            <div className="muted" style={{ fontSize: 13 }}>
              {fmt(d.files)} plików · {fmtSize(d.bytes)} · ostatni skan: {day(d.lastScan)} {d.lastScan ? (d.complete ? '(cały dysk)' : '(niepełny)') : ''}
            </div>
            <div style={{ margin: '8px 0', display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              <span className={`chip sm ${d.uniqueFiles ? 'warn' : 'ok'}`} title="Zdjęcia, których jedyny znany egzemplarz leży na tym dysku">{fmt(d.uniqueFiles)} w jednym egzemplarzu ({fmtSize(d.uniqueBytes)})</span>
              {d.unresolved > 0 && <span className="chip sm warn" title="Ten sam odcisk co inny plik, ale brak pełnego SHA-256: podłącz drugi dysk i przeskanuj">{fmt(d.unresolved)} czeka na potwierdzenie</span>}
              {d.cloud > 0 && <span className="chip sm" title="Pliki tylko w chmurze nie są pobierane, więc nie mają odcisku">{fmt(d.cloud)} tylko w chmurze</span>}
              {stale(d) && <span className="chip sm warn">spis starszy niż 3 miesiące</span>}
            </div>
            {statsLine(d.stats) && <p className="muted" style={{ fontSize: 12.5, margin: '0 0 8px' }}>{statsLine(d.stats)}</p>}
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              <button className={d.lastScan ? undefined : 'hook'} disabled={!d.online || scanning || !d.nowAt} title={d.online ? 'Czyta ten dysk i zapisuje jego spis w księdze. Nie zmienia, nie przenosi i nie usuwa żadnego pliku.' : 'Podłącz dysk, żeby go przeskanować'} onClick={() => d.nowAt && start([d.nowAt])}>{d.lastScan ? 'Skanuj ponownie' : 'Skanuj'}</button>
              <button title="Zmienia tylko nazwę dysku w księdze. Dysk i pliki zostają bez zmian." disabled={scanning} onClick={() => setRename({ id: d.id, v: d.name })}>Zmień nazwę</button>
              {forgetId === d.id
                ? <><button className="danger" onClick={async () => { try { await bookForget(d.id); setForgetId(null); reload() } catch (x) { say(String(x), 'err') } }}>Tak, zapomnij ten dysk</button><button onClick={() => setForgetId(null)}>Nie</button></>
                : <button title="Usuwa z księgi spis tego dysku (po potwierdzeniu). Pliki na dysku zostają nietknięte." disabled={scanning} onClick={() => setForgetId(d.id)}>Zapomnij</button>}
            </div>
            {forgetId === d.id && <p className="muted" style={{ fontSize: 12.5, margin: '8px 0 0' }}>Usunie tylko wpisy tego dysku z księgi. Żaden plik na dysku nie zostanie ruszony.</p>}
          </div>
        ))}
        {newOnes.map((c) => (
          <div key={c.id} className="sec" style={{ margin: 0, borderStyle: 'dashed' }}>
            <h3 style={{ marginBottom: 4 }}><span>{c.label || c.root}</span><span className="chip sm ok" style={{ marginLeft: 'auto' }}>podłączony {c.root}</span></h3>
            <div className="muted" style={{ fontSize: 13, marginBottom: 8 }}>{c.total ? fmtSize(c.total) : ''} · jeszcze nie ma go w księdze</div>
            <button className="hook" title="Czyta ten dysk i dodaje go do księgi. Nie zmienia żadnego pliku." disabled={scanning} onClick={() => start([c.root])}>Dodaj do księgi i skanuj</button>
          </div>
        ))}
      </div>
      <div className="sec">
        <h3 style={{ marginTop: 0 }}>Inny folder albo dysk sieciowy</h3>
        <p className="muted" style={{ margin: '0 0 8px' }}>Wskaż dowolny folder widoczny w Windows (też pCloud, OneDrive, Dropbox, Dysk Google). Pliki „tylko w chmurze” są zapisane w księdze, ale nie są pobierane.</p>
        <label style={{ display: 'flex', gap: 8, alignItems: 'center', marginBottom: 8 }}><input type="checkbox" checked={similar} onChange={(e) => setSimilar(e.target.checked)} /> Licz też odciski podobieństwa zdjęć (wolniej, podpowiada podobne zdjęcia na innych dyskach)</label>
        <button title="Czyta wskazany folder i dodaje go do księgi. Nie zmienia żadnego pliku." disabled={scanning} onClick={addFolder}>Wskaż folder i skanuj</button>
      </div>
      {bar}
      {err && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>{err}</div></div>}
      {run && !scanning && (
        <div className="sec" role="status">
          <b>Skan zakończony w {secs(run.totalSecs)}.</b>
          <ul style={{ margin: '8px 0 0', paddingLeft: 20 }}>
            {run.disks.map((o) => (
              <li key={o.disk}><b>{o.diskName}</b>: {o.status === 'done' ? 'cały skan' : o.status === 'partial' ? 'skan z pominięciami' : o.status === 'offline' ? 'dysk odłączył się, zapisano to, co zdążono' : 'przerwany'}; {fmt(o.files)} plików (nowe {fmt(o.added)}, zmienione {fmt(o.changed)}, bez zmian {fmt(o.unchanged)}); spis {secs(o.listSecs)}, czytanie {secs(o.readSecs)}, przeczytano {fmtSize(o.readBytes)}, pominięto {fmtSize(o.skippedBytes)}{o.cloud ? `; tylko w chmurze ${fmt(o.cloud)}` : ''}{o.removed ? `; zniknęło z dysku ${fmt(o.removed)}` : ''}{o.readErrors ? `; nie udało się odczytać ${fmt(o.readErrors)}` : ''}{o.unstable ? `; zmieniane w trakcie skanu ${fmt(o.unstable)}` : ''}{o.message ? `. ${o.message}` : ''}</li>
            ))}
          </ul>
          <p className="muted" style={{ margin: '8px 0 0', fontSize: 13 }}>Pełny SHA-256 policzono dla {fmt(run.confirmed)} plików, które miały kandydata na kopię ({fmtSize(run.confirmBytes)}, {secs(run.confirmSecs)}). Reszta zdjęć nie wymagała czytania w całości.</p>
        </div>
      )}
    </>
  )
  else if (step === 3) body = (
    <>
      <div className="head"><div><h1 className="h1">Szukaj w księdze</h1><p className="sub">Szuka po nazwie pliku i nazwach folderów na wszystkich dyskach z księgi, także odłączonych. Data to data pliku. Tylko odczyt: niczego nie przenosi ani nie usuwa.</p></div></div>
      <form className="sec" onSubmit={(e) => { e.preventDefault(); search() }} style={{ display: 'grid', gap: 10, gridTemplateColumns: 'repeat(auto-fill,minmax(200px,1fr))', alignItems: 'end' }}>
        <label>Szukaj<input type="search" value={q.text} placeholder="np. Gdańsk 2019" onChange={(e) => setQ({ ...q, text: e.target.value })} /></label>
        <label>Dysk<select value={q.disk} onChange={(e) => setQ({ ...q, disk: e.target.value })}><option value="">Wszystkie dyski</option>{disks.map((d) => <option key={d.id} value={d.id}>{d.name}{d.online ? '' : ' (odłączony)'}</option>)}</select></label>
        <label>Rodzaj<select value={q.kind} onChange={(e) => setQ({ ...q, kind: Number(e.target.value) as 0 | 1 | 2 })}><option value={0}>Zdjęcia i filmy</option><option value={1}>Tylko zdjęcia</option><option value={2}>Tylko filmy</option></select></label>
        <label>Data pliku od<input type="date" value={q.from} onChange={(e) => setQ({ ...q, from: e.target.value })} /></label>
        <label>Data pliku do<input type="date" value={q.to} onChange={(e) => setQ({ ...q, to: e.target.value })} /></label>
        <button className="hook" type="submit">Szukaj</button>
      </form>
      {err && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>{err}</div></div>}
      {found && (
        <div className="sec" role="region" aria-label="Wyniki wyszukiwania" aria-live="polite">
          {found.length === 0 ? <b>Nic nie znaleziono. Sprawdź pisownię albo zmień filtry.</b> : (
            <>
              <b>{fmt(found.length)}{foundMore ? '+' : ''} {found.length === 1 ? 'wynik' : 'wyników'}</b>
              <ul style={{ listStyle: 'none', margin: '8px 0 0', padding: 0 }}>
                {found.map((f) => (
                  <li key={`${f.disk}|${f.rel}`} style={{ padding: '4px 0', borderTop: '1px solid var(--line)' }}>
                    <span className="mono"><bdi>{f.rel}</bdi></span>
                    <div className="muted" style={{ fontSize: 12.5 }}>{f.diskName}{disks.find((d) => d.id === f.disk)?.online ? '' : ' (odłączony)'} · {fmtSize(f.size)} · {day(f.mtime)}</div>
                  </li>
                ))}
              </ul>
              {foundMore && <button style={{ marginTop: 8 }} onClick={() => search(found.length)}>Pokaż więcej</button>}
            </>
          )}
        </div>
      )}
    </>
  )
  else body = (
    <>
      <div className="head"><div><h1 className="h1">Mapa kopii</h1><p className="sub">Kopia to plik o identycznej zawartości (ten sam pełny SHA-256), na dowolnym dysku z księgi. Podobne zdjęcia nie są liczone jako kopie.</p></div></div>
      {map && map.files === 0 && <div className="sec"><b>Księga jest pusta.</b> Najpierw zeskanuj dysk w kroku „Dyski”.</div>}
      {map && map.files > 0 && (
        <>
          <div className="grid" style={{ display: 'grid', gap: 12, gridTemplateColumns: 'repeat(auto-fill,minmax(240px,1fr))' }}>
            <div className="sec" style={{ margin: 0, borderColor: 'var(--err)' }}><b style={{ fontSize: 26 }}>{fmt(map.single.groups)}</b><div><b>zdjęć w jednym egzemplarzu</b></div><div className="muted" style={{ fontSize: 13 }}>{fmtSize(map.single.bytes)}. Gdy ten dysk padnie, tych zdjęć nie ma gdzie odzyskać.</div></div>
            <div className="sec" style={{ margin: 0, borderColor: 'var(--warn)' }}><b style={{ fontSize: 26 }}>{fmt(map.oneDisk.groups)}</b><div><b>zdjęć z kopiami tylko na jednym dysku</b></div><div className="muted" style={{ fontSize: 13 }}>{fmt(map.oneDisk.files)} plików, {fmtSize(map.oneDisk.bytes)} bez nadmiaru. To nie jest kopia zapasowa.</div></div>
            <div className="sec" style={{ margin: 0, borderColor: 'var(--ok)' }}><b style={{ fontSize: 26 }}>{fmt(map.multi.groups)}</b><div><b>zdjęć z kopiami na co najmniej 2 dyskach</b></div><div className="muted" style={{ fontSize: 13 }}>{fmtSize(map.multi.bytes)} bezpieczne przed awarią jednego dysku.</div></div>
          </div>
          <div className="sec">
            <h3>Na ilu dyskach są zdjęcia</h3>
            {['1 dysk', '2 dyski', '3 dyski', '4 lub więcej'].map((l, i) => {
              const tot = Math.max(1, map.byDisks.reduce((a, b) => a + b, 0))
              return <div key={l} style={{ display: 'flex', gap: 10, alignItems: 'center', margin: '4px 0' }}><span style={{ width: 110 }}>{l}</span><div style={{ flex: 1, background: 'var(--line)', borderRadius: 6, height: 12 }}><div style={{ width: `${(map.byDisks[i] / tot) * 100}%`, height: 12, borderRadius: 6, background: i === 0 ? 'var(--err)' : 'var(--ok)' }} /></div><span style={{ width: 90, textAlign: 'right' }}>{fmt(map.byDisks[i])}</span></div>
            })}
          </div>
          {(map.unresolved > 0 || map.unchecked > 0) && (
            <div className="verdict warn" role="status"><span style={{ fontSize: 22 }}>!</span><div>
              {map.unresolved > 0 && <div>{fmt(map.unresolved)} plików ma ten sam odcisk co inne, ale brakuje pełnego SHA-256 (potrzebny podłączony dysk). Nie liczą się ani jako kopie, ani jako jedyne egzemplarze: podłącz dysk i przeskanuj go.</div>}
              {map.unchecked > 0 && <div>{fmt(map.unchecked)} plików bez odcisku{map.uncheckedCloud ? ` (w tym ${fmt(map.uncheckedCloud)} tylko w chmurze, nie pobieram ich)` : ''}: nie wiadomo, czy mają kopie.</div>}
            </div></div>
          )}
          {disks.some((d) => !d.online) && <p className="muted" style={{ fontSize: 13 }}>Dyski odłączone ({disks.filter((d) => !d.online).map((d) => d.name).join(', ')}) są w mapie takie, jakie zapamiętała księga. Zanim cokolwiek usuniesz, FIBO i tak sprawdza kopie na żywo.</p>}
          <div className="sec">
            <h3>Zdjęcia w jednym egzemplarzu</h3>
            <label style={{ display: 'flex', gap: 8, alignItems: 'center', margin: '0 0 8px' }}>Dysk:
              <select aria-label="Filtr dysku" value={filterDisk} onChange={(e) => { setFilterDisk(e.target.value); setOpen(null) }}>
                <option value="">Wszystkie</option>
                {disks.map((d) => <option key={d.id} value={d.id}>{d.name} ({fmt(d.uniqueFiles)})</option>)}
              </select></label>
            {singles.length === 0 && <p className="muted">Brak takich zdjęć.</p>}
            <table><thead><tr><th>Plik</th><th style={{ width: 150 }}>Dysk</th><th className="n">Rozmiar</th><th style={{ width: 130 }}></th></tr></thead>
              <tbody>
                {singles.map((s) => {
                  const k = `${s.disk}|${s.rel}`
                  return (
                    <tr key={k}><td><bdi className="mono">{s.rel}</bdi>{s.similar > 0 && <div className="muted" style={{ fontSize: 12 }}>Podobnych na innych dyskach: {s.similar} (nie liczone jako kopia)</div>}
                      {open === k && <div className="muted" style={{ fontSize: 12.5 }}>{copies.length <= 1 ? 'Brak innych kopii w księdze.' : copies.map((c) => <div key={`${c.disk}|${c.rel}`}>{c.diskName}: <span className="mono">{c.rel}</span>{c.confirmed ? '' : ' (czeka na potwierdzenie)'}</div>)}</div>}</td>
                      <td>{s.diskName}</td><td className="n">{fmtSize(s.size)}</td><td><button className="text" onClick={() => showCopies(s)}>{open === k ? 'Ukryj' : 'Gdzie są kopie?'}</button></td></tr>
                  )
                })}
              </tbody></table>
            {more && singles.length > 0 && <button style={{ marginTop: 8 }} onClick={() => loadSingles(filterDisk, singles.length)}>Pokaż więcej</button>}
          </div>
        </>
      )}
      {err && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>{err}</div></div>}
    </>
  )

  const reportPanel = repOpen && (
    <div className="sec">
      <b>Raport tekstowy</b> <span className="muted">(do wklejenia w czacie)</span>
      <textarea className="mono" readOnly aria-label="Treść raportu" value={rep} style={{ width: '100%', minHeight: 180, maxHeight: 360, fontSize: 12.5, marginTop: 8 }} onFocus={(e) => e.currentTarget.select()} />
      <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', marginTop: 8 }}>
        <button className="hook" onClick={async () => say((await copyText(rep)) ? 'Raport skopiowany do schowka. Wklej go w czacie.' : 'Nie udało się skopiować: zaznacz tekst i skopiuj ręcznie.', 'ok')}>Kopiuj do schowka</button>
        <button onClick={async () => { try { setRepSaved(await diskopsReportSave(rep)); say('Raport zapisany.', 'ok') } catch (e) { say(`${e}`, 'err') } }}>Zapisz do pliku</button>
        <button onClick={() => setRepOpen(false)}>Zamknij</button>
      </div>
      {repSaved && <p className="muted" style={{ fontSize: 12.5, margin: '8px 0 0' }}>Zapisano: <span className="mono">{repSaved}</span></p>}
    </div>
  )

  return (
    <div className="dc" style={{ paddingBottom: 90 }}>
      {body}
      {reportPanel}
      <div className="dock glass"><div className="row">
        {step !== 1 && <button onClick={() => setStep(1)}>← Wstecz: dyski</button>}
        <span className="muted" style={{ fontSize: 13 }}>{map ? `${fmt(map.disks)} dysków w księdze · ${fmt(map.files)} plików` : ''}</span>
        <span style={{ flex: 1 }} />
        {step !== 3 && <button disabled={!map || map.files === 0} onClick={() => setStep(3)}>Szukaj</button>}
        <button onClick={showReport}>Raport tekstowy</button>
        {step === 1 && <button className="hook" disabled={!map || map.files === 0} onClick={() => setStep(2)}>Dalej: mapa kopii</button>}
      </div></div>
    </div>
  )
}
