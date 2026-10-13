@echo off
setlocal
call "%~dp0server\start_services.bat"
exit /b %errorlevel%
