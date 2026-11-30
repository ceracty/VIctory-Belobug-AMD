@echo off
rem Abre o VIctory Launcher. Rode como usuario normal (nao como administrador).
cd /d "%~dp0"
powershell.exe -NoProfile -STA -ExecutionPolicy Bypass -File "%~dp0VIctory-Launcher.ps1"
if errorlevel 1 (
  echo.
  echo O launcher fechou com erro. Veja play\logs\launcher-error.txt
  pause
)
