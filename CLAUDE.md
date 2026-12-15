# Wskazówki dla Claude

## Skille headroom i ponytail (zasada dla wszystkich projektów Pawła)

- **ponytail**: przy każdym zadaniu programistycznym (pisanie, poprawki, refaktoryzacja, przegląd kodu) użyj skilla `ponytail`: najmniejsza kompletna zmiana, bez kodu „na zapas”.
- **headroom**: zanim przeczytasz duży plik, log albo plik z danymi (długie specyfikacje, logi z budowania, duże JSON/CSV), użyj skilla `headroom` (albo `headroom:peek`) i czytaj tylko potrzebne fragmenty.
- Jeśli któregoś skilla nie ma w sesji, napisz o tym Pawłowi jednym zdaniem i pracuj według tych samych zasad.
- Nowy projekt Pawła: dodaj tę sekcję do jego CLAUDE.md od razu na start.

## GitHub Actions: oszczędnie (zasada dla wszystkich projektów Pawła)

Od 9.12.2026 GitHub Actions w repo prywatnych konta pmesznik jest zablokowane (wyczerpany darmowy limit, a Paweł nie płaci za GitHub). Repo prywatne budujemy na komputerze Pawła skryptem `scripts\wydaj.ps1`. To repo jest publiczne, a w repo publicznych standardowe runnery GitHuba są darmowe, więc Actions tu działa.

- Instalator buduje workflow `build.yml` po wypchnięciu taga vX.Y.Z (podpis aktualizacji kluczem z sekretów; kopia klucza na komputerze Pawła w `C:\Users\pmesz\.fibo-keys`). Testy działają na Windows, co w repo publicznym nic nie kosztuje.
- Nie przenoś tego repo do prywatnych bez zgody Pawła: wtedy każda kompilacja zacznie zużywać płatny limit.
- Nie dodawaj workflowów na macOS i nie zapisuj artefaktów przebiegu, jeśli plik i tak trafia do wydania.
- Wydania: aktualna wersja i 2 starsze jako zapas (sortowanie po published_at, nigdy po created_at).
- Żadnych płatnych pakietów ani budżetów GitHub.
