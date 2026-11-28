@echo off
setlocal EnableExtensions
pushd "%~dp0.." || exit /b 1
set "ROOT=%CD%"
set "CARGO_TARGET_DIR=%ROOT%\.build\windows"
set "OUTPUT=%ROOT%\package\windows"
set "BUNDLE_DIR=%CARGO_TARGET_DIR%\release\bundle"

rem Clean only the output locations dedicated to this packaging script.
if exist "%OUTPUT%\" rmdir /s /q "%OUTPUT%"
if exist "%OUTPUT%\" goto :fail
if exist "%BUNDLE_DIR%\" rmdir /s /q "%BUNDLE_DIR%"
if exist "%BUNDLE_DIR%\" goto :fail
mkdir "%OUTPUT%" || goto :fail

call npm.cmd ci || goto :fail
call npm.cmd run tauri -- build --bundles nsis || goto :fail
if not exist "%BUNDLE_DIR%\nsis\*.exe" goto :fail
copy /y "%BUNDLE_DIR%\nsis\*.exe" "%OUTPUT%\" >nul || goto :fail
echo Packages: "%OUTPUT%"
popd
exit /b 0

:fail
echo Packaging failed. See the error above. 1>&2
popd
exit /b 1
