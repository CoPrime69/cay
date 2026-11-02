@echo off
rem cay.exe is a windowed program, so `start /wait` is what keeps this window waiting for it.
start /wait "" "%~dp0cay.exe" doctor --fetch-models
echo.
pause
