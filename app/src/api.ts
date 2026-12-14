import { invoke } from '@tauri-apps/api/core'
import { revealItemInDir } from '@tauri-apps/plugin-opener'
import { open } from '@tauri-apps/plugin-dialog'

export type Photo = {
  id: number
  path: string
  name: string
  size: number
  modified: number
  taken: string | null
  width: number | null
  height: number | null
  camera: string | null
  rating: number
  favorite: boolean
  tags: string[]
  lat: number | null
  lon: number | null
  albums: number[]
  caption?: string | null
  exif?: string | null
  author?: string | null
  copyright?: string | null
  /** Kolor dominujący: numer 0 do 11 (zob. COLORS w App.tsx), null gdy jeszcze nie policzono. */
  color?: number | null
  /** Flaga selekcji: 1 wybrane, -1 odrzucone, 0 brak. */
  flag?: number
  /** Etykieta kolorowa: 1 czerwona, 2 żółta, 3 zielona, 4 niebieska, 0 brak. */
  label?: number
  /** Film (odtwarzany przez okno aplikacji), a nie zdjęcie. */
  video?: boolean
  /** Czas trwania filmu w sekundach. */
  duration?: number | null
  /** Zdjęcie ma zapisaną edycję nieniszczącą. */
  edited?: boolean
  /** Najbliższa miejscowość ze współrzędnych GPS (null = jeszcze nie ustalono, pusty tekst = brak w pobliżu) i kod kraju. */
  place?: string | null
  country?: string | null
  /** Pola IPTC wpisane przez użytkownika: tytuł oraz miejscowość i kraj (mają pierwszeństwo przed nazwą z GPS). */
  title?: string | null
  iptc_city?: string | null
  iptc_country?: string | null
  /** Ocena jakości z backendu: ostrość, średnia jasność (0 do 255), odsetek prześwietlonych i czarnych pikseli (0 do 1). null = jeszcze nie oceniono. */
  q_sharp?: number | null
  q_mean?: number | null
  q_hi?: number | null
  q_lo?: number | null
  /** Licznik odświeżeń miniatury (tylko w oknie programu): rośnie po zapisie lub usunięciu edycji. */
  rev?: number
}

/** Adres odtwarzania filmu z biblioteki: protokół programu zwraca bajty tylko dla filmów z biblioteki i tylko po numerze. */
export const videoUrl = (id: number) => `http://fibo-video.localhost/${id}`

/** Czas trwania jako „0:42” albo „1:05:09”. */
export function durationLabel(sec: number | null | undefined): string {
  if (sec == null || !isFinite(sec) || sec < 0) return ''
  const s = Math.round(sec)
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), r = s % 60
  return h ? `${h}:${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}` : `${m}:${String(r).padStart(2, '0')}`
}

export type Album = { id: number; name: string; count: number; hidden: boolean }
export type RescanReport = { added: number; removed: number; roots: number }
export type MoveReport = { done: number; errors: string[] }

export const rescanRoots = () => invoke<RescanReport>('rescan_roots')
export const listRoots = () => invoke<string[]>('list_roots')
export const removeRoot = (path: string) => invoke('remove_root', { path })

export const listAlbums = () => invoke<Album[]>('list_albums')
export const createAlbum = (name: string) => invoke<Album>('create_album', { name })
export const renameAlbum = (id: number, name: string) => invoke('rename_album', { id, name })
export const setAlbumHidden = (id: number, hidden: boolean) => invoke('set_album_hidden', { id, hidden })
export const listAlbumOrder = (albumId: number) => invoke<number[]>('list_album_order', { albumId })
export const setAlbumOrder = (albumId: number, ids: number[]) => invoke('set_album_order', { albumId, ids })
export const deleteAlbum = (id: number) => invoke('delete_album', { id })
export const addToAlbum = (albumId: number, ids: number[]) => invoke('add_to_album', { albumId, ids })
export const removeFromAlbum = (albumId: number, ids: number[]) => invoke('remove_from_album', { albumId, ids })

/** Zmienia nazwę pliku (rozszerzenie zostaje); zwraca nową nazwę z rozszerzeniem. */
export const renamePhoto = (id: number, newStem: string) => invoke<string>('rename_photo', { id, newStem })
export const movePhotos = (ids: number[], dest: string, copy: boolean) => invoke<MoveReport>('move_photos', { ids, dest, copy })

export const inTauri = '__TAURI_INTERNALS__' in window

export const listPhotos = () => invoke<Photo[]>('list_photos')
export const scanFolder = (path: string, watch = true) => invoke<number>('scan_folder', { path, watch })
export const setRating = (id: number, rating: number) => invoke('set_rating', { id, rating })
export type ClipStatus = { models_ok: boolean; running: boolean; indexed: number; total: number; concepts: number }
export type ClipResult = { ids: number[]; scores: number[]; matched: string[]; unknown: string[]; indexed: number }
export const clipStatus = () => invoke<ClipStatus>('clip_status')
export const clipStart = () => invoke<boolean>('clip_start')
export const clipStop = () => invoke('clip_stop')
export type TagSuggestion = { id: string; label: string; ids: number[]; scores: number[] }
export const clipSuggestTags = (minScore: number) => invoke<TagSuggestion[]>('clip_suggest_tags', { minScore })
export type OcrStatus = { models_ok: boolean; running: boolean; indexed: number; total: number }
export const ocrStatus = () => invoke<OcrStatus>('ocr_status')
export const ocrStart = () => invoke<boolean>('ocr_start')
export const ocrStop = () => invoke('ocr_stop')
export const ocrSearch = (query: string) => invoke<{ ids: number[]; snippets: string[]; indexed: number }>('ocr_search', { query })
export const clipSearch = (query: string) => invoke<ClipResult>('clip_search', { query })
export const setFlag = (ids: number[], flag: number) => invoke('set_flag', { ids, flag })
export const setLabel = (ids: number[], label: number) => invoke('set_label', { ids, label })
export const setFavorite = (id: number, favorite: boolean) => invoke('set_favorite', { id, favorite })

