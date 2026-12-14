@echo off
setlocal
set "PYTHON=%~dp0.venv\Scripts\python.exe"
if not exist "%PYTHON%" set "PYTHON=python"
"%PYTHON%" -B "%~dp0scripts\obsb.py" %*
exit /b %errorlevel%
