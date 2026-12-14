import { useEffect, useMemo, useRef, useState } from 'react'
import { listen } from '@tauri-apps/api/event'
import { Pause, RefreshCw } from './FiboIcons'
import {
  geoControl, geoMerge, geoRegroup, geoResult, geoScan, geoSetExcluded, geoSplit, geoState, pickFolder,
  type GeoGroup, type GeoParams, type GeoProgress, type GeoResult,
} from './api'
import { geoReportText, scanEndMessage, scanFailureReport, subtree } from './geoReport'

/**
 * Katalogowanie zdjęć po miejscu i dacie (etapy 1 i 2: tylko odczyt, żadne pliki nie są przenoszone ani zmieniane).
 * Kroki: 1 Skąd, 2 Katalogi (Skanuj albo Wyklucz, żeby nie psuć dobrych katalogów), 3 Propozycje (mapa offline, łączenie, dzielenie, cel).
 * Wszystko lokalne, bez internetu: nazwy miejsc ze słownika wbudowanego w program.
 */
type Step = 1 | 2 | 3
const DEFAULTS: GeoParams = { gapHours: 20, radiusKm: 40, minPhotos: 15, homeKm: 15, home: null }
const fmt = (n: number) => Math.round(n).toLocaleString('pl-PL')
const leafOf = (p: string) => p.split(/[\\/]/).filter(Boolean).pop() ?? p
const KIND = { good: 'Dobry', bulk: 'Zbiorczy', unknown: 'Niejasny' } as const
const dayOf = (sec: number) => new Date(sec * 1000).toISOString().slice(0, 10)

/** Mapa bez internetu: punkty grup na prostokątnym rzucie z siatką, wybrana grupa wyróżniona. */
function OfflineMap({ groups, sel }: { groups: GeoGroup[]; sel: number }) {
  const pts = groups.filter((g) => g.lat != null && g.lon != null)
  const lats = pts.map((g) => g.lat as number), lons = pts.map((g) => g.lon as number)
  const pad = (a: number, b: number, m: number) => { const s = Math.max(b - a, m); const c = (a + b) / 2; return [c - s * 0.7, c + s * 0.7] as const }
  const [la0, la1] = pad(Math.min(...lats, 90), Math.max(...lats, -90), 2)
  const [lo0, lo1] = pad(Math.min(...lons, 180), Math.max(...lons, -180), 4)
  const x = (lo: number) => 10 + (lo - lo0) / (lo1 - lo0) * 580, y = (la: number) => 10 + (la1 - la) / (la1 - la0) * 180
  return (
    <svg viewBox="0 0 600 200" width="100%" role="img" aria-label="Mapa grup bez internetu" style={{ background: 'color-mix(in srgb,var(--accent) 8%,var(--surface))', borderRadius: 10 }}>
      {[0.25, 0.5, 0.75].map((f) => <g key={f}><line x1={10 + 580 * f} x2={10 + 580 * f} y1="10" y2="190" stroke="currentColor" opacity=".12" /><line y1={10 + 180 * f} y2={10 + 180 * f} x1="10" x2="590" stroke="currentColor" opacity=".12" /></g>)}
      {pts.map((g) => <circle key={g.id} cx={x(g.lon as number)} cy={y(g.lat as number)} r={g.id === sel ? 8 : 5} fill={g.id === sel ? 'var(--warn, #e6b450)' : 'var(--accent)'} opacity={g.id === sel ? 1 : 0.7}><title>{g.name}</title></circle>)}
    </svg>
  )
}