export type DupGroup = { kind: 'exact' | 'similar'; ids: number[] }
/** maxDistance: null = tylko identyczne pliki; liczba = także podobne (odległość hashy 0-64, sensownie 4-10). */
export const findDuplicates = (maxDistance: number | null) => invoke<DupGroup[]>('find_duplicates', { maxDistance })
export const setLocation = (ids: number[], lat: number | null, lon: number | null) => invoke<number>('set_location', { ids, lat, lon })
export const renameBatch = (ids: number[], prefix: string, withDate: boolean, start: number) => invoke<MoveReport>('rename_batch', { ids, prefix, withDate, start })
export type PhotoImportReport = { copied: number; skipped: number; errors: string[] }
export const importPhotos = (src: string, dest: string) => invoke<PhotoImportReport>('import_photos', { src, dest })
export type PhotoBackupReport = { copied: number; skipped: number; errors: string[] }
export const backupPhotos = (dest: string) => invoke<PhotoBackupReport>('backup_photos', { dest })
export const backupLibrary = (dest: string) => invoke<string>('backup_library', { dest })
export const restoreLibrary = (file: string) => invoke<number>('restore_library', { file })
export const photoExif = (id: number) => invoke<[string, string][]>('photo_exif', { id })
export const setCaption = (id: number, caption: string) => invoke('set_caption', { id, caption })
export const setDate = (ids: number[], date: string) => invoke<number>('set_date', { ids, date })
export const shiftDates = (ids: number[], minutes: number) => invoke<number>('shift_dates', { ids, minutes })
export type PhotoPerson = { id: number; name: string | null; face: number }
export const reassignPersonFaces = (photoId: number, from: number, to: number | null) => invoke<number>('reassign_person_faces', { photoId, from, to })
export const photoPeople = (id: number) => invoke<PhotoPerson[]>('photo_people', { id })
export type GalleryReport = { folder: string; done: number; errors: string[] }
export const exportGallery = (ids: number[], dest: string, title: string, maxSide: number, quality: number) =>
  invoke<GalleryReport>('export_gallery', { ids, dest, title, maxSide, quality })
export const renameFolder = (old: string, newName: string) => invoke<string>('rename_folder', { old, newName })
export type Prop = { kind: 'album' | 'folder'; key: string; description: string; place: string; date: string }
export const listProps = () => invoke<Prop[]>('list_props')
export const setProps = (kind: string, key: string, description: string, place: string, date: string) => invoke('set_props', { kind, key, description, place, date })
export const readAudio = (path: string) => invoke<ArrayBuffer>('read_audio', { path })
export type Watermark = { path: string; position: string; sizePct: number; opacity: number }
/** Pokazuje plik lub folder w Eksploratorze Windows (zaznacza go w oknie folderu). */
export const openPhotoExternal = (id: number) => invoke('open_photo_external', { id })
export const revealInExplorer = (path: string) => revealItemInDir(path)
export const listLocked = () => invoke<string[]>('list_locked')
export const setFolderLocked = (path: string, locked: boolean) => invoke('set_folder_locked', { path, locked })
export const exportGpx = (ids: number[], dest: string) => invoke<[string, number]>('export_gpx', { ids, dest })
export const exportGif = (ids: number[], dest: string, maxSide: number, delayMs: number) => invoke<string>('export_gif', { ids, dest, maxSide, delayMs })
export const exportPdf = (ids: number[], dest: string, cols: number, rows: number, maxSide: number, quality: number) => invoke<[string, number]>('export_pdf', { ids, dest, cols, rows, maxSide, quality })
export type BrokenFile = { id: number; path: string; error: string }
export const checkFiles = (deep: boolean) => invoke<BrokenFile[]>('check_files', { deep })
export type SmartAlbum = { id: number; name: string; filters: string }
export const listSmart = () => invoke<SmartAlbum[]>('list_smart')
export const saveSmart = (name: string, filters: string) => invoke('save_smart', { name, filters })
export const deleteSmart = (id: number) => invoke('delete_smart', { id })
export const exportPhotos = (ids: number[], dest: string, maxSide: number, quality: number, watermark: Watermark | null = null, format: 'jpg' | 'png' | 'webp' = 'jpg') => invoke<MoveReport>('export_photos', { ids, dest, maxSide, quality, watermark, format })
export type DupTrashReport = { trashed: number; skipped: { path: string; reason: string }[]; log: string }
/** Przenosi duplikaty do Kosza: każda para (usuń `id`, zostaje `keep`) jest sprawdzana jeszcze raz w programie przed usunięciem. */
export const trashDuplicates = (items: { id: number; keep: number }[], allowSimilar: boolean, confirm?: string) =>
  invoke<DupTrashReport>('trash_duplicates', { items, allowSimilar, confirm })
export type DupMoveReport = { moved: number; bytes: number; skipped: { path: string; reason: string }[]; log: string }
/**
 * Przenosi duplikaty na inny dysk: kopia do `dest`, sprawdzenie SHA-256 zapisanego pliku i dopiero potem usunięcie oryginału.
 * `allowDownload`: zgoda na pobranie plików „tylko w chmurze” (OneDrive, Dropbox, Dysk Google, pCloud).
 */
export const moveDuplicates = (items: { id: number; keep: number }[], dest: string, allowSimilar: boolean, allowDownload: boolean, confirm?: string) =>
  invoke<DupMoveReport>('move_duplicates', { items, dest, allowSimilar, allowDownload, confirm })
