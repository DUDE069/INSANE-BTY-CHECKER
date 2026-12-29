@echo off
setlocal
title Battery Health Checker Launcher
cd /d "%~dp0"
set "EXE=%~dp0desktop-app\dist\BatteryHealthChecker-Updated.exe"
if not exist "%EXE%" (
  echo Battery Health Checker executable not found at:
  echo   %EXE%
  echo Run the portable build first.
  pause
  exit /b 1
)
start "" "%EXE%"
exit /b 0
