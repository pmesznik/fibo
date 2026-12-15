import { describe, expect, it } from 'vitest'
import { pickBackupDisk, quickSummary, runQuick, type QuickDeps } from '../pelnyQuick'
import type { BookDisk } from '../api'

const disk = (o: Partial<BookDisk>): BookDisk => ({ id: 'a', name: 'A', label: '', fs: 'NTFS', total: 1e12, mount: 'E:\\', lastSeen: 1, lastScan: 1, complete: true, files: 1, bytes: 1e11, checked: 1, unchecked: 0, cloud: 0, uniqueFiles: 0, uniqueBytes: 0, unresolved: 0, stats: null, online: true, nowAt: 'E:\\', ...o })

function deps(disks: BookDisk[], calls: string[]): QuickDeps {
  const v: any = { stage: 4, decisions: { targetDisk: null, destRoot: 'Porzadek', backupDisk: null } }
  return {
    disks: async () => disks,
    scan: async (roots) => { calls.push('scan:' + roots.join(',')) },
    analyze: async (ids) => { calls.push('analyze:' + ids.join(',')); return v },
    hints: async () => { calls.push('hints'); return v },
    options: async (o) => { calls.push(`options:trips=${o.trips},backup=${o.backupDisk},mode=${o.backupMode}`); return { ...v, decisions: { ...v.decisions, backupDisk: o.backupDisk } } },
    build: async () => { calls.push('build'); return v },
    dry: async () => { calls.push('dry'); return v },
  }
}

describe('Pełny porządek: jedno kliknięcie', () => {
  it('skanuje wszystkie podłączone dyski, buduje plan i robi próbę na sucho, nic poza tym', async () => {
    const calls: string[] = []
    const disks = [disk({ id: 'a', nowAt: 'E:\\' }), disk({ id: 'b', name: 'B', nowAt: 'G:\\', total: 4e12, bytes: 1e11 }), disk({ id: 'c', name: 'C', online: false, nowAt: null })]
    const r = await runQuick(deps(disks, calls), () => {})
    expect(r.ok).toBe(true)
    expect(calls).toEqual(['scan:E:\\,G:\\', 'analyze:a,b', 'hints', 'options:trips=true,backup=b,mode=full', 'build', 'dry'])
  })
  it('przy niepełnym skanie zatrzymuje się przed analizą', async () => {
    const calls: string[] = []
    const r = await runQuick(deps([disk({ complete: false, name: 'Zdjęcia' })], calls), () => {})
    expect(r.ok).toBe(false)
    expect(r.ok === false && r.reason).toMatch(/niepełny/)
    expect(calls).toEqual(['scan:E:\\'])
  })
  it('bez podłączonych dysków nic nie robi', async () => {
    const calls: string[] = []
    const r = await runQuick(deps([disk({ online: false, nowAt: null })], calls), () => {})
    expect(r.ok).toBe(false)
    expect(calls).toEqual([])
  })
  it('dysk na kopię: największe wolne miejsce wśród podłączonych', () => {
    expect(pickBackupDisk([disk({ id: 'a', total: 1e12, bytes: 9e11 }), disk({ id: 'b', total: 2e12, bytes: 1e12 })])).toBe('b')
    expect(pickBackupDisk([disk({ online: false })])).toBeNull()
  })
  it('gdy dysk kopii jest dyskiem źródłowym planu, próbuje następnego', async () => {
    const calls: string[] = []
    const disks = [disk({ id: 'a', nowAt: 'E:\\', total: 1e12 }), disk({ id: 'b', name: 'B', nowAt: 'G:\\', total: 4e12 })]
    const d = deps(disks, calls)
    let backup: string | null = null
    d.options = async (o) => { backup = o.backupDisk; calls.push('options:' + o.backupDisk); return { decisions: { targetDisk: null, destRoot: 'Porzadek', backupDisk: o.backupDisk } } as any }
    d.build = async () => ({ decisions: { targetDisk: null, destRoot: 'Porzadek', backupDisk: backup }, plan: { violations: backup === 'b' ? [{ code: 'backup_same_disk', message: '', step: null }] : [] } } as any)
    const r = await runQuick(d, () => {})
    expect(r.ok && r.backupDisk).toBe('a')
    expect(calls.filter((c) => c.startsWith('options'))).toEqual(['options:b', 'options:a'])
  })

  const okRes = (plan: any, dry: any) => ({ ok: true as const, backupDisk: 'b', scanned: ['A', 'B'], view: { plan, dry, decisions: { backupDisk: 'b' } } as any })
  const plan = { version: 1, moves: 12, dups: 5, notes: [], backupFiles: 12, backupBytes: 1e9, backupMode: 'full' as const, backupDisk: 'b', violations: [] as any[] }
  it('podsumowanie mówi, co przeskanowano, co zawiera plan, gdzie pójdzie kopia i że nic nie zmieniono', () => {
    const q = quickSummary(okRes(plan, { canRun: true }), (id) => (id === 'b' ? 'Dysk B' : ''))
    expect(q.blocked).toBe(false)
    expect(q.text).toMatch(/Przeskanowano dyski: A, B/)
    expect(q.text).toMatch(/12 przeniesień/)
    expect(q.text).toMatch(/Dysk B/)
    expect(q.text).toMatch(/Nic nie zostało zmienione/)
  })
  it('zablokowany plan albo odrzucona próba NIE jest nazwana gotowym', () => {
    const a = quickSummary(okRes({ ...plan, violations: [{ code: 'x', message: 'm' }] }, { canRun: true }), () => 'B')
    expect(a.blocked).toBe(true)
    expect(a.text).toMatch(/zablokowany/)
    const b = quickSummary(okRes(plan, { canRun: false }), () => 'B')
    expect(b.blocked).toBe(true)
    const c = quickSummary(okRes(null, null), () => 'B')
    expect(c.blocked).toBe(true)
    expect(c.text).toMatch(/Plan nie powstał/)
  })
})
