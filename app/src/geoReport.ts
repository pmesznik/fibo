import type { GeoDir, GeoGroup, GeoResult } from './api'

/** Czy `path` leży w `root` (te same separatory i wielkość liter jak w Windows). */
export const under = (path: string, root: string) => {
  const a = path.replace(/[\\/]+$/, '').toLowerCase(), b = root.replace(/[\\/]+$/, '').toLowerCase()
  return a === b || a.startsWith(b + '\\') || a.startsWith(b + '/')
}

/** Katalogi z drzewa wskazanego katalogu (razem z nim), do zbiorczego „Skanuj” albo „Wyklucz”. */
export const subtree = (dirs: GeoDir[], root: string) => dirs.filter((d) => under(d.path, root)).map((d) => d.path)

/** Raport tekstowy do wklejenia w czacie: co wybrano, jakie są propozycje, co zostało poza grupami. */
export function geoReportText(r: GeoResult, accepted: Map<number, string | null>): string {
  const L: string[] = ['RAPORT FIBO / Katalogowanie zdjęć (podgląd, żadne pliki nie zostały ruszone)']
  const ex = r.dirs.filter((d) => d.excluded), sc = r.dirs.filter((d) => !d.excluded)
  L.push(`Plików ze zdjęciami i filmami: ${r.files} (filmów ${r.videos}), pominięto tylko w chmurze: ${r.cloudOnly}`)
  L.push(`Katalogi: skanowane ${sc.length}, wykluczone ${ex.length} (zostają nietknięte, mogą być celem)`)
  for (const d of ex.slice(0, 40)) L.push(`- WYKLUCZONY ${d.path} (${d.n}): ${d.why}`)
  if (ex.length > 40) L.push(`- ... i ${ex.length - 40} kolejnych`)
  L.push('', `PROPOZYCJE: ${r.groups.length}`)
  const pick = (g: GeoGroup) => (accepted.has(g.id) ? (accepted.get(g.id) ? `do istniejącego: ${accepted.get(g.id)}` : 'nowy katalog') : 'bez decyzji')
  for (const g of r.groups) L.push(`- ${g.name}: ${g.n} plików (filmów ${g.videos}, prawdopodobnych duplikatów ${g.dups}), ${pick(g)}`)
  const l = r.left
  L.push('', `POZA GRUPAMI: zrzuty ekranu ${l.screenshots}, bez daty ${l.undated} (daty z nazwy pliku: ${l.fromName}), błędna data ${l.badDate}, okolice domu${l.homePlace ? ` (${l.homePlace})` : ''} ${l.home}, zbyt małe grupy ${l.small}`)
  return L.join('\n')
}
