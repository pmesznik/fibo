// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'

const invoked: { cmd: string; args?: unknown }[] = []
const stats = JSON.stringify({ listSecs: 2, readSecs: 10, readBytes: 5e9, skippedBytes: 15e9, added: 3, changed: 1, unchanged: 996 })
const disk = (o: object) => ({ id: 'ser:AAAA-1111', name: 'Zdjęcia 2019', label: 'F2019', fs: 'NTFS', total: 2e12, mount: 'E:\\', lastSeen: 1, lastScan: 1_700_000_000, complete: true, files: 1000, bytes: 4e11, checked: 1000, unchecked: 0, cloud: 0, uniqueFiles: 12, uniqueBytes: 3e9, unresolved: 0, stats, online: false, nowAt: null, ...o })
let disks = [disk({}), disk({ id: 'ser:BBBB-2222', name: 'Zewnętrzny', online: true, nowAt: 'G:\\', uniqueFiles: 0, uniqueBytes: 0, unresolved: 4, cloud: 2 })]
const map = { single: { groups: 12, files: 12, bytes: 3e9 }, oneDisk: { groups: 5, files: 11, bytes: 1e9 }, multi: { groups: 900, files: 1800, bytes: 3e11 }, byDisks: [17, 900, 0, 0], unresolved: 4, unchecked: 2, uncheckedCloud: 2, files: 2000, disks: 2 }

vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }))
vi.mock('@tauri-apps/api/core', () => ({
  invoke: async (cmd: string, args?: unknown) => {
    invoked.push({ cmd, args })
    if (cmd === 'book_state') return { scanning: false, paused: false, event: null, done: null, note: 'Księga dysków była uszkodzona. Przywrócono ostatnią kopię zapasową.' }
    if (cmd === 'book_disks') return disks
    if (cmd === 'book_connected') return [{ id: 'ser:CCCC-3333', root: 'H:\\', label: 'Nowy', total: 1e12, knownAs: null }]
    if (cmd === 'book_summary') return map
    if (cmd === 'book_singles') return [{ disk: 'ser:AAAA-1111', diskName: 'Zdjęcia 2019', rel: 'Rok/IMG_1.jpg', size: 4e6, mtime: 1, similar: 2 }]
    if (cmd === 'book_search') return [{ disk: 'ser:AAAA-1111', diskName: 'Zdjęcia 2019', rel: 'Rok/Gdańsk.jpg', size: 4e6, mtime: 1_500_000_000, photo: true, disks: 1 }]
    if (cmd === 'book_copies') return [{ disk: 'ser:AAAA-1111', diskName: 'Zdjęcia 2019', rel: 'Rok/IMG_1.jpg', size: 4e6, mtime: 1, confirmed: true }]
    if (cmd === 'book_report') return 'RAPORT FIBO / Księga dysków'
    return null
  },
}))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: async () => null }))

afterEach(() => { cleanup(); invoked.length = 0 })

describe('Księga dysków', () => {
  it('pokazuje dyski podłączone i odłączone, komunikat o naprawie księgi i skanuje tylko podłączony dysk', async () => {
    const { DiskBook } = await import('../DiskBook')
    render(<DiskBook say={() => {}} />)
    await screen.findByText('Zdjęcia 2019')
    expect(screen.getByText(/Przywrócono ostatnią kopię zapasową/)).toBeTruthy()
    expect(screen.getByText('odłączony')).toBeTruthy()
    expect(screen.getByText(/podłączony G:/)).toBeTruthy()
    expect(screen.getAllByText(/75% pracy zaoszczędzone/).length).toBe(2)
    const scanBtns = screen.getAllByRole('button', { name: 'Skanuj ponownie' })
    expect((scanBtns[0] as HTMLButtonElement).disabled).toBe(true) // odłączony
    fireEvent.click(scanBtns[1])
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'book_scan')).toBe(true))
    expect(invoked.find((i) => i.cmd === 'book_scan')!.args).toMatchObject({ roots: ['G:\\'], withSimilar: false })
    // Nowy, jeszcze nieznany dysk można dodać.
    expect(screen.getByRole('button', { name: 'Dodaj do księgi i skanuj' })).toBeTruthy()
  })

  it('zapominanie dysku wymaga potwierdzenia i tłumaczy, że pliki zostają', async () => {
    const { DiskBook } = await import('../DiskBook')
    render(<DiskBook say={() => {}} />)
    await screen.findByText('Zdjęcia 2019')
    fireEvent.click(screen.getAllByRole('button', { name: 'Zapomnij' })[0])
    expect(screen.getByText(/Żaden plik na dysku nie zostanie ruszony/)).toBeTruthy()
    expect(invoked.some((i) => i.cmd === 'book_forget')).toBe(false)
    fireEvent.click(screen.getByRole('button', { name: 'Tak, zapomnij ten dysk' }))
    await waitFor(() => expect(invoked.some((i) => i.cmd === 'book_forget')).toBe(true))
  })

  it('mapa kopii: kafle, ostrzeżenie o niepotwierdzonych, lista jedynych egzemplarzy, Wstecz i raport', async () => {
    const { DiskBook } = await import('../DiskBook')
    render(<DiskBook say={() => {}} />)
    await screen.findByText('Zdjęcia 2019')
    fireEvent.click(screen.getByRole('button', { name: 'Dalej: mapa kopii' }))
    await screen.findByText('Mapa kopii')
    expect(screen.getByText('zdjęć w jednym egzemplarzu')).toBeTruthy()
    expect(screen.getByText('zdjęć z kopiami tylko na jednym dysku')).toBeTruthy()
    expect(screen.getByText(/brakuje pełnego SHA-256/)).toBeTruthy()
    expect(screen.getByText(/Dyski odłączone \(Zdjęcia 2019\)/)).toBeTruthy()
    await screen.findByText('Rok/IMG_1.jpg')
    expect(screen.getByText(/Podobnych na innych dyskach: 2/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Gdzie są kopie?' }))
    await screen.findByText('Brak innych kopii w księdze.')
    fireEvent.click(screen.getByRole('button', { name: 'Raport tekstowy' }))
    await screen.findByDisplayValue('RAPORT FIBO / Księga dysków')
    fireEvent.click(screen.getByRole('button', { name: '← Wstecz: dyski' }))
    await screen.findByText('Księga dysków')
    // Zakładka niczego nie przenosi ani nie usuwa: tylko polecenia księgi.
    expect(invoked.every((i) => /^book_(state|disks|connected|summary|singles|copies|report|scan|ack)$/.test(i.cmd))).toBe(true)
  })
})

describe('Szukaj w księdze', () => {
  it('wysyła zapytanie z filtrami i pokazuje wyniki także z dysku odłączonego', async () => {
    const { DiskBook } = await import('../DiskBook')
    render(<DiskBook say={() => {}} />)
    await screen.findByText('Zdjęcia 2019')
    fireEvent.click(screen.getByRole('button', { name: 'Szukaj' }))
    fireEvent.change(screen.getByLabelText('Szukaj'), { target: { value: 'gdansk' } })
    fireEvent.change(screen.getByLabelText('Rodzaj'), { target: { value: '1' } })
    fireEvent.submit(screen.getByLabelText('Szukaj').closest('form')!)
    await screen.findByText('Rok/Gdańsk.jpg')
    expect(invoked.find((i) => i.cmd === 'book_search')!.args).toMatchObject({ query: 'gdansk', kind: 1, disk: null })
    expect(screen.getAllByText(/Zdjęcia 2019 \(odłączony\)/).length).toBeGreaterThan(0)
  })
})
