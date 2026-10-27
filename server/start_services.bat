@echo off
setlocal

where node >nul 2>nul
if errorlevel 1 (
  echo Node.js was not found. Install Node.js 24 or newer.
  if not defined BATTLECAT_NO_PAUSE pause
  exit /b 1
)
set "BATTLECAT_PREPARE=%~dp0prepare-services.cjs"
set "BATTLECAT_SUPERVISOR=%~dp0start_services.cjs"
if exist "%~dp0internal\supervisor.cjs" (
  set "BATTLECAT_PREPARE=%~dp0internal\prepare-services.cjs"
  set "BATTLECAT_SUPERVISOR=%~dp0internal\supervisor.cjs"
)
node "%BATTLECAT_PREPARE%" "%~dp0."
if errorlevel 1 goto failed
node "%BATTLECAT_SUPERVISOR%" "%~dp0."
if errorlevel 1 goto failed
exit /b 0
:failed
echo Startup failed. See the error above and the logs folder.
if not defined BATTLECAT_NO_PAUSE pause
exit /b 1
