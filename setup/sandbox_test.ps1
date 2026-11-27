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

& (Join-Path $root "install.ps1") -InstallDir $inst -Fastboot $Fastboot -Codex
if ($LASTEXITCODE) { throw "install failed" }

$cj = Get-Content (Join-Path $sb ".claude.json") -Raw | ConvertFrom-Json
$checks = [ordered]@{
  "fastterm registered"      = ($cj.mcpServers.fastterm.args[0] -replace '\\', '/') -eq (($inst -replace '\\', '/') + "/term/server.ts")
  "state file written"   = Test-Path (Join-Path $inst "install-state.json")
  "CLAUDE.md block"      = (Get-Content (Join-Path $sb ".claude\CLAUDE.md") -Raw) -match "fastterm:start"
  "settings env"         = ((Get-Content (Join-Path $sb ".claude\settings.json") -Raw | ConvertFrom-Json).env.MCP_SERVER_CONNECTION_BATCH_SIZE) -eq "16"
}
foreach ($n in $Fastboot) { $checks["fastboot wraps $n"] = ($cj.mcpServers.$n.args[0] -replace '\\', '/') -like "*/fastboot/fastboot.ts" }
if ($CodexToml) {
  $toml = Get-Content (Join-Path $sb ".codex\config.toml") -Raw
  $checks["codex fastterm"] = $toml -match '(?m)^\[mcp_servers.fastterm]' -and $toml.Contains((($inst -replace '\\', '/') + "/term/server.ts"))
  $checks["codex AGENTS.md block"] = (Get-Content (Join-Path $sb ".codex\AGENTS.md") -Raw) -match "start -->"
}
$checks.GetEnumerator() | ForEach-Object { Write-Host ("  {0,-22} {1}" -f $_.Key, $(if ($_.Value) { "ok" } else { "FAIL" })) }

& bun (Join-Path $inst "term\test_client.ts") $root | Select-String "^tools|sequential" | ForEach-Object { "  " + $_ }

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
Remove-Item Env:FASTTERM_HOME, Env:FASTTERM_APPDATA
if ($same -and -not ($checks.Values -contains $false)) { Remove-Item -Recurse -Force $sb; Write-Host "PASS" -ForegroundColor Green }
else { Write-Host "FAIL (sandbox kept at $sb)" -ForegroundColor Red; exit 1 }
