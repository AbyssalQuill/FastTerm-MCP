[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$OutputEncoding = [Text.UTF8Encoding]::new($false)
$ProgressPreference = 'SilentlyContinue'
if ($null -ne $PSStyle) { $PSStyle.OutputRendering = 'PlainText' }

$__ft_iso = ($env:FT_ISOLATED -eq '1')
Remove-Item Env:FT_ISOLATED -ErrorAction SilentlyContinue

filter __ft_emit { [Console]::Out.WriteLine([string]$_) }

# Persistent primary shell dot-sources each request; pooled batch workers invoke in a child scope.
while ($null -ne ($__ft_frame = [Console]::ReadLine())) {
    $__ft_fields = $__ft_frame.Split([char[]]' ', 3, [StringSplitOptions]::None)
    if ($__ft_fields.Count -ne 3) { continue }
    $__ft_marker = $__ft_fields[0]
    $global:LASTEXITCODE = 0
    $__ft_errors = $Error.Count
    $__ft_failed = $false
    try {
        if ($__ft_fields[1].Length -gt 0) {
            $__ft_path = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($__ft_fields[1]))
            Set-Location -LiteralPath $__ft_path -ErrorAction Stop
        }
        $__ft_text = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($__ft_fields[2]))
        if ($__ft_iso) {
            & ([ScriptBlock]::Create($__ft_text)) *>&1 |
                Microsoft.PowerShell.Utility\Out-String -Stream -Width 300 |
                __ft_emit
        } else {
            . ([ScriptBlock]::Create($__ft_text)) *>&1 |
                Microsoft.PowerShell.Utility\Out-String -Stream -Width 300 |
                __ft_emit
        }
    } catch {
        $__ft_failed = $true
        [Console]::Out.WriteLine(($_ | Microsoft.PowerShell.Utility\Out-String -Width 300))
    }
    $__ft_code = $global:LASTEXITCODE
    if ($__ft_code -eq 0 -and ($__ft_failed -or $Error.Count -gt $__ft_errors)) { $__ft_code = 1 }
    [Console]::Out.WriteLine()
    [Console]::Out.WriteLine("$($__ft_marker)$($__ft_code)_$($PWD.Path)__FT_END")
    [Console]::Out.Flush()
}
