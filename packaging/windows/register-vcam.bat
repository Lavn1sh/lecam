@echo off
echo Registering LeCam Virtual Camera DLL...
regsvr32 /s "%~dp0lecam_vcam_win.dll"
if %errorlevel% neq 0 (
    echo Failed to register lecam_vcam_win.dll. Please right-click this script and choose "Run as administrator".
    pause
    exit /b %errorlevel%
)
echo LeCam Virtual Camera registered successfully! Restart OBS / Chrome / Discord to see it.
pause
