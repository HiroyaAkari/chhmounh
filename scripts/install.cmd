@echo off
REM install.cmd — one-line bootstrap for the Chhmounh_V1 Windows installer.
REM HKCU-only; no admin prompt needed.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1"
pause
