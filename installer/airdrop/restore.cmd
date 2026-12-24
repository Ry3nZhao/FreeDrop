@echo off
rem FreeDrop - restore Windows Wi-Fi: runs restore.ps1 as administrator.
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "Start-Process powershell.exe -Verb RunAs -ArgumentList '-NoProfile -ExecutionPolicy Bypass -NoExit -File \"%~dp0restore.ps1\"'"
