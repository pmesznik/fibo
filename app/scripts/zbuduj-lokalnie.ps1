<#
 Buduje instalator FIBO na tym komputerze (zamiast GitHub Actions) i opcjonalnie wgrywa go do Wydania.
 Odtwarza kroki z .github/workflows/build.yml: npm ci -> modele -> tauri build bez podpisu -> podpis
 kluczem lokalnym -> latest.json -> (opcjonalnie) Wydanie na GitHubie, zostaja 3 najnowsze.

 Uzycie (PowerShell, z dowolnego miejsca):
   .\app\scripts\zbuduj-lokalnie.ps1              # tylko buduje i podpisuje
   .\app\scripts\zbuduj-lokalnie.ps1 -Publikuj    # dodatkowo tworzy/aktualizuje Wydanie (wymaga: gh auth login)
 Klucz podpisu: plik wskazany w TAURI_SIGNING_PRIVATE_KEY_PATH albo domyslnie %USERPROFILE%\.tauri\fibo.key
 Haslo klucza: zmienna TAURI_SIGNING_PRIVATE_KEY_PASSWORD albo zostaniesz zapytany.
#>
param(
  [switch]$Publikuj,
  [switch]$BezBudowania,   # instalator juz jest zbudowany: pomin budowanie, tylko podpisz / latest.json / publikuj
  [string]$Repo = 'pmesznik/fibo'
)
# Continue: w PowerShell 5.1 stderr programow zewnetrznych przy 'Stop' przerywa skrypt. Bledy sprawdzamy sami (Sprawdz).
$ErrorActionPreference = 'Continue'
$app = Resolve-Path (Join-Path $PSScriptRoot '..')
Set-Location $app

function Wymagaj($cmd, $podpowiedz) {
  if (-not (Get-Command $cmd -ErrorAction SilentlyContinue)) { throw "Brak programu '$cmd'. $podpowiedz" }
}
function Krok($t) { Write-Host "`n=== $t ===" -ForegroundColor Cyan }
function Sprawdz($t) { if ($LASTEXITCODE -ne 0) { throw "Krok nie powiodl sie: $t (kod $LASTEXITCODE)" } }

Krok 'Sprawdzanie narzedzi'
Wymagaj node 'Zainstaluj Node.js 22 LTS (nodejs.org).'
Wymagaj npm 'Zainstaluj Node.js 22 LTS.'
Wymagaj cargo 'Zainstaluj Rust (rustup.rs).'
Wymagaj git 'Zainstaluj Git for Windows.'
if ($Publikuj) { Wymagaj gh 'Zainstaluj GitHub CLI (cli.github.com) i uruchom: gh auth login' }

$keyPath = $env:TAURI_SIGNING_PRIVATE_KEY_PATH
if (-not $keyPath) { $keyPath = Join-Path $env:USERPROFILE '.tauri\fibo.key' }
if (-not (Test-Path $keyPath)) { throw "Nie znaleziono klucza podpisu: $keyPath. Zobacz BUDOWANIE_LOKALNE.md, czesc 'Klucz podpisu'." }

$version = (Get-Content 'src-tauri\tauri.conf.json' -Raw | ConvertFrom-Json).version
$tag = "v$version"
Write-Host "Wersja z tauri.conf.json: $version"

if ($Publikuj) {
  $branch = (git rev-parse --abbrev-ref HEAD).Trim()
  if ($branch -ne 'main') { throw "Publikowac mozna tylko z galezi main (jestes na '$branch')." }
  if (git status --porcelain) { throw 'Sa niezapisane zmiany w repozytorium. Zatwierdz je lub cofnij przed publikacja.' }
  git fetch origin main; Sprawdz 'git fetch'
  $lokalny = (git rev-parse HEAD).Trim(); $zdalny = (git rev-parse origin/main).Trim()
  if ($lokalny -ne $zdalny) { throw 'Lokalny main rozni sie od origin/main. Uruchom: git pull (lub git push), potem sprobuj ponownie.' }
}

