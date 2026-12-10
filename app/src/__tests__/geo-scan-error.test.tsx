// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { scanEndMessage, scanFailureReport } from '../geoReport'

const handlers: Record<string, (e: { payload: unknown }) => void> = {}
vi.mock('@tauri-apps/api/event', () => ({ listen: async (n: string, f: (e: { payload: unknown }) => void) => { handlers[n] = f; return () => {} } }))
vi.mock('@tauri-apps/api/core', () => ({
  invoke: async (cmd: string) => (cmd === 'geo_state' ? { scanning: false, paused: false, progress: { phase: '', done: 0, total: 0, current: '' }, hasResult: false } : null),
}))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: async () => 'E:\\AAA ZDJĘCIA Z KOMÓRKI ROCZNIKAMI' }))

afterEach(() => { cleanup() })

describe('Skan przerwany: prawdziwa przyczyna', () => {
  it('rozróżnia przerwanie przez użytkownika od błędu', () => {
    expect(scanEndMessage('przerwano')).toContain('przez Ciebie')
    const m = scanEndMessage('Błąd przy czytaniu pliku E:\\x\\Zdjęcie.jpg: boom')
    expect(m).toContain('błąd')
    expect(m).toContain('boom')
    expect(scanFailureReport(['E:\\A'], 'boom')).toContain('Przyczyna: boom')
  })

  it('pokazuje błąd ze skanu i raport z przyczyną', async () => {
    const { PhotoGroups } = await import('../PhotoGroups')
    render(<PhotoGroups say={() => {}} />)
    fireEvent.click(await screen.findByText('Dodaj dysk lub folder'))
    await screen.findByText('E:\\AAA ZDJĘCIA Z KOMÓRKI ROCZNIKAMI')
    await act(async () => { handlers['geo-done']({ payload: 'Błąd przy czytaniu pliku E:\\Zdjęcie.jpg: byte index 15 is not a char boundary' }) })
    expect((await screen.findByRole('alert')).textContent).toContain('is not a char boundary')
    expect((screen.getByLabelText('Raport o błędzie') as HTMLTextAreaElement).value).toContain('is not a char boundary')
    await act(async () => { handlers['geo-done']({ payload: 'przerwano' }) })
    expect((await screen.findByRole('alert')).textContent).toContain('przez Ciebie')
  })
})
