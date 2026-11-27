<#
.SYNOPSIS
  Undo everything install.ps1 changed (recorded in install-state.json), optionally delete the files.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\uninstall.ps1 -RemoveFiles
#>
[CmdletBinding()]
param(
  [string]$InstallDir = (Join-Path $env:USERPROFILE ".local\fastterm"),
  [switch]$RemoveFiles
)
$ErrorActionPreference = "Stop"
$dir = [IO.Path]::GetFullPath($InstallDir)
$configure = Join-Path $dir "setup\configure.ts"
if (-not (Test-Path $configure)) { throw "No FastTerm MCP install found at $dir (pass -InstallDir)." }
if (-not (Get-Command bun -ErrorAction SilentlyContinue)) { throw "bun is required to uninstall." }

& bun $configure uninstall
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if ($RemoveFiles) {
  if (-not (Test-Path (Join-Path $dir "term\server.ts"))) { throw "Refusing to delete ${dir}: it does not look like a FastTerm MCP folder." }
  if ([IO.Path]::GetFullPath($PSScriptRoot).TrimEnd('\') -eq $dir.TrimEnd('\')) {
    Write-Host "Not deleting the folder this script runs from: $dir" -ForegroundColor DarkYellow
  } else {
    Remove-Item -Recurse -Force $dir
    Write-Host "Removed $dir"
  }
}
Write-Host "FastTerm MCP uninstalled. Open a new Claude Code session." -ForegroundColor Green
