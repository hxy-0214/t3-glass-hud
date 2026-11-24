@echo off
setlocal DisableDelayedExpansion
set "PYARGS="
set "PYEXE=C:\Python313\python.exe"
if exist "%PYEXE%" goto run
set "PYEXE=%USERPROFILE%\.cache\codex-runtimes\codex-primary-runtime\dependencies\python\python.exe"
if exist "%PYEXE%" goto run
set "PYEXE=python.exe"
py.exe -3 -c "import sys; sys.exit(sys.version_info < (3, 11))" >nul 2>&1
if errorlevel 1 goto run
set "PYEXE=py.exe"
set "PYARGS=-3"
:run
"%PYEXE%" %PYARGS% -B -X utf8 "%~dp0server.py" start
set "LAUNCH_EXIT=%ERRORLEVEL%"
if not "%LAUNCH_EXIT%"=="0" pause
exit /b %LAUNCH_EXIT%
