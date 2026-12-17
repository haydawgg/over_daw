# Offline regression for the same gate used before installing ZIPs and executables.
$ErrorActionPreference = 'Stop'
$stage = Join-Path ([IO.Path]::GetTempPath()) ("overdaw-integrity-" + [Guid]::NewGuid())
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    $null = . "$PSScriptRoot/install-free-clap-plugins.ps1" -List -Destination $stage -ToolsDir $stage
    $path = Join-Path $stage 'fixture.bin'
    [IO.File]::WriteAllText($path, 'OverDAW fixture')
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash
    $plugin = [PSCustomObject]@{ sha256 = $null }
    $asset = @{ Name = 'fixture.bin'; Digest = $null }
    function Must-Reject($pattern) {
        try { Assert-Digest $plugin $asset $path }
        catch { if ($_.Exception.Message -match $pattern) { return }; throw }
        throw "Expected checksum check to reject: $pattern"
    }
    Must-Reject 'no published or pinned SHA-256'
    $asset.Digest = "sha256:$hash"
    Assert-Digest $plugin $asset $path
    $asset.Digest = $null
    $plugin.sha256 = [PSCustomObject]@{ 'fixture.bin' = $hash }
    Assert-Digest $plugin $asset $path
    $asset.Digest = 'sha256:' + ('0' * 64)
    Must-Reject 'checksum mismatch'
    Write-Host 'Plugin download verification passed.'
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
