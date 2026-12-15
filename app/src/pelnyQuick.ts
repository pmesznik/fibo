// Tryb „jedno kliknięcie” w Pełnym porządku: skan podłączonych dysków, analiza, podpowiedzi, plan i próba na sucho.
// TYLKO odczyt i plan: nic nie jest przenoszone, usuwane ani kopiowane. Wykonanie wymaga osobnych, jawnych kliknięć użytkownika w etapach 5-7.
import type { BookDisk, PelnyView } from './api'

export type QuickDeps = {
  disks: () => Promise<BookDisk[]>
  scan: (roots: string[]) => Promise<void> // kończy się po zakończeniu skanu
  analyze: (ids: string[]) => Promise<PelnyView>
  hints: () => Promise<PelnyView>
  options: (o: { targetDisk: string | null; destRoot: string; dedupe: boolean; backupMode: 'full' | 'index'; backupDisk: string | null; trips: boolean }) => Promise<PelnyView>
  build: () => Promise<PelnyView>
  dry: () => Promise<PelnyView>
}

/** Dysk na kopię zapasową: podłączony, z największym szacowanym wolnym miejscem (pojemność minus znane pliki). */
export function pickBackupDisk(disks: BookDisk[]): string | null {
  return backupCandidates(disks)[0] ?? null
}

/** Podłączone dyski ze skanem, od największego szacowanego wolnego miejsca. */
export function backupCandidates(disks: BookDisk[]): string[] {
  return disks.filter((d) => d.online && d.lastScan).sort((a, b) => (b.total - b.bytes) - (a.total - a.bytes)).map((d) => d.id)
}

export type QuickResult = { ok: true; view: PelnyView; backupDisk: string | null } | { ok: false; reason: string }

export async function runQuick(d: QuickDeps, step: (s: string) => void): Promise<QuickResult> {
  const online = (await d.disks()).filter((x) => x.online && x.nowAt)
  if (online.length === 0) return { ok: false, reason: 'Żaden dysk nie jest podłączony.' }
  step('Skanuję podłączone dyski…')
  await d.scan(online.map((x) => x.nowAt as string))
  const fresh = await d.disks()
  const used = fresh.filter((x) => x.online && x.lastScan)
  const partial = used.filter((x) => !x.complete)
  if (used.length === 0) return { ok: false, reason: 'Skan nie zakończył się powodzeniem.' }
  if (partial.length > 0) return { ok: false, reason: `Skan dysku ${partial.map((x) => x.name).join(', ')} jest niepełny (przerwany albo z błędami). Powtórz skan, bo kopie mogłyby być niewidoczne.` }
  step('Analizuję duplikaty i foldery…')
  let v = await d.analyze(used.map((x) => x.id))
  step('Rozpoznaję foldery zbiorcze…')
  v = await d.hints()
  // Dysk kopii zapasowej nie może być dyskiem, z którego plan przenosi pliki (kopia na tym samym dysku nie chroni przed jego awarią):
  // gdy plan zgłosi taki błąd, próbujemy kolejnych dysków, a dopiero potem zostawiamy ostrzeżenie do ręcznego wyboru.
  const chosen = v.decisions.backupDisk
  const cands = chosen ? [chosen] : backupCandidates(fresh)
  let backupDisk: string | null = cands[0] ?? null
  step('Układam plan (wyjazdy, wydarzenia, lata)…')
  for (const c of cands.length ? cands : [null]) {
    backupDisk = c
    v = await d.options({ targetDisk: v.decisions.targetDisk, destRoot: v.decisions.destRoot, dedupe: true, backupMode: 'full', backupDisk: c, trips: true })
    v = await d.build()
    if (!v.plan?.violations?.some((x) => x.code === 'backup_same_disk')) break
  }
  step('Próba na sucho…')
  v = await d.dry()
  return { ok: true, view: v, backupDisk: v.decisions.backupDisk ?? backupDisk }
}
