// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import type { GeoResult } from '../api'
import { geoReportText, subtree, under } from '../geoReport'

const invoked: { cmd: string; args?: unknown }[] = []
const mk = (excl: boolean): GeoResult => ({
  files: 120, videos: 3, cloudOnly: 0,
  params: { gapHours: 20, radiusKm: 40, minPhotos: 15, homeKm: 15, home: null },
  left: { screenshots: 4, undated: 2, fromName: 1, badDate: 0, home: 9, small: 5, homePlace: 'Gliwice', homeLat: 50.3, homeLon: 18.6 },
  dirs: [
    { path: 'Z:\\Foto\\Londyn, lipiec 2025', n: 30, kind: 'good', why: 'nazwa ma miejsce', excluded: excl, first: '2025-07-14', last: '2025-07-16', place: 'Londyn', lat: 51.5, lon: -0.12 },
    { path: 'D:\\Telefon\\Camera', n: 90, kind: 'bulk', why: 'nazwa nic nie mówi', excluded: false, first: '2024-01-01', last: '2025-07-20', place: null, lat: null, lon: null },
  ],
  groups: [{ id: 1, name: 'Londyn, 14 do 16 lipca 2025', place: 'Londyn', n: 40, videos: 1, dups: 2, days: 3, first: '2025-07-14', last: '2025-07-16', lat: 51.5, lon: -0.12, gps: 1, tzMixed: false, weakDates: 0,
    candidates: [{ path: 'Z:\\Foto\\Londyn, lipiec 2025', name: 'Londyn, lipiec 2025', score: 1, have: 30, fit: 'to samo miejsce (0 km) i zgodne daty' }], bars: [[1752480000, 10], [1752570000, 30]], sample: [], sources: ['D:\\Telefon\\Camera'] }],
})
let excluded = true
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }))
vi.mock('@tauri-apps/api/core', () => ({
  invoke: async (cmd: string, args?: unknown) => {
    invoked.push({ cmd, args })
    if (cmd === 'geo_state') return { scanning: false, paused: false, progress: { phase: '', done: 0, total: 0, current: '' }, hasResult: true }
    if (cmd === 'geo_result') return mk(excluded)
    if (cmd === 'geo_set_excluded') { excluded = (args as { excluded: boolean }).excluded; return mk(excluded) }
    return null
  },
}))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: async () => null }))

afterEach(() => { cleanup(); invoked.length = 0; excluded = true })

describe('Katalogi zdjęć', () => {
  it('pokazuje katalogi z domyślnym wyborem i zapamiętuje „Skanuj” dla dobrego katalogu', async () => {
    const { PhotoGroups } = await import('../PhotoGroups')
    render(<PhotoGroups say={() => {}} />)
    await screen.findByText('Które katalogi skanować?')
    expect(screen.getByText('Dobry')).toBeTruthy()
    expect(screen.getByText('Zbiorczy')).toBeTruthy()
    const scanBtns = screen.getAllByRole('button', { name: 'Skanuj' })
    fireEvent.click(scanBtns[0])
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'geo_set_excluded' && (i.args as { excluded: boolean }).excluded === false)).toBe(true))
    expect(invoked.find((i) => i.cmd === 'geo_set_excluded')!.args).toMatchObject({ paths: ['Z:\\Foto\\Londyn, lipiec 2025'] })
  })

  it('w propozycjach pokazuje istniejący katalog docelowy i nie wywołuje żadnej operacji na plikach', async () => {
    const { PhotoGroups } = await import('../PhotoGroups')
    render(<PhotoGroups say={() => {}} />)
    fireEvent.click(await screen.findByText(/Dalej: propozycje/))
    await screen.findByText('Propozycje katalogów (1)')
    expect(screen.getByText(/Do istniejącego:/)).toBeTruthy()
    expect(screen.getByText(/już tam jest 30 z 40/)).toBeTruthy()
    expect(invoked.every((i) => /^geo_(state|result|set_excluded|regroup)$/.test(i.cmd))).toBe(true)
  })
})

describe('geoReport', () => {
  it('rozpoznaje drzewo katalogów bez mylenia podobnych nazw', () => {
    expect(under('Z:\\Foto\\2025\\Londyn', 'z:\\foto')).toBe(true)
    expect(under('Z:\\Foto2\\x', 'Z:\\Foto')).toBe(false)
    expect(subtree(mk(true).dirs, 'Z:\\Foto')).toEqual(['Z:\\Foto\\Londyn, lipiec 2025'])
  })
  it('raport wymienia wykluczone katalogi, propozycje i to, co poza grupami', () => {
    const t = geoReportText(mk(true), new Map([[1, 'Z:\\Foto\\Londyn, lipiec 2025']]))
    expect(t).toContain('WYKLUCZONY Z:\\Foto\\Londyn, lipiec 2025')
    expect(t).toContain('do istniejącego: Z:\\Foto\\Londyn, lipiec 2025')
    expect(t).toContain('zrzuty ekranu 4')
    expect(t).toContain('żadne pliki nie zostały ruszone')
  })
})