export function PhotoGroups({ say, onBusy }: { say: (m: string, kind?: 'ok' | 'err') => void; onBusy?: (b: boolean) => void }) {
  const [step, setStep] = useState<Step>(1)
  const [roots, setRoots] = useState<string[]>([])
  const [prog, setProg] = useState<GeoProgress | null>(null)
  const [scanning, setScanning] = useState(false)
  const [paused, setPaused] = useState(false)
  const [res, setRes] = useState<GeoResult | null>(null)
  const [params, setParams] = useState<GeoParams>(DEFAULTS)
  const [sel, setSel] = useState<number | null>(null)
  const [marked, setMarked] = useState<Set<number>>(new Set())
  const [filter, setFilter] = useState('')
  const [dest, setDest] = useState<Map<number, string | null>>(new Map())
  const [names, setNames] = useState<Map<number, string>>(new Map())
  const [err, setErr] = useState('')
  const alive = useRef(true)

  const apply = (r: GeoResult) => { setRes(r); setParams(r.params); setSel((s) => (s != null && r.groups.some((g) => g.id === s) ? s : r.groups[0]?.id ?? null)); setMarked(new Set()) }
  useEffect(() => { onBusy?.(scanning) }, [scanning, onBusy])
  useEffect(() => {
    alive.current = true
    // Po powrocie do zakładki (albo przeładowaniu okna) pytamy program, co się dzieje.
    geoState().then(async (s) => {
      if (!alive.current || !s) return
      setScanning(s.scanning); setPaused(s.paused); setProg(s.progress)
      if (s.hasResult) { const r = await geoResult(); if (r && alive.current) { apply(r); setStep((x) => (x === 1 ? 2 : x)) } }
    }).catch(() => {})
    const subs = [
      listen<GeoProgress>('geo-progress', (e) => setProg(e.payload)),
      listen<string | null>('geo-done', async (e) => {
        setScanning(false); setPaused(false)
        if (e.payload) { setErr(scanEndMessage(e.payload)); return }
        const r = await geoResult()
        if (r) { apply(r); setStep(2); setErr('') }
      }),
    ]
    return () => { alive.current = false; subs.forEach((p) => p.then((f) => f())) }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const addRoot = async () => { const d = await pickFolder('Wybierz dysk lub folder ze zdjęciami'); if (d) setRoots((r) => (r.includes(d) ? r : [...r, d])) }
  const start = async () => { setErr(''); try { setScanning(true); setPaused(false); setProg({ phase: 'list', done: 0, total: 0, current: '' }); await geoScan(roots, params) } catch (e) { setScanning(false); setErr(scanEndMessage(String(e))) } }
  const run = async (f: () => Promise<GeoResult>) => { try { apply(await f()) } catch (e) { say(String(e), 'err') } }
  const excl = (paths: string[], excluded: boolean) => run(() => geoSetExcluded(paths, excluded))
  const regroup = (p: GeoParams) => { setParams(p); run(() => geoRegroup(p)) }

  const dirs = res?.dirs ?? []
  const shownDirs = useMemo(() => dirs.filter((d) => !filter || d.path.toLowerCase().includes(filter.toLowerCase())), [dirs, filter])
  const cur = res?.groups.find((g) => g.id === sel) ?? null
  const nScan = dirs.filter((d) => !d.excluded).length

  const pct = prog && prog.total ? Math.min(99, Math.round(prog.done / prog.total * 100)) : 0
  const bar = (
    <div className="sec" role="status" style={{ borderColor: 'var(--accent)' }}>
      <b>{prog?.phase === 'list' ? 'Przeglądam foldery' : prog?.phase === 'group' ? 'Grupuję' : `Czytam daty i GPS: ${fmt(prog?.done ?? 0)} z ${fmt(prog?.total ?? 0)} (${pct}%)`}</b>
      {prog?.phase === 'list' && <span className="muted"> · znaleziono {fmt(prog.done)} plików</span>}
      <div className="comet-track" style={{ height: 8, margin: '8px 0' }}><div className={`comet${paused ? ' pd-halted' : ''}`} style={{ width: `${pct}%` }} /></div>
      {prog?.current && <p className="muted mono scan-path" style={{ fontSize: 12, margin: '0 0 8px' }}><bdi>{prog.current}</bdi></p>}
      <div style={{ display: 'flex', gap: 10 }}>
        <button onClick={() => { geoControl(paused ? 'resume' : 'pause'); setPaused(!paused) }}>{paused ? <><RefreshCw size={15} /> Wznów</> : <><Pause size={15} /> Wstrzymaj</>}</button>
        <button className="danger" onClick={() => geoControl('cancel')}>Przerwij</button>
      </div>
      <p className="muted" style={{ fontSize: 13, margin: '8px 0 0' }}>Tryb tylko do odczytu: czytam nagłówki plików, niczego nie zmieniam i nic nie wysyłam do internetu.</p>
    </div>
  )

  let body: React.ReactNode
  if (step === 1) body = (
    <>
      <div className="head"><div><h1 className="h1">Katalogowanie zdjęć</h1><p className="sub">Program przejrzy zdjęcia i filmy, pogrupuje je według miejsca i daty (np. 200 zdjęć z trzech dni w Londynie) i zaproponuje katalogi. Na tym etapie niczego nie przenosi.</p></div></div>
      <div className="sec">
        <h3 style={{ marginTop: 0 }}>Skąd wziąć zdjęcia?</h3>
        <p className="muted">Wskaż cały dysk albo kilka folderów (też dysk sieciowy lub pCloud). Pliki „tylko w chmurze” są pomijane, żeby nie pobierać ich po cichu.</p>
        {roots.map((r) => <div key={r} className="mono" style={{ display: 'flex', gap: 10, alignItems: 'center', padding: '4px 0' }}><span style={{ flex: 1 }}><bdi>{r}</bdi></span><button onClick={() => setRoots((x) => x.filter((y) => y !== r))} aria-label={`Usuń ${r}`}>Usuń</button></div>)}
        <div style={{ display: 'flex', gap: 10, marginTop: 8 }}>
          <button title="Dodaje dysk lub folder do listy do przejrzenia. Niczego nie czyta ani nie zmienia." onClick={addRoot} disabled={scanning}>Dodaj dysk lub folder</button>
          <button className="primary" title="Czyta zdjęcia (data, miejsce) z listy powyżej i ocenia katalogi. Tylko odczyt, nic nie jest przenoszone ani zmieniane." style={{ width: 'auto' }} disabled={!roots.length || scanning} onClick={start}>Skanuj i oceń katalogi</button>
          {res && !scanning && <button onClick={() => setStep(2)}>Wróć do wyniku</button>}
        </div>
      </div>
      {scanning && bar}
      {err && <div className="verdict warn" role="alert"><span style={{ fontSize: 22 }}>!</span><div>{err}</div></div>}
      {err && !scanning && <details className="sec"><summary><b>Raport o błędzie</b> <span className="muted">(do wklejenia w czacie)</span></summary><textarea className="mono" readOnly aria-label="Raport o błędzie" value={scanFailureReport(roots, err)} style={{ width: '100%', minHeight: 90, fontSize: 12.5 }} onFocus={(e) => e.currentTarget.select()} /></details>}
    </>
  )
  else if (step === 2 && res) body = (
    <>
      <div className="head"><div><h1 className="h1">Które katalogi skanować?</h1><p className="sub">Dobrze opisane katalogi są domyślnie <b>wykluczone</b>: zostają nietknięte, a mogą być celem dla zdjęć z innych miejsc. Zbiorcze są do skanu. Wybór pamiętam na następny raz.</p></div>
        <button onClick={() => setStep(1)}>Wstecz</button></div>
      <div className="kpis">
        <div className="kpi"><small>PLIKÓW</small><b>{fmt(res.files)}</b><em>w tym filmów {fmt(res.videos)}{res.cloudOnly ? `, tylko w chmurze: ${fmt(res.cloudOnly)}` : ''}</em></div>
        <div className="kpi"><small>DO SKANU</small><b>{nScan}</b><em>katalogów</em></div>
        <div className="kpi"><small>WYKLUCZONE</small><b>{dirs.length - nScan}</b><em>zostają bez zmian</em></div>
      </div>
      <div className="sec">
        <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', alignItems: 'center' }}>
          <input aria-label="Szukaj katalogu" placeholder="Szukaj katalogu lub drzewa…" value={filter} onChange={(e) => setFilter(e.target.value)} style={{ flex: '1 1 260px' }} />
          <button disabled={!filter} onClick={() => excl(shownDirs.map((d) => d.path), true)}>Wyklucz pokazane ({shownDirs.length})</button>
          <button disabled={!filter} onClick={() => excl(shownDirs.map((d) => d.path), false)}>Skanuj pokazane</button>
        </div>
        <table style={{ width: '100%', marginTop: 10, fontSize: 14 }}>
          <thead><tr><th align="left">Katalog</th><th align="right" title="Liczba zdjęć w tym katalogu">Zdjęć w katalogu</th><th align="left" title="Czy katalog jest już dobrze podpisany, zbiorczy czy niejasny">Ocena katalogu</th><th align="left" title="Czy katalog bierze udział w propozycjach">Czy brać pod uwagę</th></tr></thead>
          <tbody>
            {shownDirs.slice(0, 300).map((d) => (
              <tr key={d.path}>
                <td title={d.path}><bdi className="mono">{d.path}</bdi><div className="muted" style={{ fontSize: 12 }}>{d.why}</div></td>
                <td align="right">{fmt(d.n)}</td>
                <td><span className={`chip sm ${d.kind === 'good' ? 'ok' : d.kind === 'bulk' ? 'warn' : ''}`}>{KIND[d.kind]}</span></td>
                <td>
                  <button className={d.excluded ? '' : 'primary'} title="Ten katalog weźmie udział w proponowaniu grup miejsce i data. Nic nie jest zmieniane na dysku." style={{ width: 'auto' }} aria-pressed={!d.excluded} onClick={() => excl([d.path], false)}>Skanuj</button>{' '}
                  <button aria-pressed={d.excluded} className={d.excluded ? 'hook' : ''} title="Ten katalog zostaje poza propozycjami i nie będzie ruszany." onClick={() => excl([d.path], true)}>Wyklucz</button>{' '}
                  <button title="Cała gałąź tego katalogu" onClick={() => excl(subtree(dirs, d.path), !d.excluded)}>{d.excluded ? 'Skanuj gałąź' : 'Wyklucz gałąź'}</button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        {shownDirs.length > 300 && <p className="muted">Pokazuję 300 z {shownDirs.length}. Zawęź listę wyszukiwaniem.</p>}
      </div>
      <div style={{ display: 'flex', gap: 10 }}><button className="primary" style={{ width: 'auto' }} onClick={() => setStep(3)}>Dalej: propozycje ({res.groups.length})</button></div>
    </>
  )
  else if (step === 3 && res) body = (
    <>
      <div className="head"><div><h1 className="h1">Propozycje katalogów ({res.groups.length})</h1><p className="sub">Tylko podgląd: żadne pliki nie zostały ruszone. Przenoszenie z kontrolą SHA-256 dojdzie w następnym etapie.</p></div>
        <button onClick={() => setStep(2)}>Wstecz: katalogi</button></div>
      <div className="sec">
        <b>Jak grupować</b>
        <div style={{ display: 'flex', gap: 18, flexWrap: 'wrap', marginTop: 6 }}>
          <label>Przerwa kończąca grupę: <b>{params.gapHours} h</b> <input type="range" min={4} max={72} value={params.gapHours} onChange={(e) => setParams({ ...params, gapHours: +e.target.value })} onMouseUp={() => regroup(params)} onKeyUp={() => regroup(params)} /></label>
          <label>Największy ruch w grupie: <b>{params.radiusKm} km</b> <input type="range" min={5} max={200} value={params.radiusKm} onChange={(e) => setParams({ ...params, radiusKm: +e.target.value })} onMouseUp={() => regroup(params)} onKeyUp={() => regroup(params)} /></label>
          <label>Najmniej zdjęć: <b>{params.minPhotos}</b> <input type="range" min={5} max={60} value={params.minPhotos} onChange={(e) => setParams({ ...params, minPhotos: +e.target.value })} onMouseUp={() => regroup(params)} onKeyUp={() => regroup(params)} /></label>
          <label><input type="checkbox" checked={params.homeKm > 0} onChange={(e) => regroup({ ...params, homeKm: e.target.checked ? 15 : 0 })} /> Pomijaj okolice domu{res.left.homePlace ? ` (${res.left.homePlace})` : ''}</label>
        </div>
      </div>
      <div className="grid-2" style={{ display: 'grid', gridTemplateColumns: 'minmax(0,1.1fr) minmax(0,1fr)', gap: 14 }}>
        <div>
          <div style={{ display: 'flex', gap: 10, marginBottom: 8, alignItems: 'center' }}>
            <span className="muted">Zaznaczone do połączenia: {marked.size}</span>
            <button title="Łączy zaznaczone propozycje w jedną grupę. Zmienia tylko propozycję w programie, nie pliki." disabled={marked.size < 2} onClick={() => run(() => geoMerge([...marked]))}>Połącz zaznaczone</button>
          </div>
          {res.groups.length === 0 && <div className="verdict warn"><span style={{ fontSize: 22 }}>…</span><div><b>Brak propozycji.</b><div className="muted">Zmniejsz minimum zdjęć, skróć przerwę albo oddaj więcej katalogów do skanu.</div></div></div>}
          {res.groups.map((g) => (
            <div key={g.id} className={`sec${g.id === sel ? ' on' : ''}`} role="button" tabIndex={0} onClick={() => setSel(g.id)} onKeyDown={(e) => { if (e.key === 'Enter') setSel(g.id) }} style={{ cursor: 'pointer', borderColor: g.id === sel ? 'var(--accent)' : undefined }}>
              <label onClick={(e) => e.stopPropagation()} style={{ float: 'right' }}><input type="checkbox" aria-label="Zaznacz do połączenia" checked={marked.has(g.id)} onChange={() => setMarked((m) => { const n = new Set(m); n.has(g.id) ? n.delete(g.id) : n.add(g.id); return n })} /></label>
              <b>{names.get(g.id) ?? g.name}</b>
              <div className="muted" style={{ fontSize: 13 }}>{fmt(g.n)} plików, {g.days} {g.days === 1 ? 'dzień' : 'dni'}{g.videos ? `, filmów ${g.videos}` : ''}</div>
              <div style={{ marginTop: 4, display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                <span className="chip sm">GPS {Math.round(g.gps * 100)}%</span>
                {g.gps === 0 && <span className="chip sm warn">tylko data</span>}
                {g.tzMixed && <span className="chip sm warn">kilka stref czasowych</span>}
                {g.dups > 0 && <span className="chip sm warn">prawdopodobne duplikaty: {g.dups}</span>}
                {g.weakDates > 0 && <span className="chip sm warn">data z nazwy pliku: {g.weakDates}</span>}
                {g.candidates.length > 0 ? <span className="chip sm ok">pasuje istniejący katalog</span> : <span className="chip sm">nowy katalog</span>}
                {dest.has(g.id) && <span className="chip sm on">wybrano: {dest.get(g.id) ? 'istniejący' : 'nowy'}</span>}
              </div>
            </div>
          ))}
        </div>
        <div>
          {cur && (
            <div className="sec" style={{ position: 'sticky', top: 8 }}>
              <input aria-label="Nazwa katalogu" style={{ width: '100%' }} value={names.get(cur.id) ?? cur.name} onChange={(e) => setNames((m) => new Map(m).set(cur.id, e.target.value))} />
              <p className="muted" style={{ margin: '6px 0' }}>{cur.place ?? 'bez miejsca'} · {cur.first} do {cur.last}</p>
              {cur.lat != null ? <OfflineMap groups={res.groups} sel={cur.id} /> : <div className="verdict warn"><span>!</span><div className="muted">Te pliki nie mają GPS, więc grupuję je tylko po dacie. Miejsce wpiszesz w nazwie.</div></div>}
              <b style={{ display: 'block', marginTop: 8 }}>Oś czasu</b><span className="muted" style={{ fontSize: 12 }}>kliknij słupek, żeby podzielić grupę przed nim</span>
              <div style={{ display: 'flex', alignItems: 'flex-end', gap: 2, height: 44, margin: '6px 0' }}>
                {cur.bars.map(([t, c], i) => <button key={i} title={`${dayOf(t)}: ${c}`} aria-label={`Podziel przed ${dayOf(t)}`} disabled={i === 0 || c === 0} onClick={() => run(() => geoSplit(cur.id, t))} style={{ flex: 1, padding: 0, minWidth: 0, height: `${Math.max(4, c / Math.max(...cur.bars.map((b) => b[1]), 1) * 100)}%`, background: 'var(--accent)', border: 0, borderRadius: '2px 2px 0 0' }} />)}
              </div>
              <b>Dokąd trafią zdjęcia?</b>
              {cur.candidates.map((c) => (
                <label key={c.path} style={{ display: 'block', margin: '6px 0' }}>
                  <input type="radio" name={`dest-${cur.id}`} checked={dest.get(cur.id) === c.path} onChange={() => setDest((m) => new Map(m).set(cur.id, c.path))} /> Do istniejącego: <b>{c.name}</b>
                  <div className="muted mono" style={{ fontSize: 12 }}><bdi>{c.path}</bdi></div>
                  <div className="muted" style={{ fontSize: 12 }}>{c.fit}; już tam jest {c.have} z {cur.n} (zostaną pominięte jako duplikaty)</div>
                </label>
              ))}
              <label style={{ display: 'block', margin: '6px 0' }}><input type="radio" name={`dest-${cur.id}`} checked={dest.has(cur.id) && dest.get(cur.id) === null} onChange={() => setDest((m) => new Map(m).set(cur.id, null))} /> Nowy katalog: <b>{names.get(cur.id) ?? cur.name}</b></label>
              <p className="muted" style={{ fontSize: 12 }}>Skąd: {cur.sources.map(leafOf).join(', ')}</p>
            </div>
          )}
        </div>
      </div>
      <div className="sec">
        <b>Poza grupami</b>
        <ul className="muted" style={{ margin: '6px 0 0', paddingLeft: 18 }}>
          <li>Zrzuty ekranu i obrazki z komunikatorów: {fmt(res.left.screenshots)} (osobna grupa do przejrzenia, nie tworzą wyjazdów)</li>
          <li>Bez wiarygodnej daty: {fmt(res.left.undated)}; daty odczytane z nazwy pliku: {fmt(res.left.fromName)}; błędna data (np. zegar aparatu): {fmt(res.left.badDate)}</li>
          <li>Okolice domu{res.left.homePlace ? ` (${res.left.homePlace})` : ''}: {fmt(res.left.home)}</li>
          <li>Za małe grupy (poniżej {params.minPhotos}): {fmt(res.left.small)}</li>
        </ul>
      </div>
      <details className="sec"><summary><b>Raport tekstowy</b> <span className="muted">(do wklejenia w czacie)</span></summary>
        <textarea className="mono" readOnly aria-label="Treść raportu" value={geoReportText(res, dest, err)} style={{ width: '100%', minHeight: 180, fontSize: 12.5 }} onFocus={(e) => e.currentTarget.select()} />
        <button style={{ marginTop: 6 }} onClick={async () => { try { await navigator.clipboard.writeText(geoReportText(res, dest, err)); say('Raport skopiowany do schowka.', 'ok') } catch { say('Nie udało się skopiować: zaznacz tekst i skopiuj ręcznie.', 'err') } }}>Kopiuj do schowka</button>
      </details>
    </>
  )
  else body = <div className="sec">Brak wyniku skanu.</div>

  return <div className="diskops" style={{ padding: '0 18px 24px', maxWidth: 1100, margin: '0 auto' }}>{body}</div>
}
