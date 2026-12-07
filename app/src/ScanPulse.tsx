import { useEffect, useRef, useState } from 'react'
import type { ScanEvent } from './api'

const fmtN = (n: number) => n.toLocaleString('pl-PL')
const fmtT = (s: number) => {
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), x = s % 60
  return h ? `${h}:${String(m).padStart(2, '0')}:${String(x).padStart(2, '0')}` : `${m}:${String(x).padStart(2, '0')}`
}

/** Wskaźnik „żywości” skanu: animacja sterowana prawdziwymi zdarzeniami z programu, nie samym zegarem.
 *  Gdy zdarzenia przestają przychodzić, animacja zwalnia i pojawia się komunikat z czasem ostatniej aktywności. */
export function ScanPulse({ ev, running }: { ev: ScanEvent | null; running: boolean }) {
  const [now, setNow] = useState(() => Date.now())
  const start = useRef(Date.now())
  const last = useRef({ stamp: Date.now(), key: '' })
  const rate = useRef({ at: Date.now(), files: 0, perSec: 0 })

  // jedno zdarzenie = jeden znacznik czasu; liczy się tylko realna zmiana liczników lub ścieżki
  if (ev) {
    const key = `${ev.phase}|${ev.dirs}|${ev.files}|${ev.done}|${ev.current}`
    if (key !== last.current.key) {
      last.current = { stamp: Date.now(), key }
      const work = ev.phase === 'hash' ? ev.done : ev.files
      const dt = (Date.now() - rate.current.at) / 1000
      if (dt >= 1) {
        const inst = Math.max(0, (work - rate.current.files) / dt)
        rate.current = { at: Date.now(), files: work, perSec: rate.current.perSec ? rate.current.perSec * 0.6 + inst * 0.4 : inst }
      }
    }
  }

  useEffect(() => {
    if (!running) return
    const t = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(t)
  }, [running])

  if (!running) return null
  const idle = Math.max(0, Math.round((now - last.current.stamp) / 1000))
  const state = idle < 6 ? 'live' : idle < 30 ? 'slow' : 'wait'
  const hashing = ev?.phase === 'hash'
  const elapsed = Math.max(0, Math.round((now - start.current) / 1000))
  return (
    <div className={`pulse ${state}`} role="status" aria-live="off">
      <div className="pulse-vis" aria-hidden="true"><i /><i /><i /><i /><i /><i /><i /></div>
      <div className="pulse-txt">
        <b>{state === 'live' ? (hashing ? 'Czytam i porównuję pliki…' : 'Przeglądam katalogi…') : state === 'slow' ? 'Pracuję, dysk odpowiada wolniej…' : 'Czekam na dysk…'}</b>
        <span className="muted">
          {state === 'live' ? `Ostatnia aktywność przed chwilą` : `Ostatnia aktywność ${idle} s temu`}
          {state === 'wait' ? '. Duże pliki lub dysk sieciowy mogą długo odpowiadać. Jeśli to trwa wiele minut, możesz przerwać i spróbować ponownie.' : ''}
        </span>
      </div>
      <div className="pulse-kpi">
        <div><small>Czas</small><b>{fmtT(elapsed)}</b></div>
        <div><small>{hashing ? 'Sprawdzone' : 'Plików'}</small><b>{fmtN(hashing ? ev?.done ?? 0 : ev?.files ?? 0)}</b></div>
        <div><small>Tempo</small><b>{rate.current.perSec >= 1 ? `${fmtN(Math.round(rate.current.perSec))}/s` : '–'}</b></div>
      </div>
    </div>
  )
}
