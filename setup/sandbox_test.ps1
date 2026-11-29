<#
.SYNOPSIS
  End-to-end test of install.ps1 / uninstall.ps1 against a throwaway sandbox profile.
  Copies the given config files into a temp folder, installs, checks, uninstalls, and verifies
  that every file is back to its original content. Your real configs are never touched.

.EXAMPLE
  .\setup\sandbox_test.ps1 -ClaudeJson $HOME\.claude.json -Settings $HOME\.claude\settings.json `
      -ClaudeMd $HOME\.claude\CLAUDE.md -CodexToml $HOME\.codex\config.toml -Fastboot windows
#>
param(
  [string]$ClaudeJson, [string]$Settings, [string]$ClaudeMd, [string]$CodexToml, [string]$AgentsMd, [string]$RtkToml,
  [string[]]$Fastboot = @()
)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$sb = Join-Path ([IO.Path]::GetTempPath()) ("fastterm-sandbox-" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
$files = [ordered]@{
  ".claude.json" = $ClaudeJson; ".claude\settings.json" = $Settings; ".claude\CLAUDE.md" = $ClaudeMd
  ".codex\config.toml" = $CodexToml; ".codex\AGENTS.md" = $AgentsMd; "appdata\rtk\config.toml" = $RtkToml
}
foreach ($k in $files.Keys) {
  $to = Join-Path $sb $k
  New-Item -ItemType Directory -Force -Path (Split-Path $to) | Out-Null
  if ($files[$k]) { Copy-Item $files[$k] $to }
}
$orig = @{}; foreach ($k in $files.Keys) { $p = Join-Path $sb $k; if (Test-Path $p) { $orig[$k] = [IO.File]::ReadAllText($p) } }
$env:FASTTERM_HOME = $sb; $env:FASTTERM_APPDATA = Join-Path $sb "appdata"
$inst = Join-Path $sb "install"
Write-Host "sandbox: $sb"
# The sandbox redirect must not outlive this script: in a persistent shell a leftover
# FASTTERM_HOME would send the next real install into the sandbox.
try {

& (Join-Path $root "install.ps1") -InstallDir $inst -Fastboot $Fastboot -Codex
if ($LASTEXITCODE) { throw "install failed" }

$cj = Get-Content (Join-Path $sb ".claude.json") -Raw | ConvertFrom-Json
$termExe = $cj.mcpServers.fastterm.command -replace '\\', '/'
$termDir = ($inst -replace '\\', '/') + "/term/bin"
$checks = [ordered]@{
  "fastterm registered"  = ($termExe -eq "$termDir/fastterm.exe") -and (Test-Path -LiteralPath $termExe) -and ($cj.mcpServers.fastterm.args.Count -eq 0)
  "state file written"   = Test-Path (Join-Path $inst "install-state.json")
  "CLAUDE.md block"      = (Get-Content (Join-Path $sb ".claude\CLAUDE.md") -Raw) -match "fastterm:start"
  "settings env"         = ((Get-Content (Join-Path $sb ".claude\settings.json") -Raw | ConvertFrom-Json).env.MCP_SERVER_CONNECTION_BATCH_SIZE) -eq "16"
}
foreach ($n in $Fastboot) { $checks["fastboot wraps $n"] = ($cj.mcpServers.$n.args[0] -replace '\\', '/') -like "*/fastboot/fastboot.ts" }
if ($CodexToml) {
  $toml = Get-Content (Join-Path $sb ".codex\config.toml") -Raw
  $checks["codex fastterm"] = $toml -match '(?m)^\[mcp_servers.fastterm]' -and $toml.Contains($termExe)
  $checks["codex AGENTS.md block"] = (Get-Content (Join-Path $sb ".codex\AGENTS.md") -Raw) -match "start -->"
}
$checks.GetEnumerator() | ForEach-Object { Write-Host ("  {0,-22} {1}" -f $_.Key, $(if ($_.Value) { "ok" } else { "FAIL" })) }

& python (Join-Path $inst "term\verify.py") --exe $termExe
$checks["Rust MCP verification"] = $LASTEXITCODE -eq 0

$resolvedSandbox = (Resolve-Path -LiteralPath $sb).ProviderPath
$resolvedInstall = (Resolve-Path -LiteralPath $inst).ProviderPath
$tempParent = (Resolve-Path -LiteralPath ([IO.Path]::GetTempPath())).ProviderPath.TrimEnd('\')
if ((Split-Path -Parent $resolvedSandbox) -ne $tempParent -or (Split-Path -Leaf $resolvedSandbox) -notlike "fastterm-sandbox-*" -or $resolvedInstall -ne (Join-Path $resolvedSandbox "install")) {
  throw "Refusing cleanup outside the generated FastTerm test sandbox."
}
& (Join-Path $root "uninstall.ps1") -InstallDir $inst -RemoveFiles
$same = $true
foreach ($k in $orig.Keys) {
  $p = Join-Path $sb $k
  $now = if (Test-Path $p) { [IO.File]::ReadAllText($p) } else { $null }
  $eq = $now -eq $orig[$k]
  if (-not $eq -and $k -like "*.json") { $eq = ((ConvertFrom-Json $now | ConvertTo-Json -Depth 50 -Compress) -eq (ConvertFrom-Json $orig[$k] | ConvertTo-Json -Depth 50 -Compress)) }
  Write-Host ("  restored {0,-26} {1}" -f $k, $(if ($eq) { "identical" } else { "DIFFERENT" }))
  if (-not $eq) { $same = $false }
}
} finally {
  Remove-Item Env:FASTTERM_HOME, Env:FASTTERM_APPDATA -ErrorAction SilentlyContinue
}
if ($same -and -not ($checks.Values -contains $false)) { Remove-Item -LiteralPath $resolvedSandbox -Recurse -Force; Write-Host "PASS" -ForegroundColor Green }
else { Write-Host "FAIL (sandbox kept at $sb)" -ForegroundColor Red; exit 1 }
