/**
 * Atrapa Tauri do oglądania i sprawdzania wyglądu programu w zwykłej przeglądarce (tylko `npm run dev`, adres z `?mock`).
 * Podstawia przykładowe zdjęcia, osoby i twarze rysowane na płótnie oraz pozwala wywołać okna postępu:
 *   window.__mockEmit('job-progress', { kind: 'dups', done: 40, total: 120, finished: false, label: null })
 * W wersji produkcyjnej ten plik nie jest dołączany (import jest pod warunkiem import.meta.env.DEV).
 */

type Handler = { id: number; event: string; cb: (e: unknown) => void }

const callbacks = new Map<number, (e: unknown) => void>()
const handlers: Handler[] = []
let nextId = 1

const FOLDERS = ['Wakacje 2024', 'Urodziny Alunii', 'Święta 2025', 'Wycieczka w góry', 'Codzienne']
const NAMES = ['Mama', 'Tata', 'Alunia', 'Babcia Irena', 'Dziadek Stefan', null as string | null]

const hue = (n: number) => (n * 47) % 360

async function canvasJpeg(w: number, h: number, draw: (c: CanvasRenderingContext2D) => void): Promise<ArrayBuffer> {
  const c = document.createElement('canvas')
  c.width = w; c.height = h
  const ctx = c.getContext('2d')!
  draw(ctx)
  const blob = await new Promise<Blob>((ok) => c.toBlob((b) => ok(b!), 'image/jpeg', 0.85))
  return blob.arrayBuffer()
}

function scene(ctx: CanvasRenderingContext2D, w: number, h: number, id: number) {
  const g = ctx.createLinearGradient(0, 0, w, h)
  g.addColorStop(0, `hsl(${hue(id)} 65% 62%)`)
  g.addColorStop(1, `hsl(${hue(id) + 50} 60% 38%)`)
  ctx.fillStyle = g; ctx.fillRect(0, 0, w, h)
  ctx.fillStyle = `hsla(${hue(id) + 120} 70% 80% / .55)`
  ctx.beginPath(); ctx.arc(w * 0.72, h * 0.3, h * 0.18, 0, 7); ctx.fill()
  ctx.fillStyle = `hsla(${hue(id) + 200} 50% 25% / .6)`
  ctx.beginPath(); ctx.moveTo(0, h); ctx.lineTo(w * 0.35, h * 0.55); ctx.lineTo(w * 0.7, h); ctx.fill()
}

function face(ctx: CanvasRenderingContext2D, s: number, id: number) {
  const bg = ctx.createLinearGradient(0, 0, s, s)
  bg.addColorStop(0, `hsl(${hue(id)} 30% 75%)`); bg.addColorStop(1, `hsl(${hue(id) + 30} 25% 55%)`)
  ctx.fillStyle = bg; ctx.fillRect(0, 0, s, s)
  ctx.fillStyle = `hsl(${20 + (id % 4) * 6} 55% ${68 - (id % 3) * 6}%)`
  ctx.beginPath(); ctx.ellipse(s / 2, s * 0.52, s * 0.3, s * 0.38, 0, 0, 7); ctx.fill()
  ctx.fillStyle = `hsl(${(id * 29) % 60 + 15} 40% ${25 + (id % 4) * 12}%)`
  ctx.beginPath(); ctx.ellipse(s / 2, s * 0.28, s * 0.32, s * 0.2, 0, Math.PI, 0); ctx.fill()
  ctx.fillStyle = '#2b2b33'
  ctx.beginPath(); ctx.arc(s * 0.4, s * 0.48, s * 0.03, 0, 7); ctx.arc(s * 0.6, s * 0.48, s * 0.03, 0, 7); ctx.fill()
  ctx.strokeStyle = '#a23b3b'; ctx.lineWidth = s * 0.02
  ctx.beginPath(); ctx.arc(s / 2, s * 0.6, s * 0.1, 0.15 * Math.PI, 0.85 * Math.PI); ctx.stroke()
}

