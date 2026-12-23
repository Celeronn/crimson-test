@echo off
cd /d "%~dp0"
cargo build --release
if errorlevel 1 (
  echo Build failed. Send me a screenshot of the error.
) else (
  copy /y target\release\crimson-deck.exe CrimsonDeck.exe
  start "" CrimsonDeck.exe
)
pause