export const trashPhotos = (ids: number[], confirm?: string) => invoke<number>('trash_photos', { ids, confirm })
export const hidePhotos = (ids: number[]) => invoke<number>('hide_photos', { ids })
export const hiddenCount = () => invoke<number>('hidden_count')
export const restoreHidden = () => invoke<number>('restore_hidden')

export type SidecarReport = { written: number; removed: number; skipped: number; unchanged: number; failed: number }
export type ImportReport = { files: number; changed: number }
export const getSidecarEnabled = () => invoke<boolean>('get_sidecar_enabled')
export const setSidecarEnabled = (enabled: boolean) => invoke('set_sidecar_enabled', { enabled })
export const exportSidecars = () => invoke<SidecarReport>('export_sidecars')
export const importSidecars = () => invoke<ImportReport>('import_sidecars')

export const refreshLibrary = () => invoke<number>('refresh_library')
export const addTag = (ids: number[], tag: string) => invoke<string>('add_tag', { ids, tag })
export const removeTag = (ids: number[], tag: string) => invoke('remove_tag', { ids, tag })
export const deleteTag = (tag: string) => invoke('delete_tag', { tag })

export const hasOriginal = (id: number) => invoke<boolean>('has_original', { id })
export const restoreOriginal = (id: number) => invoke<number>('restore_original', { id })

/** Zapisuje wyedytowany obraz; zwraca id zdjęcia w bibliotece (nowe przy kopii). */
export const saveEdit = (id: number, bytes: ArrayBuffer, mode: 'overwrite' | 'copy', ext: 'jpg' | 'png' | 'webp') =>
  invoke<number>('save_edit', bytes, { headers: { id: String(id), mode, ext } })

export const saveCollage = (id: number, bytes: ArrayBuffer, name: string) =>
  invoke<number>('save_collage', bytes, { headers: { id: String(id), name } })

/** Zapisuje miniaturę zrobioną w oknie aplikacji (formaty bez dekodera w programie: AVIF, SVG) razem z rozmiarem zdjęcia. */
export const putThumbnail = (id: number, bytes: ArrayBuffer, width: number, height: number) =>
  invoke('put_thumbnail', bytes, { headers: { id: String(id), width: String(width), height: String(height) } })

export type RotateReport = { done: number; skipped: number; errors: string[] }
/** Obrót o 90° bez utraty jakości (zmiana znacznika orientacji w JPEG; inne formaty są pomijane). */
export const rotatePhotos = (ids: number[], clockwise: boolean) => invoke<RotateReport>('rotate_photos', { ids, clockwise })
export const getSkipGifPng = () => invoke<boolean>('get_skip_gif_png')
export const setSkipGifPng = (skip: boolean) => invoke('set_skip_gif_png', { skip })
/** Dyski wyglądające na kartę pamięci aparatu (zawierają folder DCIM), jeszcze nieobserwowane przez FIBO. */
export const detectCards = () => invoke<string[]>('detect_cards')

export const setIptc = (ids: number[], title: string, city: string, country: string) => invoke<number>('set_iptc', { ids, title, city, country })
export const setCredits = (ids: number[], author: string, copyright: string) => invoke<number>('set_credits', { ids, author, copyright })
export const indexColors = () => invoke<{ done: number }>('index_colors')

/** Dla zdjęć z twarzami: [numer zdjęcia, liczba twarzy, jakość najlepszej twarzy]. */
export const photoFaceStats = () => invoke<[number, number, number][]>('photo_face_stats')
/** Zapisuje kalendarz jako PDF: `body` to strony JPEG w ramkach (liczba, potem długość i bajty każdej). Zwraca ścieżkę pliku. */
export const saveCalendarPdf = (body: ArrayBuffer, dest: string, name: string, paper: string, landscape: boolean) =>
  invoke<string>('save_calendar_pdf', body, { headers: { dest: encodeURIComponent(dest), name, size: paper, landscape: landscape ? '1' : '0' } })

export type RawParams = { exposure: number; temp: number; tint: number; highlights: number }
export const RAW_NEUTRAL: RawParams = { exposure: 0, temp: 0, tint: 0, highlights: 0 }
/** Czy plik jest zdjęciem RAW aparatu (po rozszerzeniu): tylko takie można wywołać od nowa z surowych danych. */
export const isRawName = (name: string) => /\.(3fr|ari|arw|bay|cap|cr2|cr3|crw|dcr|dcs|dng|erf|fff|gpr|iiq|k25|kdc|mdc|mef|mos|mrw|nef|nrw|orf|pef|ptx|raf|raw|rw2|rwl|sr2|srf|srw|x3f)$/i.test(name)
/** Wywołuje zdjęcie RAW z własną ekspozycją i balansem bieli; zwraca JPEG jako źródło dla edytora. */
export const developRaw = (id: number, params: RawParams) => invoke<ArrayBuffer>('develop_raw', { id, params })

export type EditRecord = { recipe: string; updated: number }
export type EditVersion = { id: number; created: number }
export const getEdit = (id: number) => invoke<EditRecord | null>('get_edit', { id })
export const saveEditRecipe = (id: number, recipe: string) => invoke<number>('save_edit_recipe', { id, recipe })
export const saveWatermarkText = (bytes: ArrayBuffer) => invoke<string>('save_watermark_text', bytes)
export const putEditThumbnail = (id: number, bytes: ArrayBuffer) => invoke('put_edit_thumbnail', bytes, { headers: { id: String(id) } })
export const deleteEdit = (id: number) => invoke('delete_edit', { id })
export const listEditHistory = (id: number) => invoke<EditVersion[]>('list_edit_history', { id })
export const getEditVersion = (id: number, version: number) => invoke<string>('get_edit_version', { id, version })

