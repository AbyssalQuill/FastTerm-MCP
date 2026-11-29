<#
.SYNOPSIS
  Install FastTerm MCP (term MCP server + fastboot) for Claude Code, and optionally Codex, on Windows.

.DESCRIPTION
  Checks dependencies (optionally installs them with winget), builds the Rust server, copies FastTerm MCP to -InstallDir,
  registers the "fastterm" MCP server for all Claude Code sessions, adds two env settings and a
  CLAUDE.md block, keeps RTK from rewriting grep, and can wrap slow MCP servers with fastboot.
  With -Codex it also registers term in Codex and adds an AGENTS.md block.
  Every change is recorded so uninstall.ps1 can restore it.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\install.ps1

.EXAMPLE
  .\install.ps1 -InstallDeps -Codex -Fastboot windows,autocad
#>
[CmdletBinding()]
param(
  [string]$InstallDir = (Join-Path $env:USERPROFILE ".local\fastterm"),
  [switch]$InstallDeps,        # install missing tools with winget
  [string[]]$Fastboot = @(),   # MCP server names to wrap with fastboot
  [switch]$Codex,              # also set up Codex: register term, AGENTS.md block, fastboot wraps
  [switch]$NoClaudeMd,
  [switch]$NoAgentsMd,
  [switch]$NoSettings,
  [switch]$Force
)
$ErrorActionPreference = "Stop"
$src = $PSScriptRoot

function Find-Tool([string]$name) {
  $c = Get-Command $name -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($c) { return $c.Source } else { return $null }
}
function Update-SessionPath {
  $env:Path = [Environment]::GetEnvironmentVariable("Path", "Machine") + ";" + [Environment]::GetEnvironmentVariable("Path", "User")
}

Write-Host "FastTerm MCP installer" -ForegroundColor Cyan
if (-not $IsWindows -and $PSVersionTable.PSEdition -eq "Core" -and $null -ne $IsWindows) {
  throw "FastTerm MCP targets Windows (Git Bash + PowerShell)."
}

# 1. dependencies
$deps = @(
  @{ Name = "bun";  Id = "Oven-sh.Bun";              Required = $true;  Why = "runs setup and the optional fastboot proxy" },
  @{ Name = "cargo"; Id = "Rustlang.Rustup";         Required = $true;  Why = "builds the FastTerm Rust server" },
  @{ Name = "git";  Id = "Git.Git";                  Required = $true;  Why = "provides Git Bash" },
  @{ Name = "rg";   Id = "BurntSushi.ripgrep.MSVC";  Required = $false; Why = "system ripgrep for Claude Code's built-in search" },
  @{ Name = "pwsh"; Id = "Microsoft.PowerShell";     Required = $false; Why = "PowerShell 7 shell (falls back to Windows PowerShell)" },
  @{ Name = "rtk";  Id = "rtk-ai.rtk";               Required = $false; Why = "condenses command output (saves tokens)" }
)
$missing = @()
foreach ($d in $deps) {
  $path = Find-Tool $d.Name
  if (-not $path -and $InstallDeps) {
    if (-not (Find-Tool "winget")) { throw "winget not found; install the tools manually." }
    Write-Host ("  installing {0} ({1}) ..." -f $d.Name, $d.Id)
    winget install --id $d.Id -e --accept-source-agreements --accept-package-agreements --disable-interactivity | Out-Null
    Update-SessionPath
    $path = Find-Tool $d.Name
  }
  if ($path) { Write-Host ("  [ok]      {0,-5} {1}" -f $d.Name, $path) }
  elseif ($d.Required) { Write-Host ("  [missing] {0,-5} required: {1}" -f $d.Name, $d.Why) -ForegroundColor Red; $missing += $d }
  else { Write-Host ("  [skip]    {0,-5} optional: {1}" -f $d.Name, $d.Why) -ForegroundColor DarkYellow }
}
if ($missing.Count) {
  $ids = ($missing | ForEach-Object { $_.Id }) -join " "
  Write-Host "Install the missing tools and run again, or rerun with -InstallDeps (winget: $ids)." -ForegroundColor Red
  exit 1
}

