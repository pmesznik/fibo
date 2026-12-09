@echo off
rem Dwuklik: buduje instalator (bez publikacji). Z publikacją: zbuduj-lokalnie.cmd publikuj
if /i "%1"=="publikuj" (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0zbuduj-lokalnie.ps1" -Publikuj
) else (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0zbuduj-lokalnie.ps1"
)
pause
