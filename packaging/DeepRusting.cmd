@echo off
rem DeepRusting launcher: keeps the app's data next to the exe instead of %USERPROFILE%\.drust
setlocal
cd /d "%~dp0"
set "DRUST_HOME=%~dp0data"
if not exist "%DRUST_HOME%" mkdir "%DRUST_HOME%"
start "" "%~dp0drust-desktop.exe"
endlocal