# 2. build and copy files to a stable location
$manifest = Join-Path $src "term\Cargo.toml"
$target = Join-Path $src "term\target"
& cargo build --release --locked --manifest-path $manifest --target-dir $target
if ($LASTEXITCODE -ne 0) { throw "FastTerm Rust build failed (cargo exit $LASTEXITCODE)." }
$exe = Join-Path $target "release\fastterm-rust.exe"
$exeName = "fastterm.exe"
$dst = [IO.Path]::GetFullPath($InstallDir)
if ([IO.Path]::GetFullPath($src).TrimEnd('\') -ne $dst.TrimEnd('\')) {
  New-Item -ItemType Directory -Force -Path $dst | Out-Null
  robocopy $src $dst /E /XD cache node_modules .git target __pycache__ (Join-Path $src "term\bin") /XF install-state.json /NFL /NDL /NJH /NJS /NP | Out-Null
  if ($LASTEXITCODE -ge 8) { throw "copy to $dst failed (robocopy exit $LASTEXITCODE)" }
  Write-Host "  files copied to $dst"
}
$exeDir = Join-Path $dst "term\bin"
New-Item -ItemType Directory -Force -Path $exeDir | Out-Null
$installedExe = Join-Path $exeDir $exeName
# The executable keeps one fixed name. Windows will not overwrite an .exe that a running
# Claude Code or Codex session has open, but it does allow renaming it, so a busy copy moves to
# bin\old and keeps serving that session while new sessions start the new build.
$oldDir = Join-Path $exeDir "old"
function Remove-Unused([string]$pattern) {
  Get-ChildItem -LiteralPath $exeDir, $oldDir -Filter $pattern -File -ErrorAction SilentlyContinue |
    ForEach-Object { try { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction Stop } catch {} }
}
$newHash = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
$same = (Test-Path -LiteralPath $installedExe) -and
  ((Get-FileHash -LiteralPath $installedExe -Algorithm SHA256).Hash -eq $newHash)
if (-not $same) {
  if (Test-Path -LiteralPath $installedExe) {
    try { Remove-Item -LiteralPath $installedExe -Force -ErrorAction Stop }
    catch {
      New-Item -ItemType Directory -Force -Path $oldDir | Out-Null
      $stamp = Get-Date -Format "yyyyMMdd-HHmmss-fff"
      Move-Item -LiteralPath $installedExe -Destination (Join-Path $oldDir "fastterm-$stamp.exe")
    }
  }
  Copy-Item -LiteralPath $exe -Destination $installedExe
}
# Builds from before the fixed name (fastterm-rust-<hash>.exe) and moved copies whose session
# has ended; files still in use stay until a later install.
Remove-Unused "fastterm-*.exe"

# 3. configure Claude Code (and optionally fastboot)
$cfgArgs = @("install", "--term-exe", $exeName)
if ($Fastboot.Count) { $cfgArgs += @("--fastboot", ($Fastboot -join ",")) }
if ($Codex) { $cfgArgs += "--codex" }
if ($NoClaudeMd) { $cfgArgs += "--no-claude-md" }
if ($NoAgentsMd) { $cfgArgs += "--no-agents-md" }
if ($NoSettings) { $cfgArgs += "--no-settings" }
if ($Force) { $cfgArgs += "--force" }
& bun (Join-Path $dst "setup\configure.ts") @cfgArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if ($Fastboot.Count) {
  # Warm only what this install wrapped. Servers wrapped earlier already have their caches, and
  # warming them again just waits out their timeouts when they run elsewhere.
  Write-Host "  warming fastboot caches (first start of each server) ..."
  & bun (Join-Path $dst "fastboot\fbctl.ts") warm @Fastboot
}

Write-Host "FastTerm MCP installed. Open a new Claude Code (or Codex) session; fastterm starts with it." -ForegroundColor Green
