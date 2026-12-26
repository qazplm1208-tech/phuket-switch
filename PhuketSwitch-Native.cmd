@echo off
setlocal
set "BASE=%~dp0"
set "APP=%BASE%native\target\release\phuket-switch.exe"
if not exist "%APP%" set "APP=%BASE%native\target\x86_64-pc-windows-msvc\release\phuket-switch.exe"
if not exist "%APP%" set "APP=%BASE%.desktop\native\target\x86_64-pc-windows-msvc\release\phuket-switch.exe"
if not exist "%APP%" set "APP=%LOCALAPPDATA%\Programs\Phuket Switch Native\phuket-switch.exe"
if not exist "%APP%" (
    chcp 65001 >nul
    echo 请先安装原生版，或按照 native\README.md 构建 Rust 桌面程序。
    pause
    exit /b 1
)
if /i "%~1"=="--demo" (
    start "" "%APP%" --demo
) else if /i "%~1"=="--preview" (
    start "" "%APP%" --preview
) else (
    start "" "%APP%"
)
endlocal
