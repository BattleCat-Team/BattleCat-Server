@echo off
rem Builds the server (Node dependencies, game server and panel from BattleCat.sln, TLS certificates)
rem and packages it in output\server, the folder to ship.
setlocal EnableExtensions
cd /d "%~dp0"

where cargo >nul 2>nul || (echo Rust is missing: install it from https://rustup.rs with the MSVC toolchain. & goto failed)
where node >nul 2>nul || (echo Node.js 24 or newer is missing. & goto failed)

set "PY="
for %%P in ("py -3" "python" "python3") do if not defined PY (
  %%~P -c "import sys; raise SystemExit(0 if sys.version_info >= (3, 11) else 1)" >nul 2>nul && set "PY=%%~P"
)
if not defined PY (echo Python 3.11 or newer is missing. & goto failed)

set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if not exist "%VSWHERE%" (echo Install Visual Studio 2026 with "Desktop development with C++". & goto failed)
set "MSBUILD="
for /f "usebackq delims=" %%M in (`"%VSWHERE%" -latest -products * -requires Microsoft.Component.MSBuild Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find MSBuild\**\Bin\MSBuild.exe`) do if not defined MSBUILD set "MSBUILD=%%M"
if not defined MSBUILD (echo Visual Studio is missing "Desktop development with C++" ^(MSVC and link.exe^). & goto failed)

node server\prepare-services.cjs || goto failed

%PY% -c "import cryptography" >nul 2>nul || (
  echo Installing the certificate dependency...
  %PY% -m pip install -r tools\requirements.txt || goto failed
)

echo Building BattleCat.sln (Release ^| x64)...
"%MSBUILD%" BattleCat.sln /m /nologo /verbosity:minimal /t:Build /p:Configuration=Release /p:Platform=x64
if errorlevel 1 goto failed

rem insecure (self-signed, the default) or own-ca, as BATTLECAT_TLS chooses.
set "TLS=insecure"
if /i "%BATTLECAT_TLS%"=="own-ca" set "TLS=own-ca"
%PY% tools\provision-certificates.py --mode %TLS% || goto failed
%PY% tools\package_server.py --mode %TLS% || goto failed

echo.
echo Ready: output\server is the server to ship; start it with its Start-Server.bat or BattleCatPanel.exe.
if not defined BATTLECAT_NO_PAUSE pause
exit /b 0

:failed
echo.
echo Build failed. See the error above.
if not defined BATTLECAT_NO_PAUSE pause
exit /b 1