# Haslo klucza (nie zapisujemy go nigdzie)
if (-not $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD) {
  $sec = Read-Host 'Haslo do klucza podpisu (Enter, jesli klucz bez hasla)' -AsSecureString
  $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = [Runtime.InteropServices.Marshal]::PtrToStringBSTR([Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec))
}

$hasloTmp = $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD
if ($BezBudowania) {
  Write-Host 'Pomijam budowanie (-BezBudowania), uzywam istniejacego instalatora.'
} else {
Krok 'Instalacja zaleznosci (npm ci)'
npm.cmd ci --ignore-scripts; Sprawdz 'npm ci'

Krok 'Modele rozpoznawania twarzy'
node scripts/fetch-models.mjs; Sprawdz 'fetch-models'

# Budowanie bez klucza w srodowisku, jak w workflow: kod zaleznosci go nie widzi.
Krok 'Budowanie instalatora (to potrwa kilka-kilkanascie minut)'
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY_PATH -ErrorAction SilentlyContinue
$cfg = Join-Path $env:TEMP 'fibo-bez-podpisu.json'
[IO.File]::WriteAllText($cfg, '{"bundle":{"createUpdaterArtifacts":false}}')
npx.cmd tauri build --config $cfg; Sprawdz 'tauri build'
}

$dir = Join-Path $app 'src-tauri\target\release\bundle\nsis'
$exeName = "FIBO_${version}_x64-setup.exe"
$exe = Join-Path $dir $exeName
if (-not (Test-Path $exe)) { throw "Brak instalatora $exe" }

Krok 'Podpis aktualizacji'
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $hasloTmp
# Tauri czyta klucz ze zmiennych TAURI_SIGNING_PRIVATE_KEY lub ..._PATH; dwie naraz sie wykluczaja, wiec zostaje tylko jedna.
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY_PATH -ErrorAction SilentlyContinue
$env:TAURI_SIGNING_PRIVATE_KEY = (Get-Content $keyPath -Raw).Trim()
npx.cmd tauri signer sign $exe; Sprawdz 'tauri signer sign'
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
if (-not (Test-Path "$exe.sig") -or (Get-Item "$exe.sig").Length -eq 0) { throw 'Podpis nie powstal' }

Krok 'latest.json'
if ($Publikuj) {
  $env:NOTES = (gh api -X POST "repos/$Repo/releases/generate-notes" -f tag_name=$tag --jq .body 2>$null) -join "`n"
}
node scripts/make-latest-json.mjs $Repo (Join-Path $dir 'latest.json'); Sprawdz 'make-latest-json'

if ($Publikuj) {
  Krok "Wydanie $tag na GitHubie"
  $pliki = @($exe, "$exe.sig", (Join-Path $dir 'latest.json'))
  gh release view $tag --repo $Repo *> $null
  if ($LASTEXITCODE -eq 0) {
    gh release upload $tag @pliki --clobber --repo $Repo; Sprawdz 'gh release upload'
  } else {
    gh release create $tag @pliki --repo $Repo --target main --title "FIBO $version" --generate-notes; Sprawdz 'gh release create'
  }
  Krok 'Porzadki: zostaja 3 najnowsze wydania (tagi zostaja)'
  $stare = gh api "repos/$Repo/releases?per_page=100" --jq '[.[] | select(.draft == false and .published_at != null)] | sort_by(.published_at) | reverse | .[3:][] | [.id, .tag_name] | @tsv'
  foreach ($w in $stare) {
    if (-not $w) { continue }
    $id, $t = $w -split "`t"
    Write-Host "Usuwam stare wydanie $t"
    gh api -X DELETE "repos/$Repo/releases/$id" | Out-Null
  }
}

Krok 'GOTOWE'
Write-Host "Instalator: $exe"
Write-Host "Podpis:     $exe.sig"
Write-Host "latest.json: $(Join-Path $dir 'latest.json')"
if (-not $Publikuj) { Write-Host 'Nie publikowano. Aby wgrac do Wydania, uruchom ponownie z przelacznikiem -Publikuj.' }
