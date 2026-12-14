import { useEffect, useRef, useState } from 'react'
import { Pause, RefreshCw } from './FiboIcons'

export type PanelProps = {
  title: string
  /** Postęp w plikach i bajtach; 0 = nieznane. */
  done?: number
  total?: number
  bytesDone?: number
  bytesTotal?: number
  current?: string
  paused?: boolean
  /** Brak znanego końca (np. wyliczanie listy plików, analiza). */
  indeterminate?: boolean
  note?: string
  onPause?: () => void
  onResume?: () => void
  onCancel?: () => void
  cancelLabel?: string
}

const nf = new Intl.NumberFormat('pl-PL')
export const fmtN = (n: number) => nf.format(Math.round(n))
export function fmtBytes(n: number) {
  if (n >= 1e12) return `${(n / 1e12).toFixed(2)} TB`
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)} GB`
  if (n >= 1e6) return `${Math.round(n / 1e6)} MB`
  return `${Math.round(n / 1e3)} KB`
}
export function fmtDur(s: number) {
  s = Math.max(0, Math.round(s))
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), r = s % 60
  return h ? `${h} godz. ${m} min` : m ? `${m} min ${r} s` : `${r} s`
}

type Sample = { t: number; files: number; bytes: number }
const WINDOW_MS = 30000

/** Prędkość z okna ostatnich ~30 s oraz czas do końca. Czyste funkcje, żeby dało się je testować. */
export function rates(samples: Sample[], now: number) {
  const s = samples.filter((x) => now - x.t <= WINDOW_MS)
  if (s.length < 2) return { bps: 0, fps: 0 }
  const a = s[0], b = s[s.length - 1]
  const dt = (b.t - a.t) / 1000
  if (dt <= 0) return { bps: 0, fps: 0 }
  return { bps: Math.max(0, (b.bytes - a.bytes) / dt), fps: Math.max(0, (b.files - a.files) / dt) }
}

export function ProgressPanel(p: PanelProps) {
  const files = p.done ?? 0
  const bytes = p.bytesDone ?? 0
  const [now, setNow] = useState(() => Date.now())
  const start = useRef(Date.now())
  const samples = useRef<Sample[]>([])
  const lastMove = useRef(Date.now())
  const hist = useRef<number[]>([])
  const prev = useRef({ files, bytes })

  useEffect(() => { const t = setInterval(() => setNow(Date.now()), 1000); return () => clearInterval(t) }, [])
  useEffect(() => {
    const t = Date.now()
    if (files !== prev.current.files || bytes !== prev.current.bytes) lastMove.current = t
    prev.current = { files, bytes }
    samples.current.push({ t, files, bytes })
    samples.current = samples.current.filter((x) => t - x.t <= WINDOW_MS * 2)
  }, [files, bytes])
  useEffect(() => {
    if (p.paused) return
    const r = rates(samples.current, now)
    hist.current.push(r.bps || r.fps)
    if (hist.current.length > 60) hist.current.shift()
  }, [now, p.paused])

  const known = !p.indeterminate && ((p.bytesTotal ?? 0) > 0 || (p.total ?? 0) > 0)
  const pct = !known ? 0 : (p.bytesTotal ?? 0) > 0 ? Math.min(99, Math.floor((bytes / (p.bytesTotal as number)) * 100)) : Math.min(99, Math.floor((files / (p.total as number)) * 100))
  const r = rates(samples.current, now)
  let eta = ''
  if (known && !p.paused) {
    const left = (p.bytesTotal ?? 0) > 0 && r.bps > 0 ? ((p.bytesTotal as number) - bytes) / r.bps : (p.total ?? 0) > 0 && r.fps > 0 ? ((p.total as number) - files) / r.fps : 0
    if (left > 0 && Number.isFinite(left)) eta = fmtDur(left)
  }
  const quiet = (now - lastMove.current) / 1000
  const max = Math.max(1, ...hist.current)
  const pts = hist.current.map((v, i, a) => `${(i / Math.max(1, a.length - 1)) * 100},${24 - (v / max) * 22}`).join(' ')
  return (
    <div className="sec" role="status" style={{ borderColor: 'var(--accent)' }}>
      <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
        <span className={p.paused ? 'chip sm warn' : 'chip sm ok'} aria-label={p.paused ? 'Wstrzymano' : 'Program pracuje'}><span className={p.paused ? '' : 'pd-pulse'} style={{ display: 'inline-block', width: 8, height: 8, borderRadius: 99, background: 'currentColor', marginRight: 6 }} />{p.paused ? 'wstrzymano' : 'pracuje'}</span>
        <b>{p.title}</b>
        <span className="muted" style={{ marginLeft: 'auto', fontSize: 13 }}>upłynęło {fmtDur((now - start.current) / 1000)}{eta ? ` · zostało ok. ${eta}` : ''}</span>
      </div>
      <div className="comet-track" style={{ height: 8, margin: '8px 0' }}><div className={`comet${p.paused ? ' pd-halted' : ''}${!known ? ' pd-indet' : ''}`} style={{ width: known ? `${pct}%` : '100%' }} /></div>
      <div className="muted" style={{ fontSize: 13, display: 'flex', gap: 14, flexWrap: 'wrap' }}>
        {known && <span>{pct}%</span>}
        {(files > 0 || (p.total ?? 0) > 0) && <span>{fmtN(files)}{(p.total ?? 0) > 0 ? ` z ${fmtN(p.total as number)}` : ''} plików</span>}
        {((p.bytesTotal ?? 0) > 0 || bytes > 0) && <span>{fmtBytes(bytes)}{(p.bytesTotal ?? 0) > 0 ? ` z ${fmtBytes(p.bytesTotal as number)}` : ''}</span>}
        {!p.paused && r.bps > 0 && <span>{fmtBytes(r.bps)}/s</span>}
        {!p.paused && r.bps === 0 && r.fps > 0 && <span>{fmtN(r.fps)} plików/s</span>}
        {hist.current.length > 3 && <svg width="100" height="24" aria-hidden="true" style={{ verticalAlign: 'middle' }}><polyline points={pts} fill="none" stroke="var(--accent)" strokeWidth="1.5" transform="scale(1,1)" vectorEffect="non-scaling-stroke" style={{ transform: 'none' }} /></svg>}
      </div>
      {p.current && <p className="muted mono scan-path" style={{ fontSize: 12, margin: '6px 0 0' }}><bdi>{p.current}</bdi></p>}
      {!p.paused && quiet > 20 && <p className="muted" style={{ fontSize: 13, margin: '6px 0 0' }} role="note">Od {fmtDur(quiet)} licznik się nie zmienił. To normalne przy dużym pliku, wolnym dysku sieciowym albo dysku, który się wybudza. Program nie jest zawieszony, dopóki widać „pracuje” i rośnie czas „upłynęło”.</p>}
      {(p.onPause || p.onCancel) && (
        <div style={{ display: 'flex', gap: 10, marginTop: 8 }}>
          {p.onPause && (p.paused ? <button onClick={p.onResume}><RefreshCw size={15} /> Wznów</button> : <button onClick={p.onPause}><Pause size={15} /> Wstrzymaj</button>)}
          {p.onCancel && <button className="danger" onClick={p.onCancel}>{p.cancelLabel ?? 'Przerwij'}</button>}
        </div>
      )}
      {p.note && <p className="muted" style={{ fontSize: 13, margin: '8px 0 0' }}>{p.note}</p>}
    </div>
  )
}