const PHOTO_N = 96
const photos = Array.from({ length: PHOTO_N }, (_, i) => {
  const id = i + 1
  const y = 2019 + (i % 8)
  const m = 1 + ((i * 5) % 12)
  const landscape = i % 5 !== 0
  return {
    id,
    path: `C:\\Zdjecia\\${FOLDERS[i % FOLDERS.length]}\\IMG_${String(2000 + id)}.jpg`,
    name: `IMG_${2000 + id}.jpg`,
    size: 2_400_000 + i * 31_000,
    modified: Math.floor(new Date(y, m - 1, 1 + (i % 27)).getTime() / 1000),
    // Kilka zdjęć z dzisiejszego dnia roku w poprzednich latach, żeby karta „Tego dnia” była widoczna w podglądzie.
    taken: i < 7 ? `${new Date().getFullYear() - 1 - (i % 3)}-${String(new Date().getMonth() + 1).padStart(2, '0')}-${String(new Date().getDate()).padStart(2, '0')} 1${i % 10}:20:00` : `${y}-${String(m).padStart(2, '0')}-${String(1 + (i % 27)).padStart(2, '0')} 1${i % 10}:20:00`,
    width: landscape ? 4000 : 3000,
    height: landscape ? 3000 : 4000,
    camera: i % 3 ? 'Canon EOS R6' : 'iPhone 15',
    rating: i % 6,
    favorite: i % 7 === 0,
    tags: i % 4 === 0 ? ['rodzina', 'lato'] : i % 9 === 0 ? ['góry'] : [],
    lat: i % 6 === 0 ? 50.3 + i * 0.01 : null,
    lon: i % 6 === 0 ? 18.9 + i * 0.01 : null,
    albums: i % 3 === 0 ? [1] : i % 8 === 0 ? [2] : [],
    caption: i % 11 === 0 ? 'Fajny dzień' : null,
    exif: null,
    author: null,
    copyright: null,
    color: i % 12,
  }
})
// Przykładowe wydarzenia: dwanaście zdjęć z jednego dnia i trzynaście z trzech dni z rzędu (podróż).
for (let k = 0; k < 12; k++) { const p = photos[30 + k]; p.taken = `2025-08-10 ${String(10 + Math.floor(k / 3)).padStart(2, '0')}:${String((k % 3) * 20).padStart(2, '0')}:00` }
for (let k = 0; k < 13; k++) { const p = photos[50 + k] as unknown as { taken: string; lat: number; lon: number }; p.taken = `2024-07-${12 + Math.floor(k / 5)} ${String(8 + (k % 5) * 3).padStart(2, '0')}:00:00`; p.lat = 50.06 + k * 0.001; p.lon = 19.94 }

// Przykładowe zdjęcie RAW (do podglądu panelu „Wywoływanie RAW”).
for (const i of [23]) { const p = photos[i] as unknown as { name: string; path: string }; p.name = `DSC_${i}.ARW`; p.path = `C:\Zdjecia\${FOLDERS[0]}\DSC_${i}.ARW` }

// Przykładowe filmy (bez odtwarzania: w podglądzie przeglądarkowym nie ma protokołu programu).
for (const i of [20, 21]) { const p = photos[i] as unknown as { video: boolean; duration: number; name: string; path: string }; p.video = true; p.duration = i === 20 ? 42 : 3725; p.name = `MOV_${i}.mp4`; p.path = `C:\\Zdjecia\\${FOLDERS[0]}\\MOV_${i}.mp4` }

// Przykładowe stosy do podglądu: para RAW + JPEG i seria trzech zdjęć (te same: folder, aparat i czas z sekundą różnicy).
for (const [i, name, taken] of [[10, "IMG_5000.ARW", "2026-01-05 09:00:00"], [11, "IMG_5000.jpg", "2026-01-05 09:00:00"], [12, "IMG_5101.jpg", "2026-01-05 09:10:00"], [13, "IMG_5102.jpg", "2026-01-05 09:10:01"], [14, "IMG_5103.jpg", "2026-01-05 09:10:02"]] as [number, string, string][]) {
  const p = photos[i]
  p.path = `C:\\Zdjecia\\${FOLDERS[0]}\\${name}`; p.name = name; p.taken = taken; p.camera = "Canon EOS R6"
}

