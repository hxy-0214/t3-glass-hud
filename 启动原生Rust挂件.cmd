@echo off
setlocal DisableDelayedExpansion
set "BIN=%USERPROFILE%\.t3-glass-hud\bin"
set "EXE=%BIN%\t3-glass-hud.exe"
set "STAMP=%BIN%\t3-glass-hud.sha256"
set "DIST=%~dp0rust\dist"
set "SHA_FILE=%DIST%\t3-glass-hud-win-x64.sha256"
set "SYNC_PS1=%DIST%\sync-native-hud.ps1"
set "NEED_SYNC=1"
if exist "%EXE%" if exist "%STAMP%" if exist "%SHA_FILE%" (
  set "EXPECTED_SHA="
  set "LOCAL_SHA="
  set /p EXPECTED_SHA=<"%SHA_FILE%"
  set /p LOCAL_SHA=<"%STAMP%"
  call :check_match
)
if "%NEED_SYNC%"=="1" (
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%SYNC_PS1%" -DistDir "%DIST%" -TargetBinDir "%BIN%"
  if errorlevel 1 (
    if "%~1"=="" pause
    exit /b 1
  )
)
if not exist "%EXE%" (
  echo Native binary not found: %EXE%
  if "%~1"=="" pause
  exit /b 1
)
if "%~1"=="" (
  start "" "%EXE%"
  exit /b 0
)
"%EXE%" %*
exit /b %ERRORLEVEL%
:check_match
if defined EXPECTED_SHA if /i "%EXPECTED_SHA%"=="%LOCAL_SHA%" set "NEED_SYNC=0"
exit /b 0
