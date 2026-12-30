@echo off
echo Unregistering LeCam Virtual Camera DLL...
regsvr32 /u /s "%~dp0lecam_vcam_win.dll"
if %errorlevel% neq 0 (
    echo Failed to unregister lecam_vcam_win.dll. Please right-click this script and choose "Run as administrator".
    pause
    exit /b %errorlevel%
)
echo LeCam Virtual Camera unregistered cleanly.
pause