// Przykładowe duplikaty: kopia części biblioteki na dysku D: (z tą samą strukturą folderów) i kilka zdjęć w Pobranych.
const DUP_COPY = Array.from({ length: 16 }, (_, k) => [30 + k, 70 + k] as const)
const DUP_DL = Array.from({ length: 5 }, (_, k) => [50 + k, 86 + k] as const)
for (const [o, c] of DUP_COPY) {
  const src = photos[o], p = photos[c]
  p.path = `D:\\Kopia zdjęć\\${FOLDERS[o % FOLDERS.length]}\\${src.name}`; p.name = src.name; p.size = src.size; p.taken = src.taken
}
for (const [o, c] of DUP_DL) { const src = photos[o], p = photos[c]; p.path = `C:\\Users\\Ola\\Downloads\\${src.name.replace('.jpg', ' (1).jpg')}`; p.name = src.name; p.size = src.size }
const mockLocked = new Set<string>()
// Porządki na dysku: dyski i symulowany przebieg przenoszenia (bez prawdziwych plików).
const GBN = 1_000_000_000
let mockCtl: 'run' | 'pause' | 'cancel' = 'run'
const emitMock = (e: string, p: unknown) => (window as unknown as { __mockEmit: (e: string, p: unknown) => void }).__mockEmit(e, p)
function mockDiskRun(ops: { source: string }[]) {
  const sizes = ops.map((_, i) => (6 + i * 3) * GBN)
  const total = sizes.reduce((a, b) => a + b, 0)
  let done = 0, tick = 0
  const t = setInterval(() => {
    if (mockCtl === 'pause') return
    if (mockCtl === 'cancel') { clearInterval(t); emitMock('diskops-done', { Ok: { results: [], aborted: true, bytesDone: done, freed: done, dryRun: false } }); return }
    done = Math.min(total, done + total / 70); tick++
    let acc = 0, item = 0
    for (let i = 0; i < sizes.length; i++) { if (done >= acc + sizes[i]) { acc += sizes[i]; item = i + 1 } }
    item = Math.min(item, ops.length - 1)
    const into = done - acc
    const phase = tick % 9 === 0 ? 'offline' : into < sizes[item] * 0.6 ? 'copy' : 'verify'
    emitMock('diskops-progress', { phase, item, items: ops.length, leaf: ops[item].source.split(/[\\/]/).pop(), totalBytes: total, copied: Math.min(total, done * 1.05), verified: done * 0.95, freed: acc, filesDone: Math.round(done / 4e6), filesTotal: Math.round(total / 4e6), rate: 90e6 + 30e6 * Math.sin(tick / 4), message: phase === 'offline' ? 'Połączenie z \\\\NAS-DOM\\Foto przerwane' : '' })
    if (done >= total) {
      clearInterval(t)
      emitMock('diskops-done', { Ok: { results: ops.map((o, i) => ({ source: o.source, dest: 'E:\\FIBO_Duplikaty\\' + o.source.split(/[\\/]/).pop(), status: 'done', bytes: sizes[i], files: Math.round(sizes[i] / 4e6), message: 'kopia zweryfikowana, oryginał w Koszu' })), aborted: false, bytesDone: total, freed: total, dryRun: false } })
    }
  }, 500)
}

const mockDupGroups = () => [
  ...DUP_COPY.map(([o, c]) => ({ kind: 'exact', ids: [o + 1, c + 1] })),
  ...DUP_DL.map(([o, c]) => ({ kind: 'exact', ids: [o + 1, c + 1] })),
  { kind: 'similar', ids: [4, 5, 22] },
]

const faceCards = (personId: number) =>
  Array.from({ length: 26 }, (_, k) => ({ face: personId * 100 + k, photo: ((personId * 7 + k * 3) % PHOTO_N) + 1, unsure: k < 5 && personId % 2 === 1, stack: personId * 100 + k, taken: k % 7 === 6 ? null : `${2008 + ((k * 5) % 17)}:0${1 + (k % 9)}:1${k % 10} 12:00:00`, modified: 0 }))