export const addManualFace = (photoId: number, x: number, y: number, w: number, h: number, person: number | null) => invoke<number>('add_manual_face', { photoId, x, y, w, h, person })
export type CacheInfo = { files: number; bytes: number }
export const thumbCacheInfo = () => invoke<CacheInfo>('thumb_cache_info')
export const thumbCacheClear = () => invoke<CacheInfo>('thumb_cache_clear')
export const watchRoots = () => invoke<number>('watch_roots')
export type DropReport = { folders: number; files: number; added: number }
export const addDropped = (paths: string[]) => invoke<DropReport>('add_dropped', { paths })
export const qualityScan = () => invoke<{ done: number; failed: number }>('quality_scan')
export type MergeReport = { id: number; path: string; shifts: [number, number][] }
export type PanoReport = { id: number; path: string; width: number; height: number }
export const stitchPanorama = (ids: number[]) => invoke<PanoReport>('stitch_panorama', { ids })
export const mergePhotos = (ids: number[], mode: 'hdr' | 'focus') => invoke<MergeReport>('merge_photos', { ids, mode })
export const saveFilm = (dest: string, name: string, bytes: ArrayBuffer) => invoke<string>('save_film', bytes, { headers: { dest: encodeURIComponent(dest), name } })
export const saveBookPdf = (body: ArrayBuffer, dest: string, name: string, paper: string, landscape: boolean) =>
  invoke<string>('save_book_pdf', body, { headers: { dest: encodeURIComponent(dest), name, size: paper, landscape: landscape ? '1' : '0' } })
export const fillPlaces = () => invoke<number>('fill_places')
export type OrganizePlan = {
  moves: { id: number; name: string; from_dir: string; to_dir: string; rel: string; file_date: boolean }[]
  in_place: number
  skipped: [string, string][]
  file_dates: number
}
export type OrganizeReport = { batch: number; done: number; errors: string[] }
export const organizePlan = (ids: number[], dest: string, pattern: string) => invoke<OrganizePlan>('organize_plan', { ids, dest, pattern })
export const organizeApply = (ids: number[], dest: string, pattern: string) => invoke<OrganizeReport>('organize_apply', { ids, dest, pattern })
export const organizeLast = () => invoke<{ batch: number; count: number } | null>('organize_last')
export const organizeUndo = (batch: number) => invoke<OrganizeReport>('organize_undo', { batch })

export const readImage = (id: number) => invoke<ArrayBuffer>('read_image', { id })

/** Miniatura jako Blob (bajty przez IPC); wywołujący tworzy i zwalnia adres blob:. */
export async function thumbnailBlob(id: number) {
  return new Blob([await invoke<ArrayBuffer>('thumbnail_data', { id })], { type: 'image/jpeg' })
}
export async function faceBlob(id: number) {
  return new Blob([await invoke<ArrayBuffer>('face_crop', { id })], { type: 'image/jpeg' })
}

// ---- Rozpoznawanie twarzy (wszystko lokalnie) ----
export type FacesStatus = { enabled: boolean; models_ok: boolean; running: boolean; photos: number; scanned: number; faces: number; people: number; unassigned: number; rejected: number; autolearn: boolean; learned: number }
export type FacesProgress = { done: number; total: number; faces: number; finished: boolean; grouping?: boolean; stopped?: boolean; skipped?: number; error: string | null }
export type Person = { id: number; name: string | null; count: number; photos: number; cover: number | null; ignored: boolean; unsure: number }
/** Twarz w widoku osoby: `unsure` = program nie jest pewien przypisania (czeka na potwierdzenie). */
export type FaceCard = { face: number; photo: number; unsure: boolean; stack: number; taken: string | null; modified: number }
export const personFaceCards = (id: number) => invoke<FaceCard[]>('person_face_cards', { id })
export const confirmFaces = (ids: number[]) => invoke<number>('confirm_faces', { ids })
export const facesStatus = () => invoke<FacesStatus>('faces_status')
export const setFacesEnabled = (on: boolean) => invoke('set_faces_enabled', { on })
export const facesStart = () => invoke<boolean>('faces_start')
export const facesStop = () => invoke('faces_stop')
export const facesRegroup = () => invoke<boolean>('faces_regroup')
export const facesReanalyze = () => invoke<boolean>('faces_reanalyze')
export const facesDeleteAll = () => invoke('faces_delete_all')
export const listPeople = () => invoke<Person[]>('list_people')
export const personPhotos = (id: number) => invoke<number[]>('person_photos', { id })
export const personFaces = (id: number) => invoke<number[]>('person_faces', { id })
export const setPersonCover = (id: number, face: number) => invoke('set_person_cover', { id, face })
export const renamePerson = (id: number, name: string) => invoke('rename_person', { id, name })
export const mergePeople = (from: number, into: number, name: string | null = null) => invoke('merge_people', { from, into, name })
/** Podpowiedź łączenia: `id` i `other` to osoby, `score` podobieństwo (0-1), `conflict` = występują razem na jednym zdjęciu. */
export type MergeSuggestion = { id: number; other: number; score: number; conflict: boolean }
export const mergeSuggestions = (id: number | null) => invoke<MergeSuggestion[]>('merge_suggestions', { id })
/** „To nie ta osoba”: twarze osoby na wskazanych zdjęciach przestają do niej należeć (i nie wrócą przy grupowaniu). */
export const rejectPersonInPhotos = (person: number, photos: number[]) => invoke<number>('reject_person_in_photos', { person, photos })
/** Przenosi twarze osoby na wskazanych zdjęciach do innej osoby albo (to = null) do nowej. */
export const movePersonFaces = (person: number, photos: number[], to: number | null) => invoke<number>('move_person_faces', { person, photos, to })
export const moveFaces = (ids: number[], to: number | null) => invoke<number>('move_faces', { ids, to })
export type FaceBox = { face: number; person: number | null; rect: [number, number, number, number] }
export const photoFaceBoxes = (id: number) => invoke<FaceBox[]>('photo_face_boxes', { id })
export type SharedPhoto = { photo: number; face_a: number; face_b: number; rect_a: [number, number, number, number]; rect_b: [number, number, number, number] }
export const sharedPhotos = (a: number, b: number) => invoke<SharedPhoto[]>('shared_photos', { a, b })
export const unassignFaces = (ids: number[]) => invoke<number>('unassign_faces', { ids })
export const setFacesAutolearn = (on: boolean) => invoke('set_faces_autolearn', { on })
export const rejectFaces = (ids: number[]) => invoke<number>('reject_faces', { ids })
export const deletePerson = (id: number) => invoke<number>('delete_person', { id })
export const restoreRejectedFaces = () => invoke<number>('restore_rejected_faces')
export type PicasaName = { key: string; name: string; variants: string[]; faces: number; matched: number; existing: number | null }
export type PicasaScan = { folders: number; files: number; named: number; no_photo: number; no_face: number; unresolved: number; names: PicasaName[] }
export type PicasaReport = { imported: number; kept: number; conflicts: number; people_created: number }
export const picasaScan = () => invoke<PicasaScan>('picasa_scan')
export const picasaImport = (map: { key: string; to: string }[]) => invoke<PicasaReport>('picasa_import', { map })
export const splitPerson =(id: number) => invoke<number>('split_person', { id })
export const ignorePerson =(id: number, ignored: boolean) => invoke('ignore_person', { id, ignored })

