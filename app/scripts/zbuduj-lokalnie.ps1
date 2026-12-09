<#
 Buduje instalator FIBO na tym komputerze (zamiast GitHub Actions) i opcjonalnie wgrywa go do Wydania.
 Odtwarza kroki z .github/workflows/build.yml: npm ci -> modele -> tauri build bez podpisu -> podpis
 kluczem lokalnym -> latest.json -> (opcjonalnie) Wydanie na GitHubie, zostają 3 najnowsze.

 Użycie (PowerShell, z dowolnego miejsca):
   .\app\scripts\zbuduj-lokalnie.ps1              # tylko buduje i podpisuje
   .\app\scripts\zbuduj-lokalnie.ps1 -Publikuj    # dodatkowo tworzy/aktualizuje Wydanie (wymaga: gh auth login)
 Klucz podpisu: plik wskazany w TAURI_SIGNING_PRIVATE_KEY_PATH albo domyślnie %USERPROFILE%\.tauri\fibo.key
 Hasło klucza: zmienna TAURI_SIGNING_PRIVATE_KEY_PASSWORD albo zostaniesz zapytany.
#>
param(
  [switch]$Publikuj,
  [string]$Repo = 'pmesznik/fibo'
)
$ErrorActionPreference = 'Stop'
$app = Resolve-Path (Join-Path $PSScriptRoot '..')
Set-Location $app

function Wymagaj($cmd, $podpowiedz) {
  if (-not (Get-Command $cmd -ErrorAction SilentlyContinue)) { throw "Brak programu '$cmd'. $podpowiedz" }
}
function Krok($t) { Write-Host "`n=== $t ===" -ForegroundColor Cyan }
function Sprawdz($t) { if ($LASTEXITCODE -ne 0) { throw "Krok nie powiódł się: $t (kod $LASTEXITCODE)" } }

Krok 'Sprawdzanie narzędzi'
Wymagaj node 'Zainstaluj Node.js 22 LTS (nodejs.org).'
Wymagaj npm 'Zainstaluj Node.js 22 LTS.'
Wymagaj cargo 'Zainstaluj Rust (rustup.rs).'
Wymagaj git 'Zainstaluj Git for Windows.'
if ($Publikuj) { Wymagaj gh 'Zainstaluj GitHub CLI (cli.github.com) i uruchom: gh auth login' }

$keyPath = $env:TAURI_SIGNING_PRIVATE_KEY_PATH
if (-not $keyPath) { $keyPath = Join-Path $env:USERPROFILE '.tauri\fibo.key' }
if (-not (Test-Path $keyPath)) { throw "Nie znaleziono klucza podpisu: $keyPath. Zobacz BUDOWANIE_LOKALNE.md, część 'Klucz podpisu'." }

$version = (Get-Content 'src-tauri\tauri.conf.json' -Raw | ConvertFrom-Json).version
$tag = "v$version"
Write-Host "Wersja z tauri.conf.json: $version"

if ($Publikuj) {
  $branch = (git rev-parse --abbrev-ref HEAD).Trim()
  if ($branch -ne 'main') { throw "Publikować można tylko z gałęzi main (jesteś na '$branch')." }
  if (git status --porcelain) { throw 'Są niezapisane zmiany w repozytorium. Zatwierdź je lub cofnij przed publikacją.' }
  git fetch origin main; Sprawdz 'git fetch'
  $lokalny = (git rev-parse HEAD).Trim(); $zdalny = (git rev-parse origin/main).Trim()
  if ($lokalny -ne $zdalny) { throw 'Lokalny main różni się od origin/main. Uruchom: git pull (lub git push), potem spróbuj ponownie.' }
}

# Hasło klucza (nie zapisujemy go nigdzie)
if (-not $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD) {
  $sec = Read-Host 'Hasło do klucza podpisu (Enter, jeśli klucz bez hasła)' -AsSecureString
  $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = [Runtime.InteropServices.Marshal]::PtrToStringBSTR([Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec))
}

Krok 'Instalacja zależności (npm ci)'
npm ci --ignore-scripts; Sprawdz 'npm ci'

Krok 'Modele rozpoznawania twarzy'
node scripts/fetch-models.mjs; Sprawdz 'fetch-models'

# Budowanie bez klucza w środowisku, jak w workflow: kod zależności go nie widzi.
Krok 'Budowanie instalatora (to potrwa kilka-kilkanaście minut)'
$hasloTmp = $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
npx tauri build --config '{"bundle":{"createUpdaterArtifacts":false}}'; Sprawdz 'tauri build'

$dir = Join-Path $app 'src-tauri\target\release\bundle\nsis'
$exeName = "FIBO_${version}_x64-setup.exe"
$exe = Join-Path $dir $exeName
if (-not (Test-Path $exe)) { throw "Brak instalatora $exe" }

Krok 'Podpis aktualizacji'
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $hasloTmp
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content $keyPath -Raw
npx tauri signer sign $exe; Sprawdz 'tauri signer sign'
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
if (-not (Test-Path "$exe.sig") -or (Get-Item "$exe.sig").Length -eq 0) { throw 'Podpis nie powstał' }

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
  Krok 'Porządki: zostają 3 najnowsze wydania (tagi zostają)'
  $stare = gh api "repos/$Repo/releases?per_page=100" --jq '[.[] | select(.draft == false and .published_at != null)] | sort_by(.published_at) | reverse | .[3:][] | "\(.id) \(.tag_name)"'
  foreach ($w in $stare) {
    if (-not $w) { continue }
    $id, $t = $w -split ' '
    Write-Host "Usuwam stare wydanie $t"
    gh api -X DELETE "repos/$Repo/releases/$id" | Out-Null
  }
}

Krok 'GOTOWE'
Write-Host "Instalator: $exe"
Write-Host "Podpis:     $exe.sig"
Write-Host "latest.json: $(Join-Path $dir 'latest.json')"
if (-not $Publikuj) { Write-Host 'Nie publikowano. Aby wgrać do Wydania, uruchom ponownie z przełącznikiem -Publikuj.' }