function respond(cmd: string, args: Record<string, unknown> = {}): unknown | Promise<unknown> {
  switch (cmd) {
    case 'list_photos': return photos
    case 'thumbnail_data': {
      const id = Number(args.id)
      const p = photos[id - 1]
      const w = 360, h = p && p.width < p.height ? 480 : 270
      return canvasJpeg(w, h, (c) => scene(c, w, h, id))
    }
    case 'read_image': {
      const id = Number(args.id)
      return canvasJpeg(1600, 1067, (c) => scene(c, 1600, 1067, id))
    }
    case 'develop_raw': { const id = Number(args.id); return canvasJpeg(1600, 1067, (c) => scene(c, 1600, 1067, id + 7)) }
    case 'face_crop': return canvasJpeg(128, 128, (c) => face(c, 128, Number(args.id)))
    case 'list_albums': return [{ id: 1, name: 'Wakacje', count: 32, hidden: false }, { id: 2, name: 'Rodzina', count: 12, hidden: false }, { id: 3, name: 'Prywatny', count: 5, hidden: true }]
    case 'list_roots': return ['C:\\Zdjecia']
    case 'faces_status': return { enabled: true, models_ok: true, running: false, photos: PHOTO_N, scanned: PHOTO_N, faces: 140, people: 6, unassigned: 3, rejected: 2, autolearn: true, learned: 12 }
    case 'list_people':
      return NAMES.map((name, i) => ({ id: i + 1, name, count: 40 - i * 5, photos: 30 - i * 4, cover: (i + 1) * 100, ignored: false, unsure: i % 2 === 0 ? i + 2 : 0 }))
    case 'person_photos': return photos.slice(0, 20).map((p) => p.id)
    case 'picasa_scan': return { folders: 12, files: 9, named: 1240, no_photo: 40, no_face: 130, unresolved: 3, names: [
      { key: 'oleńka', name: 'Oleńka', variants: [], faces: 520, matched: 470, existing: 2 },
      { key: 'ja', name: 'Ja', variants: [], faces: 400, matched: 360, existing: null },
      { key: 'oli mama', name: 'Oli Mama', variants: ['Oli mama'], faces: 90, matched: 80, existing: null },
      { key: 'martyna', name: 'Martyna', variants: [], faces: 60, matched: 50, existing: null },
      { key: 'martyna knebel', name: 'Martyna Knebel', variants: [], faces: 40, matched: 33, existing: 4 },
    ] }
    case 'picasa_import': return { imported: 993, kept: 4, conflicts: 2, people_created: 3 }
    case 'person_face_cards': return faceCards(Number(args.id))
    case 'person_faces': return faceCards(Number(args.id)).map((f) => f.face).slice(0, 12)
    case 'merge_suggestions': return args.id === null ? [{ id: 6, other: 1, score: 0.78, conflict: false }] : [2, 3, 4, 5, 6].map((o, k) => ({ id: Number(args.id), other: o, score: 0.7 - k * 0.1, conflict: o === 4 }))
    case 'photo_people': return [{ id: 1, name: 'Mama', face: 100 }, { id: 3, name: 'Alunia', face: 300 }]
    case 'photo_exif': return [['Aparat', 'Canon EOS R6'], ['Czas naświetlania', '1/250 s'], ['Przysłona', 'f/2.8'], ['ISO', '200'], ['Ogniskowa', '50 mm']]
    case 'has_original': return false
    case 'diskops_drives': return [
      { root: 'C:\\', kind: 'fixed', total: 476 * GBN, free: 164 * GBN },
      { root: 'D:\\', kind: 'fixed', total: 4000 * GBN, free: 380 * GBN },
      { root: 'E:\\', kind: 'removable', total: 6000 * GBN, free: 3850 * GBN },
      { root: 'Z:\\', kind: 'network', total: 8000 * GBN, free: 3000 * GBN },
    ]
    case 'diskops_plan': {
      const ops = args.ops as { source: string; action: string }[]
      const need = ops.length * 9 * GBN
      const free = 3850 * GBN
      const nobin = ops.some((o) => o.action === 'trash' && o.source.startsWith('Z:'))
      return { checks: nobin ? [{ level: 'err', title: 'Brak Kosza', text: 'Ten dysk nie ma Kosza Windows, więc „do Kosza” skasowałoby pliki od razu.' }] : [], space: { need, free, margin: Math.max(10 * GBN, need / 20), level: 'ok' }, need, sourceKind: 'fixed', destKind: 'removable' }
    }
    case 'diskops_start': { mockCtl = 'run'; mockDiskRun(args.ops as { source: string }[]); return 'C:\\Users\\Ola\\AppData\\Roaming\\pl.local.menedzerzdjec\\dziennik\\duplikaty-2026-12-07.jsonl' }
    case 'diskops_control': mockCtl = args.cmd === 'pause' ? 'pause' : args.cmd === 'cancel' ? 'cancel' : 'run'; return null
    case 'diskops_running': return false
    case 'diskops_state': return { scanning: false, scanEvent: null, scanDone: null, running: false, opEvent: null, opDone: null }
    case 'diskops_ack': return null
    case 'diskops_scan': {
      let p = 0
      const t = setInterval(() => {
        p += 8
        emitMock('diskops-scan-progress', { phase: p < 40 ? 'walk' : 'hash', dirs: p * 900, files: p * 7000, done: p * 4e9, total: 800e9, current: 'D:\\Zdjęcia\\2019' })
        if (p >= 100) {
          clearInterval(t)
          const g = (id: string, name: string, bytes: number, files: number, members: string[]) => ({ id, files, bytes, members, name })
          emitMock('diskops-scan-done', { Ok: [
            g('1', 'Chorwacja', 48.2e9, 3412, ['D:\\Zdjęcia\\2019\\Chorwacja 2019', 'D:\\Import\\Telefon\\Chorwacja_kopia', 'Z:\\Backup_stary\\Chorwacja 2019']),
            g('2', 'Ślub', 112.4e9, 8904, ['D:\\Zdjęcia\\Rodzina\\Ślub', 'E:\\Archiwum\\Ślub - kopia']),
            g('3', 'Dron', 186e9, 612, ['D:\\Wideo\\Dron Mazury 2022', 'D:\\Karty SD\\2022-07\\DCIM_DJI']),
          ] })
        }
      }, 400)
      return null
    }
    case 'diskops_scan_cancel': return null
    case 'find_duplicates': return mockDupGroups()
    case 'trash_duplicates': { const items = (args as { items: { id: number }[] }).items; return { trashed: items.length, skipped: [], log: 'C:/Users/Ola/AppData/Roaming/pl.local.menedzerzdjec/usuniete-duplikaty.log' } }
    case 'photo_face_stats': return photos.filter((p) => p.id % 3 === 0).map((p) => [p.id, 1 + (p.id % 3), 0.8])
    case 'save_calendar_pdf': return 'C:\\Zdjecia\\Kalendarz_2027.pdf'
    case 'clip_status': return { models_ok: true, running: false, indexed: 90, total: 96, concepts: 134 }
    case 'clip_search': return { ids: photos.slice(2, 14).map((p) => p.id), scores: [], matched: ['plaża'], unknown: [], indexed: 90 }
    case 'organize_plan': return { moves: photos.slice(0, 5).map((p) => ({ id: p.id, name: p.name, from_dir: 'C:\\Zdjecia', to_dir: 'D:\\Porzadek\\2024\\07', rel: '2024/07', file_date: false })), in_place: 1, skipped: [], file_dates: 0 }
    case 'organize_last': return null
    case 'fill_places': return 0
    case 'unassign_faces': return 1
    case 'set_faces_autolearn': return null
    case 'shared_photos': return [{ photo: 1, face_a: 100, face_b: 300, rect_a: [0.1, 0.2, 0.15, 0.25], rect_b: [0.6, 0.25, 0.15, 0.25] }, { photo: 2, face_a: 101, face_b: 301, rect_a: [0.3, 0.3, 0.2, 0.3], rect_b: [0.65, 0.3, 0.2, 0.3] }]
    case 'photo_face_boxes': return [{ face: 100, person: 1, rect: [0.1, 0.2, 0.15, 0.25] }, { face: 300, person: 3, rect: [0.6, 0.25, 0.15, 0.25] }]
    case 'reject_faces': return 1
    case 'save_book_pdf': return 'x.pdf'
    case 'save_film': return 'x'
    case 'merge_photos': return { id: 1, path: 'x', shifts: [[0, 0]] }
    case 'ocr_status': return { models_ok: true, running: false, indexed: 0, total: 0 }
    case 'ocr_search': return { ids: [], snippets: [], indexed: 0 }
    case 'clip_suggest_tags': return []
    case 'quality_scan': return { done: 0, failed: 0 }
    case 'add_dropped': return { folders: 1, files: 0, added: 0 }
    case 'watch_roots': return 0
    case 'thumb_cache_info': return { files: 1240, bytes: 38 * 1048576 }
    case 'thumb_cache_clear': return { files: 1240, bytes: 38 * 1048576 }
    case 'add_manual_face': return 1
    case 'get_sidecar_enabled': return true
    case 'get_skip_gif_png': return false
    case 'hidden_count': return 0
    case 'detect_cards': return []
    case 'check_for_update':
    case 'plugin:updater|check': return null
    case 'plugin:event|listen': {
      const e = args as { event: string; handler: number }
      const cb = callbacks.get(e.handler)
      const id = nextId++
      if (cb) handlers.push({ id, event: e.event, cb })
      return id
    }
    case 'plugin:event|unlisten': return null
    case 'list_locked': return [...mockLocked]
    case 'set_folder_locked': { const p = String(args.path); mockLocked.delete(p); if (args.locked) mockLocked.add(p); return null }
    default:
      return cmd.startsWith('list_') || cmd.startsWith('plugin:') ? [] : null
  }
}

const w = window as unknown as Record<string, unknown>
w.__TAURI_INTERNALS__ = {
  invoke: async (cmd: string, args?: Record<string, unknown>) => respond(cmd, args),
  transformCallback: (cb: (e: unknown) => void) => { const id = nextId++; callbacks.set(id, cb); return id },
  unregisterCallback: (id: number) => callbacks.delete(id),
  metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main', windowLabel: 'main' } },
}
w.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} }
w.__mockEmit = (event: string, payload: unknown) => handlers.filter((h) => h.event === event).forEach((h) => h.cb({ event, id: h.id, payload }))