export async function pickFile(title: string, extensions: string[], filterName = 'Kopia biblioteki FIBO') {
  const f = await open({ directory: false, multiple: false, title, filters: [{ name: filterName, extensions }] })
  return typeof f === 'string' ? f : null
}

export async function pickFolder(title = 'Wybierz folder ze zdjęciami') {
  const dir = await open({ directory: true, multiple: false, title })
  return typeof dir === 'string' ? dir : null
}

/* ===== Porządki na dysku (diskops): przenoszenie katalogów z weryfikacją SHA-256, Kosz, kwarantanna, dziennik ===== */
export type DriveKind = 'fixed' | 'removable' | 'network'
export type DriveInfo = { root: string; kind: DriveKind; total: number; free: number }
export type DiskAction = 'move' | 'trash' | 'delete'
export type DiskOp = { source: string; keeper: string; action: DiskAction }
export type DiskOptions = { destDir: string | null; afterMove: 'trash' | 'keep'; dryRun: boolean; confirm: string | null }
export type DiskCheck = { level: 'ok' | 'warn' | 'err'; title: string; text: string }
export type DiskPlan = { checks: DiskCheck[]; space: { need: number; free: number; margin: number; level: 'ok' | 'warn' | 'err' } | null; need: number; sourceKind: DriveKind | null; destKind: DriveKind | null }
export type DiskEvent = {
  phase: 'copy' | 'verify' | 'release' | 'offline' | 'done'
  item: number; items: number; leaf: string
  totalBytes: number; copied: number; verified: number; freed: number
  filesDone: number; filesTotal: number; rate: number; message: string
}
export type DiskResult = { source: string; dest: string | null; status: 'done' | 'skipped' | 'failed' | 'changed'; bytes: number; files: number; message: string }
export type DiskReport = { results: DiskResult[]; aborted: boolean; bytesDone: number; freed: number; dryRun: boolean; resumable?: boolean }
export const diskopsDrives = () => invoke<DriveInfo[]>('diskops_drives')
export const diskopsPlan = (ops: DiskOp[], options: DiskOptions) => invoke<DiskPlan>('diskops_plan', { ops, options })
/** Uruchamia w tle; zwraca ścieżkę dziennika. Postęp: zdarzenie `diskops-progress`, koniec: `diskops-done`. */
export const diskopsStart = (ops: DiskOp[], options: DiskOptions) => invoke<string>('diskops_start', { ops, options })
export const diskopsControl = (cmd: 'pause' | 'resume' | 'cancel') => invoke<void>('diskops_control', { cmd })

export type ScanGroup = { id: string; files: number; bytes: number; members: string[] }
export type ScanEvent = { phase: 'walk' | 'hash' | 'done'; dirs: number; files: number; done: number; total: number; current: string }
/** Szuka identycznych katalogów w wybranych dyskach i folderach bez dodawania ich do biblioteki. Postęp: `diskops-scan-progress`, wynik: `diskops-scan-done`. */
/** `keep`: grupy z poprzedniego wyniku, które zostają (przeskanowanie tylko zmienionych katalogów). */
export const diskopsScan = (roots: string[], keep?: ScanGroup[]) => invoke<void>('diskops_scan', { roots, keep: keep ?? null })
export const diskopsScanCancel = () => invoke<void>('diskops_scan_cancel')
/** Strumień wyników skanu (zdarzenie `diskops-scan-feed`): `prelim` to grupy wstępne (tylko podgląd), `resolved` to grupy potwierdzone sumami SHA-256 dla kandydata `id`, `drop` usuwa zagnieżdżone. */
export type ScanFeed = { kind: 'prelim' | 'resolved' | 'drop'; id: string; groups: ScanGroup[]; ids: string[] }
/** Które katalogi są jeszcze potrzebne trwającemu skanowi (nie wolno ich przenosić ani usuwać). */
export const diskopsBlocked = (paths: string[]) => invoke<string[]>('diskops_blocked', { paths })
/** Które katalogi już nie istnieją (np. po przeniesieniu). */
export const diskopsGone = (paths: string[]) => invoke<string[]>('diskops_gone', { paths })
type Res<T> = { Ok?: T; Err?: string }
/** Stan po stronie programu: skan i przenoszenie trwają niezależnie od widoku, więc po powrocie (lub przeładowaniu okna) interfejs pyta, co się dzieje. */
export type DiskState = { scanning: boolean; scanGroups?: ScanGroup[]; scanPrelim?: ScanGroup[]; scanPaused?: boolean; paused?: boolean; scanEvent: ScanEvent | null; scanDone: Res<ScanGroup[]> | null; running: boolean; opEvent: DiskEvent | null; opDone: Res<DiskReport> | null }
export const diskopsState = () => invoke<DiskState>('diskops_state')
export const diskopsAck = (kind: 'scan' | 'op') => invoke<void>('diskops_ack', { kind })

