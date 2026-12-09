# Wskazówki dla Claude

## GitHub Actions: oszczędnie (zasada dla wszystkich projektów Pawła)

Od 9.12.2026 GitHub Actions w repo prywatnych konta pmesznik jest zablokowane (wyczerpany darmowy limit, a Paweł nie płaci za GitHub). Repo prywatne budujemy na komputerze Pawła skryptem `scripts\wydaj.ps1`. To repo jest publiczne, a w repo publicznych standardowe runnery GitHuba są darmowe, więc Actions tu działa.

- Instalator buduje workflow `build.yml` po wypchnięciu taga vX.Y.Z (podpis aktualizacji kluczem z sekretów; kopia klucza na komputerze Pawła w `C:\Users\pmesz\.fibo-keys`). Testy działają na Windows, co w repo publicznym nic nie kosztuje.
- Nie przenoś tego repo do prywatnych bez zgody Pawła: wtedy każda kompilacja zacznie zużywać płatny limit.
- Nie dodawaj workflowów na macOS i nie zapisuj artefaktów przebiegu, jeśli plik i tak trafia do wydania.
- Wydania: aktualna wersja i 2 starsze jako zapas (sortowanie po published_at, nigdy po created_at).
- Żadnych płatnych pakietów ani budżetów GitHub.
