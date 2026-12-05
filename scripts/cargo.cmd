@echo off
rem DiskHash build wrapper.
rem Uses ONLY the portable toolchain under G:\DevWorkspace\.tooling (no system-wide installs).
setlocal
if not defined DISKHASH_TOOLING set "DISKHASH_TOOLING=G:\DevWorkspace\.tooling"
set "RUSTUP_HOME=%DISKHASH_TOOLING%\rustup"
set "CARGO_HOME=%DISKHASH_TOOLING%\cargo"
set "PATH=%CARGO_HOME%\bin;%PATH%"
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul 2>&1
if errorlevel 1 (
  echo [cargo.cmd] failed to initialize MSVC environment 1>&2
  exit /b 1
)
cargo %*
exit /b %ERRORLEVEL%