/** Pauza i wznowienie skanu (przerwanie: `diskopsScanCancel`). */
export const diskopsScanControl = (cmd: 'pause' | 'resume') => invoke<void>('diskops_scan_control', { cmd })

/* Zapis stanu na dysk: po wyłączeniu komputera lub programu pracę można wznowić. */
export type SessionInfo = { savedAt: number; stage: 'scan' | 'select' | 'run'; roots: string[]; groups: number; opsTotal: number; opsDone: number; bytesDone: number; missing: string[] }
export type ChangedDir = { path: string; status: 'missing' | 'changed' }
export type Resumed = { kind: 'scan' | 'select' | 'run'; roots: string[]; groups: ScanGroup[]; ui: unknown; changed: ChangedDir[]; journal: string }
/** Zapisuje wybory z interfejsu (zaznaczenia, kopie, które zostają, miejsce docelowe). */
export const diskopsSessionSave = (ui: unknown) => invoke<void>('diskops_session_save', { ui })
export const diskopsSessionInfo = () => invoke<SessionInfo | null>('diskops_session_info')
export const diskopsSessionResume = () => invoke<Resumed>('diskops_session_resume')
export const diskopsSessionDiscard = () => invoke<void>('diskops_session_discard')

/* Kwarantanna „_FIBO_do_usuniecia” (dyski bez Kosza) i raport tekstowy. */
export type QEntry = { path: string; name: string; bytes: number; files: number; orig: string | null; copy: string | null; copyExists: boolean }
export type QResult = { path: string; status: 'done' | 'refused' | 'failed'; message: string; bytes: number }
export const diskopsQuarantineList = (roots: string[]) => invoke<QEntry[]>('diskops_quarantine_list', { roots })
/** Kasuje tylko to, co ma zweryfikowaną (SHA-256) kopię docelową zapisaną w dzienniku. */
export const diskopsQuarantineEmpty = (paths: string[]) => invoke<QResult[]>('diskops_quarantine_empty', { paths })
export const diskopsReportSave = (text: string) => invoke<string>('diskops_report_save', { text })

/* ===== Katalogowanie zdjęć po miejscu i dacie (geo.rs): tylko odczyt, nic nie jest przenoszone ===== */
export type GeoDir = { path: string; n: number; kind: 'good' | 'bulk' | 'unknown'; why: string; excluded: boolean; first: string | null; last: string | null; place: string | null; lat: number | null; lon: number | null }
export type GeoCandidate = { path: string; name: string; score: number; have: number; fit: string }
export type GeoGroup = {
  id: number; name: string; place: string | null; n: number; videos: number; dups: number; days: number; first: string; last: string
  lat: number | null; lon: number | null; gps: number; tzMixed: boolean; weakDates: number; candidates: GeoCandidate[]
  bars: [number, number][]; sample: string[]; sources: string[]
}
export type GeoLeft = { screenshots: number; undated: number; fromName: number; badDate: number; home: number; small: number; homePlace: string | null; homeLat: number | null; homeLon: number | null }
export type GeoParams = { gapHours: number; radiusKm: number; minPhotos: number; homeKm: number; home: [number, number] | null }
export type GeoResult = { dirs: GeoDir[]; groups: GeoGroup[]; left: GeoLeft; params: GeoParams; files: number; videos: number; cloudOnly: number }
export type GeoProgress = { phase: 'list' | 'read' | 'group' | ''; done: number; total: number; current: string }
export type GeoState = { scanning: boolean; paused: boolean; progress: GeoProgress; hasResult: boolean }
export const geoScan = (roots: string[], params?: GeoParams) => invoke<void>('geo_scan', { roots, params: params ?? null })
export const geoControl = (cmd: 'pause' | 'resume' | 'cancel') => invoke<void>('geo_control', { cmd })
export const geoState = () => invoke<GeoState>('geo_state')
export const geoResult = () => invoke<GeoResult | null>('geo_result')
export const geoRegroup = (params: GeoParams) => invoke<GeoResult>('geo_regroup', { params })
export const geoSetExcluded = (paths: string[], excluded: boolean) => invoke<GeoResult>('geo_set_excluded', { paths, excluded })
export const geoMerge = (ids: number[]) => invoke<GeoResult>('geo_merge', { ids })
export const geoSplit = (id: number, at: number) => invoke<GeoResult>('geo_split', { id, at })
export const geoGroupFiles = (id: number, limit = 200) => invoke<string[]>('geo_group_files', { id, limit })

