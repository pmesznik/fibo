# Budowanie instalatora FIBO na własnym komputerze

Zamiast GitHub Actions (limit minut) instalator buduje się u Ciebie jednym skryptem. Repozytorium zostaje prywatne, wydania i autoaktualizacja działają tak samo jak dotąd.

> **Uwaga: skrypt powstał w chmurze i nie był uruchomiony na Windows.** Pierwsze uruchomienie może wymagać drobnej poprawki. Jeśli coś się wysypie, wklej mi komunikat błędu.

## 1. Co zainstalować (raz)

1. **Git for Windows**: https://git-scm.com/download/win (same "Dalej").
2. **Node.js 22 LTS**: https://nodejs.org
3. **Rust**: https://rustup.rs (pobierz `rustup-init.exe`, wybierz opcję 1). Przy instalacji poprosi o Visual Studio Build Tools, patrz punkt 4.
4. **Visual Studio Build Tools 2022**: https://visualstudio.microsoft.com/downloads/ (sekcja "Narzędzia do programu Visual Studio"). W instalatorze zaznacz **"Programowanie aplikacji klasycznych w języku C++"**. Windows 10/11 ma już WebView2, więc nic więcej nie trzeba.
5. **GitHub CLI (`gh`)**, potrzebny tylko do publikacji: https://cli.github.com. Potem raz w PowerShellu: `gh auth login` (GitHub.com, HTTPS, zaloguj przez przeglądarkę).

Po instalacji zamknij i otwórz PowerShell. Sprawdź: `node -v`, `cargo -V`, `git --version`.

## 2. Pobranie repozytorium (raz)

```powershell
cd $HOME
gh auth login          # jeśli jeszcze nie logowałeś się
gh repo clone pmesznik/fibo
cd fibo
```

(Bez `gh`: `git clone https://github.com/pmesznik/fibo.git`, zaloguje się okienko przeglądarki.) Później przed każdym budowaniem: `git pull`.

## 3. Klucz podpisu aktualizacji

To ten sam klucz prywatny, który dotąd był w GitHub jako sekret `TAURI_SIGNING_PRIVATE_KEY`. **Musi być ten sam**, bo klucz publiczny jest zapisany w programie (`pubkey` w `tauri.conf.json`). Inny klucz sprawi, że zainstalowane FIBO odrzuci aktualizację.

- Zapisz jego treść w pliku `C:\Users\<Ty>\.tauri\fibo.key` (utwórz folder `.tauri`). Najlepiej z kopii zapasowej, którą miałeś przy tworzeniu klucza (GitHub nie pokazuje wartości sekretów po zapisaniu).
- Jeśli kopii nie masz: da się wygenerować nowy klucz (`npx tauri signer generate -w $HOME\.tauri\fibo.key`), ale wtedy trzeba wpisać nowy klucz publiczny do `tauri.conf.json` i **wszyscy dotychczasowi użytkownicy, czyli Ty, muszą raz zainstalować FIBO ręcznie**. Daj znać, to przygotuję zmianę.
- Nie wrzucaj tego pliku do repozytorium ani do chmury. Hasło klucza skrypt zapyta przy każdym budowaniu (albo ustaw zmienną `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`).
- Inna ścieżka klucza: ustaw zmienną `TAURI_SIGNING_PRIVATE_KEY_PATH`.

## 4. Budowanie

Numer wersji jest w `app/src-tauri/tauri.conf.json`. Nową podbija się w repo: `cd app; node scripts/bump-version.mjs 0.4.91` (zwykle robię to w PR razem ze zmianą).

Z folderu `fibo`:

```powershell
.\app\scripts\zbuduj-lokalnie.ps1             # tylko zbuduj i podpisz
.\app\scripts\zbuduj-lokalnie.ps1 -Publikuj   # i wgraj do Wydania (tag vX.Y.Z, zostają 3 najnowsze)
.\app\scripts\zbuduj-lokalnie.ps1 -BezBudowania -Publikuj   # instalator już zbudowany: tylko podpisz i wgraj (bez ponownego budowania)
```

Albo dwuklik na `app\scripts\zbuduj-lokalnie.cmd` (dla publikacji uruchom z parametrem `publikuj`). Jeśli PowerShell zgłosi blokadę skryptów, użyj pliku `.cmd` (omija ją).

Pierwsze budowanie trwa długo (kilkanaście minut i kilka GB w `app\src-tauri\target`), kolejne są szybsze.

Publikacja działa tylko z czystego, aktualnego `main` (`git pull` wcześniej). Upload do Wydań nie zużywa minut Actions.

## 5. Gdzie jest wynik

`app\src-tauri\target\release\bundle\nsis\`:
- `FIBO_<wersja>_x64-setup.exe`, instalator,
- `...setup.exe.sig`, podpis,
- `latest.json`, plik dla autoaktualizacji.

Z `-Publikuj` te 3 pliki trafiają do Wydania na https://github.com/pmesznik/fibo/releases, a zainstalowane FIBO samo je znajdzie.

## Co jest niesprawdzone

- Skrypt nie był uruchomiony na Windows (powstał w chmurze, bez Windowsa). Logika jest przepisana z `.github/workflows/build.yml`.
- Nie sprawdzono, czy `tauri signer sign` przyjmie klucz podany jako treść pliku (tak robi workflow z sekretem, więc powinno), ani formatu pytania o hasło.
- Obsługa `gh release create/upload` i usuwania starych wydań nie była uruchomiona na prawdziwym repozytorium.
- Workflow `build.yml` nie został zmieniony i dalej działa (gdy odnowią się minuty).
