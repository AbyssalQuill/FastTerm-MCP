[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$OutputEncoding = [Text.UTF8Encoding]::new($false)
$ProgressPreference = 'SilentlyContinue'
if ($null -ne $PSStyle) { $PSStyle.OutputRendering = 'PlainText' }

# Dot-source each request so shell state persists in this scope.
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
        . ([ScriptBlock]::Create($__ft_text)) 2>&1 |
            Microsoft.PowerShell.Utility\Out-String -Stream -Width 300 |
            Microsoft.PowerShell.Core\ForEach-Object { [Console]::Out.WriteLine([string]$_) }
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