/* ===== Księga dysków i Mapa kopii (book.rs): stały spis dysków, kopie zdjęć na dyskach, strażnik ostatniej kopii ===== */
export type BookEvent = { phase: 'list' | 'read' | 'confirm' | 'save' | ''; disk: string; diskName: string; item: number; items: number; done: number; total: number; bytesDone: number; bytesTotal: number; current: string }
export type BookOutcome = {
  disk: string; diskName: string; status: 'done' | 'partial' | 'cancelled' | 'offline'; files: number; bytes: number; added: number; changed: number; unchanged: number
  cloud: number; unreadable: number; readErrors: number; unstable: number; removed: number; readBytes: number; skippedBytes: number; listSecs: number; readSecs: number; message: string
}
export type BookSummaryRun = { disks: BookOutcome[]; confirmed: number; confirmBytes: number; confirmSecs: number; recomputeSecs: number; totalSecs: number }
export type BookState = { scanning: boolean; paused: boolean; event: BookEvent | null; done: { Ok: BookSummaryRun } | { Err: string } | null; note: string | null }
export type BookDisk = {
  id: string; name: string; label: string; fs: string; total: number; mount: string; lastSeen: number; lastScan: number | null; complete: boolean
  files: number; bytes: number; checked: number; unchecked: number; cloud: number; uniqueFiles: number; uniqueBytes: number; unresolved: number; stats: string | null
  online: boolean; nowAt: string | null
}
export type BookConnected = { id: string; root: string; label: string; total: number; knownAs: string | null }
export type BookBucket = { groups: number; files: number; bytes: number }
export type BookMap = { single: BookBucket; oneDisk: BookBucket; multi: BookBucket; byDisks: number[]; unresolved: number; unchecked: number; uncheckedCloud: number; files: number; disks: number }
export type BookSingle = { disk: string; diskName: string; rel: string; size: number; mtime: number; similar: number }
export type BookFound = { disk: string; diskName: string; rel: string; size: number; mtime: number; photo: boolean; disks: number }
export type BookCopy = { disk: string; diskName: string; rel: string; size: number; mtime: number; confirmed: boolean }
export type GuardItem = { path: string; verdict: 'safe' | 'offline' | 'last' | 'unknown'; disks: number; note: string }
export type GuardReport = { safe: number; offline: number; last: number; unknown: number; items: GuardItem[] }
export const bookState = () => invoke<BookState>('book_state')
export const bookAck = () => invoke<void>('book_ack')
export const bookDisks = () => invoke<BookDisk[]>('book_disks')
export const bookConnected = () => invoke<BookConnected[]>('book_connected')
export const bookSummary = () => invoke<BookMap>('book_summary')
export const bookSingles = (disk: string | null, limit = 50, offset = 0) => invoke<BookSingle[]>('book_singles', { disk, limit, offset })
export const bookSearch = (query: string, disk: string | null, kind: 0 | 1 | 2, from: number | null, to: number | null, limit = 50, offset = 0) => invoke<BookFound[]>('book_search', { query, disk, kind, from, to, limit, offset })
export const bookCopies = (disk: string, rel: string) => invoke<BookCopy[]>('book_copies', { disk, rel })
export const bookRename = (disk: string, name: string) => invoke<void>('book_rename', { disk, name })
export const bookForget = (disk: string) => invoke<void>('book_forget', { disk })
export const bookReport = () => invoke<string>('book_report')
export const bookScan = (roots: string[], withSimilar = false) => invoke<void>('book_scan', { roots, withSimilar })
export const bookControl = (cmd: 'pause' | 'resume' | 'cancel') => invoke<void>('book_control', { cmd })
export const bookGuard = (paths: string[]) => invoke<GuardReport>('book_guard', { paths })

/* ===== Pełny porządek (pelny.rs): kreator etapy 1-4 (Dyski, Analiza, Decyzje, Plan z próbą na sucho). Niczego nie zmienia na dyskach. ===== */
export type PelnyRole = 'neutral' | 'good' | 'collect' | 'exclude'
export type PelnyKey = { disk: string; rel: string }
export type PelnyAnalysis = {
  disks: number; files: number; bytes: number; dupGroups: number; dupExtraFiles: number; dupExtraBytes: number
  singleFiles: number; singleBytes: number; unchecked: number; cloud: number; special: number; dirs: number
}
export type PelnyDecisions = {
  dirs: Record<string, { role: PelnyRole; name: string | null }>
  targetDisk: string | null; destRoot: string; dedupe: boolean; backupMode: 'full' | 'index'; backupDisk: string | null; trips?: boolean
  /** Odznaczone kroki: „dysk|ścieżka” pliku, który zostaje na miejscu. */
  skip?: string[]
  /** Własne nazwy proponowanych folderów: klucz = nazwa z propozycji programu. */
  folderNames?: Record<string, string>
}
export type PelnyViolation = { code: string; message: string; step: number | null }
export type PelnyPlan = {
  version: number; moves: number; dups: number; notes: string[]; backupFiles: number; backupBytes: number
  backupMode: 'full' | 'index'; backupDisk: string | null; violations: PelnyViolation[]
}
export type PelnyDry = {
  ok: number; skipped: number; blocked: number; violations: PelnyViolation[]; steps: { i: number; status: string; why: string }[]
  space: Record<string, [number, number | null]>; backupBytes: number; sidecars: number; warnings: string[]; canRun: boolean
}
export type PelnyView = {
  stage: number; disks: string[]; analysis: PelnyAnalysis | null; decisions: PelnyDecisions
  stale: { analysis: boolean; plan: boolean; dry: boolean }; plan: PelnyPlan | null; dry: PelnyDry | null; busy: boolean
}
export type PelnyDir = {
  disk: string; dir: string; files: number; bytes: number; withCopy: number; unique: number; unchecked: number; cloud: number; hint: string
  role: PelnyRole; name: string | null
}
export type PelnyCopyPlace = { disk: string; dir: string; files: number; bytes: number; quarantineHere: number; quarantineThere: number }
export type PelnyDirCopies = { filesWithCopy: number; places: PelnyCopyPlace[]; samples: { name: string; size: number; others: [string, string][] }[]; planKnown: boolean }
export const pelnyDirCopies = (disk: string, dir: string) => invoke<PelnyDirCopies>('pelny_dir_copies', { disk, dir })
export type PelnyStep = { i: number; kind: 'move' | 'dup'; src: PelnyKey; dst: PelnyKey | null; wit: PelnyKey | null; size: number; status: string; why: string }
export const pelnyState = () => invoke<PelnyView>('pelny_state')
export const pelnyStage = (stage: number) => invoke<PelnyView>('pelny_stage', { stage })
export const pelnyAnalyze = (disks: string[]) => invoke<PelnyView>('pelny_analyze', { disks })
export const pelnyDirs = (o: { query?: string; disk?: string; onlyCopies?: boolean; onlyDecided?: boolean; offset?: number; limit?: number }) =>
  invoke<{ total: number; rows: PelnyDir[] }>('pelny_dirs', o)
