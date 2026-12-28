@echo off
setlocal
set "PYTHONUTF8=1"
set "PYTHONIOENCODING=utf-8"
python.exe -B -u "%~dp0scripts\mirror_release.py" %*
set "result=%errorlevel%"
if "%~1"=="" pause
exit /b %result%
