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

export type QuickResult = { ok: true; view: PelnyView; backupDisk: string | null; scanned: string[] } | { ok: false; reason: string }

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
  return { ok: true, view: v, backupDisk: v.decisions.backupDisk ?? backupDisk, scanned: used.map((x) => x.name) }
}

/** Uczciwe podsumowanie jednego kliknięcia: co przeskanowano, co zawiera plan, na jaki dysk pójdzie kopia i czy plan jest zablokowany. Zawsze mówi, że nic nie zostało zmienione. */
export function quickSummary(r: Extract<QuickResult, { ok: true }>, diskName: (id: string | null) => string): { blocked: boolean; text: string } {
  const p = r.view.plan
  const dry = r.view.dry
  const head = `Przeskanowano dyski: ${r.scanned.join(', ') || '(żaden)'}. `
  if (!p) return { blocked: true, text: `${head}Plan nie powstał. Wejdź do etapu 4 i zbuduj go ręcznie. Nic nie zostało zmienione na dyskach.` }
  const blocked = p.violations.length > 0 || (!!dry && !dry.canRun)
  const bk = p.backupMode === 'full' ? ` Kopia zapasowa jedynych egzemplarzy (${p.backupFiles} plików) pójdzie na dysk ${diskName(p.backupDisk) || '(nie wybrano)'}; dysk wybrałem automatycznie (najwięcej wolnego miejsca), możesz go zmienić w etapie 3.` : ''
  const body = `Plan: ${p.moves} przeniesień zdjęć z folderów zbiorczych, ${p.dups} duplikatów do kwarantanny (zawsze zostaje jedna kopia).${bk}`
  if (blocked) return { blocked, text: `${head}${body} UWAGA: plan jest zablokowany albo próba na sucho go odrzuciła, więc nic nie może się wykonać. Powody są w etapie 4. Nic nie zostało zmienione na dyskach.` }
  return { blocked, text: `${head}${body} Nic nie zostało zmienione na dyskach. Przejrzyj plan w etapie 4, a dopiero potem przejdź do kopii zapasowej i wykonania.` }
}