export const pelnySetDirs = (changes: { disk: string; dir: string; role: PelnyRole; name: string | null }[]) => invoke<PelnyView>('pelny_set_dirs', { changes })
export const pelnyApplyHints = () => invoke<PelnyView>('pelny_apply_hints')
export const pelnySetOptions = (options: { targetDisk: string | null; destRoot: string; dedupe: boolean; backupMode: 'full' | 'index'; backupDisk: string | null; trips?: boolean }) =>
  invoke<PelnyView>('pelny_set_options', { options })
export const pelnySetSkip = (files: [string, string][], skip: boolean) => invoke<PelnyView>('pelny_set_skip', { files, skip })
export type PelnyProposal = { auto: string; name: string; files: number; year: boolean; sample: string[] }
export const pelnyProposals = () => invoke<PelnyProposal[]>('pelny_proposals')
export const pelnySetFolderName = (auto: string, name: string | null) => invoke<PelnyView>('pelny_set_folder_name', { auto, name })
export const pelnyBuild = () => invoke<PelnyView>('pelny_build')
export const pelnySteps = (kind: string | null, offset = 0, limit = 50) => invoke<[number, PelnyStep[]]>('pelny_steps', { kind, offset, limit })
export const pelnyDryRun = () => invoke<PelnyView>('pelny_dry_run')
export const pelnyCancel = () => invoke<void>('pelny_cancel')
export const pelnyReport = () => invoke<string>('pelny_report')
export const pelnyReset = () => invoke<PelnyView>('pelny_reset')

export type PelnyBackupProgress = { phase: string; filesDone: number; filesTotal: number; bytesDone: number; bytesTotal: number; current: string }
export type PelnyBackupOutcome =
  | { kind: 'Done'; value: { copied: number; reused: number; skipped: PelnyKey[]; bytes: number } }
  | { kind: 'Halted'; value: string }
  | { kind: 'Cancelled' }
export type PelnyBackup = {
  running: boolean; paused: boolean; progress: PelnyBackupProgress | null; outcome: PelnyBackupOutcome | null; ready: boolean
  files: number; done: number; skipped: number; halted: string | null; batch: string | null; canStart: boolean; whyNot: string | null
}
export const pelnyBackupState = () => invoke<PelnyBackup>('pelny_backup_state')
export const pelnyBackupStart = () => invoke<PelnyBackup>('pelny_backup_start')
export const pelnyBackupControl = (cmd: 'pause' | 'resume' | 'cancel') => invoke<void>('pelny_backup_control', { cmd })

export type PelnyExecProgress = { phase: string; done: number; total: number; bytesDone: number; bytesTotal: number; current: string; batch: number }
export type PelnyExecOutcome =
  | { kind: 'Finished'; value: { done: number; skipped: number; renamed: number } }
  | { kind: 'Halted'; value: string }
  | { kind: 'Cancelled' }
  | { kind: 'Decision'; value: { step: number; what: string; detail: string } }
export type PelnyExec = {
  running: boolean; paused: boolean; progress: PelnyExecProgress | null; outcome: PelnyExecOutcome | null; canStart: boolean; whyNot: string | null
  total: number; done: number; skipped: number; undone: number; finished: boolean; decision: { step: number; what: string; detail: string } | null
  librarySkipped: number; verify: { checked: number; ok: number; problems: string[] } | null; undo: { restored: number; problems: string[] } | null
  skipReasons: [string, number][]
}
export const pelnyExecState = () => invoke<PelnyExec>('pelny_exec_state')
export const pelnyExecStart = () => invoke<PelnyExec>('pelny_exec_start')
export const pelnyExecControl = (cmd: 'pause' | 'resume' | 'cancel') => invoke<void>('pelny_exec_control', { cmd })
export const pelnyExecDecide = (what: string, answer: 'skip' | 'rename', all: boolean, step: number | null) => invoke<PelnyExec>('pelny_exec_decide', { what, answer, all, step })
export type PelnyEmptyRow = { disk: string; rel: string; path: string }
export type PelnySweep = { removed: number; skipped: string[] }
export const pelnyEmptyList = () => invoke<PelnyEmptyRow[]>('pelny_empty_list')
export const pelnyEmptyClean = (dirs: [string, string][]) => invoke<PelnySweep>('pelny_empty_clean', { dirs })
export const pelnyVerify = () => invoke<PelnyExec>('pelny_verify')
export const pelnyUndo = (only: number[] | null = null) => invoke<PelnyExec>('pelny_undo', { only })
