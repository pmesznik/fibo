// @vitest-environment jsdom
import { describe, expect, it, vi, afterEach } from 'vitest'
import { act, cleanup, render, screen, fireEvent } from '@testing-library/react'
import { ProgressPanel, rates, fmtDur } from '../ProgressPanel'

afterEach(() => { vi.useRealTimers(); cleanup() })

describe('rates i czas', () => {
  it('liczy prędkość z okna 30 s i ignoruje stare próbki', () => {
    const s = [{ t: 0, files: 0, bytes: 0 }, { t: 100000, files: 10, bytes: 1000 }, { t: 110000, files: 20, bytes: 3000 }]
    const r = rates(s, 110000)
    expect(r.bps).toBe(200)
    expect(r.fps).toBe(1)
    expect(rates([{ t: 1, files: 0, bytes: 0 }], 2).bps).toBe(0)
  })
  it('formatuje czas', () => { expect(fmtDur(5)).toBe('5 s'); expect(fmtDur(125)).toBe('2 min 5 s'); expect(fmtDur(3700)).toBe('1 godz. 1 min') })
})

describe('ProgressPanel', () => {
  it('pokazuje procent, pliki, GB, prędkość i czas do końca oraz „pracuje”', () => {
    vi.useFakeTimers()
    const { rerender } = render(<ProgressPanel title="Czytam" done={0} total={100} bytesDone={0} bytesTotal={1e9} />)
    for (let i = 1; i <= 5; i++) { act(() => { vi.advanceTimersByTime(1000) }); rerender(<ProgressPanel title="Czytam" done={i * 10} total={100} bytesDone={i * 1e7} bytesTotal={1e9} />) }
    expect(screen.getByLabelText('Program pracuje')).toBeTruthy()
    expect(screen.getByText('5%')).toBeTruthy()
    expect(screen.getByText(/50 z 100 plików/)).toBeTruthy()
    expect(screen.getByText(/zostało ok\./)).toBeTruthy()
    expect(screen.getByText(/MB\/s/)).toBeTruthy()
  })
  it('bez znanego końca pokazuje pasek nieokreślony i upływający czas', () => {
    vi.useFakeTimers()
    const { container } = render(<ProgressPanel title="Szukam plików" indeterminate />)
    expect(container.querySelector('.pd-indet')).toBeTruthy()
    act(() => { vi.advanceTimersByTime(3000) })
    expect(screen.getByText(/upłynęło 3 s/)).toBeTruthy()
  })
  it('po 20 s bez zmian tłumaczy, że to nie zawieszenie', () => {
    vi.useFakeTimers()
    render(<ProgressPanel title="Czytam" done={5} total={10} />)
    act(() => { vi.advanceTimersByTime(25000) })
    expect(screen.getByText(/nie jest zawieszony/)).toBeTruthy()
  })
  it('Wstrzymaj / Wznów / Przerwij wołają właściwe funkcje', () => {
    const pause = vi.fn(), resume = vi.fn(), cancel = vi.fn()
    const { rerender } = render(<ProgressPanel title="x" done={1} total={2} onPause={pause} onResume={resume} onCancel={cancel} />)
    fireEvent.click(screen.getByText('Wstrzymaj')); expect(pause).toHaveBeenCalled()
    rerender(<ProgressPanel title="x" done={1} total={2} paused onPause={pause} onResume={resume} onCancel={cancel} />)
    expect(screen.getByLabelText('Wstrzymano')).toBeTruthy()
    fireEvent.click(screen.getByText('Wznów')); expect(resume).toHaveBeenCalled()
    fireEvent.click(screen.getByText('Przerwij')); expect(cancel).toHaveBeenCalled()
  })
})
