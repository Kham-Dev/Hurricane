@echo off
setlocal
title Hurricane-v1.1.0 Safe Updater
echo.
echo  Hurricane-v1.1.0 Safe Updater (preserves saves, caches, mods, and .ini files)
echo.
set "SRC=%~dp0"
set "DST=%~1"
if "%DST%"=="" (
  if exist "%SRC%data" (
    echo  Already extracted inside your Hurricane folder -- cleaning stale defines and launching Hurricane.exe...
    if exist "%SRC%bin\shader-replace\shader-replace.defines" del /Q "%SRC%bin\shader-replace\shader-replace.defines" >nul 2>&1
    start "" "%SRC%Hurricane.exe"
    exit /b 0
  )
  set /p "DST=Paste your Hurricane (Larp) folder path and press Enter: "
)
set "DST=%DST:"=%"
if "%DST:~-1%"=="\" set "DST=%DST:~0,-1%"
if not exist "%DST%\Hurricane.exe" if not exist "%DST%\bin\larp-hurricane.exe" (
  echo  ERROR: Could not find Hurricane.exe or bin\larp-hurricane.exe in "%DST%".
  pause
  exit /b 1
)
taskkill /IM Hurricane.exe /F >nul 2>&1
taskkill /IM larp-hurricane.exe /F >nul 2>&1
taskkill /IM larp.pgo-gen.exe /F >nul 2>&1
taskkill /IM larp-khamcity.exe /F >nul 2>&1
taskkill /IM khamcity-larp.exe /F >nul 2>&1
timeout /t 1 /nobreak >nul
if exist "%SRC%Hurricane.exe" (
  copy /Y "%SRC%Hurricane.exe" "%DST%\Hurricane.exe" >nul || (echo  ERROR: Failed copying Hurricane.exe & pause & exit /b 1)
)
if exist "%SRC%bin\shader-replace" if exist "%DST%\bin\shader-replace" (
  for %%E in (dxil views interface cbvs srvs tsrvs tuavs) do (
    del /Q "%DST%\bin\shader-replace\*.%%E" >nul 2>&1
  )
  del /Q "%DST%\bin\shader-replace\shader-replace.defines" >nul 2>&1
  if exist "%SRC%bin\shader-replace\nvidia-od" if exist "%DST%\bin\shader-replace\nvidia-od" (
    del /Q "%DST%\bin\shader-replace\nvidia-od\*.dxil" >nul 2>&1
  )
  if exist "%DST%\bin\shader-replace\heap-2097152" rmdir /S /Q "%DST%\bin\shader-replace\heap-2097152" >nul 2>&1
  if exist "%DST%\bin\shader-replace\nvidia-float4" rmdir /S /Q "%DST%\bin\shader-replace\nvidia-float4" >nul 2>&1
)
if exist "%SRC%bin" (
  if exist "%DST%\bin\truekeys\truekeys.ini" (
    copy /Y "%DST%\bin\truekeys\truekeys.ini" "%DST%\bin\truekeys\truekeys.ini.pre-upd" >nul 2>&1
  )
  xcopy /E /I /Y /Q "%SRC%bin\*" "%DST%\bin\" >nul || (echo  ERROR: Failed copying bin\ & pause & exit /b 1)
  if exist "%DST%\bin\truekeys\truekeys.ini.pre-upd" (
    move /Y "%DST%\bin\truekeys\truekeys.ini.pre-upd" "%DST%\bin\truekeys\truekeys.ini" >nul 2>&1
  )
)
if exist "%SRC%locales" (
  xcopy /E /I /Y /Q "%SRC%locales\*" "%DST%\locales\" >nul || (echo  ERROR: Failed copying locales\ & pause & exit /b 1)
)
if exist "%SRC%Update-Hurricane.bat" (
  if /I not "%SRC%Update-Hurricane.bat"=="%DST%\Update-Hurricane.bat" (
    copy /Y "%SRC%Update-Hurricane.bat" "%DST%\Update-Hurricane.bat" >nul 2>&1
  )
)
echo  Update complete! Launching Hurricane.exe to refresh settings and verify files...
start "" "%DST%\Hurricane.exe"
exit /b 0
