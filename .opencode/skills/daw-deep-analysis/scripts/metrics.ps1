<#
.SYNOPSIS
  Read-only codebase metrics for a daw-deep-analysis audit.
.DESCRIPTION
  Inventory (git state, LOC/files/tests per crate, largest files) plus
  lead-generation counts for the real-time thread audit: unsafe blocks,
  lock() calls, allocation-shaped calls, unwrap/expect, panic/todo markers.
  Counts are LEADS, not findings - each site must be traced to a reachable
  path before it is reported. Prints everything to stdout; paste the output
  into the report appendix.
.PARAMETER Root
  Repository root. Defaults to the repo root inferred from this script's
  location (.opencode/skills/daw-deep-analysis/scripts/metrics.ps1).
.EXAMPLE
  powershell -File .opencode/skills/daw-deep-analysis/scripts/metrics.ps1
#>
[CmdletBinding()]
param(
    [string]$Root
)

# $PSScriptRoot is empty in param defaults under Windows PowerShell 5.1,
# so resolve the repo root here: scripts/ -> daw-deep-analysis/ -> skills/ ->
# .opencode/ -> repo root.
if (-not $Root) {
    if ($PSScriptRoot) {
        $Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
    } else {
        $Root = (Get-Location).Path
    }
}

$ErrorActionPreference = 'Stop'
Push-Location $Root
try {
    $rsFiles = Get-ChildItem -Recurse -Include *.rs crates |
        Where-Object { $_.FullName -notmatch '\\target\\' }

    Write-Output "=== OverDAW metrics ==="
    Write-Output "Root: $Root"
    Write-Output "Date: $(Get-Date -Format 'yyyy-MM-dd HH:mm')"
    Write-Output ""

    Write-Output "--- Git ---"
    git log --oneline -15
    Write-Output "Status:"
    $status = git status --short
    if ($status) { $status } else { Write-Output "(clean)" }
    Write-Output ""

    Write-Output "--- Size & tests per crate ---"
    foreach ($crate in 'daw-core', 'daw-engine', 'daw-plugins', 'daw-ui', 'overdaw-clap') {
        $cs = $rsFiles | Where-Object { $_.FullName -match "\\$([regex]::Escape($crate))\\" }
        $loc = 0
        foreach ($f in $cs) { $loc += (Get-Content $f.FullName | Measure-Object -Line).Lines }
        $tests = (Select-String -Path $cs.FullName -Pattern '#\[test\]' -ErrorAction SilentlyContinue | Measure-Object).Count
        Write-Output ("{0,-14} files={1,-4} LOC={2,-7} #[test]={3}" -f $crate, $cs.Count, $loc, $tests)
    }
    Write-Output ""

    Write-Output "--- Largest files (top 15) ---"
    $rsFiles |
        ForEach-Object {
            [PSCustomObject]@{
                Lines = (Get-Content $_.FullName | Measure-Object -Line).Lines
                Path  = $_.FullName.Replace($PWD.Path + '\', '')
            }
        } |
        Sort-Object Lines -Descending | Select-Object -First 15 |
        ForEach-Object { Write-Output ("{0,6}  {1}" -f $_.Lines, $_.Path) }
    Write-Output ""

    $patterns = [ordered]@{
        'unsafe blocks'        = '\bunsafe\s*\{'
        'lock() calls'         = '\.lock\(\)'
        'Mutex/RwLock mentions' = 'Mutex|RwLock'
        'alloc-shaped calls'   = 'Box::new|Vec::new|to_string\(\)|String::from|\.clone\(\)|format!'
        'unwrap()'             = '\.unwrap\(\)'
        'expect()'             = '\.expect\('
        'panic/todo/unimplemented' = 'panic!|todo!|unimplemented!'
        'TODO/FIXME/XXX/HACK'  = 'TODO|FIXME|XXX|HACK'
    }

    foreach ($scope in @(
        @{ Name = 'ALL crates'; Files = $rsFiles }
        @{ Name = 'RT crates (daw-engine + daw-plugins)'; Files = ($rsFiles | Where-Object { $_.FullName -match '\\daw-engine\\|\\daw-plugins\\' }) }
    )) {
        Write-Output "--- Pattern counts: $($scope.Name) ---"
        $paths = $scope.Files.FullName
        foreach ($label in $patterns.Keys) {
            $n = (Select-String -Path $paths -Pattern $patterns[$label] -CaseSensitive -ErrorAction SilentlyContinue | Measure-Object).Count
            Write-Output ("{0,-28} {1}" -f $label, $n)
        }
        Write-Output ""
    }

    Write-Output "--- Lead sites in RT crates (unsafe / lock / panic-todo) ---"
    $rtPaths = ($rsFiles | Where-Object { $_.FullName -match '\\daw-engine\\|\\daw-plugins\\' }).FullName
    Select-String -Path $rtPaths -Pattern '\bunsafe\s*\{|\.lock\(\)|panic!|todo!|unimplemented!' |
        ForEach-Object { Write-Output ("{0}:{1}: {2}" -f $_.Path.Replace($PWD.Path + '\', ''), $_.LineNumber, $_.Line.Trim()) }
    Write-Output ""

    Write-Output "--- TODO/FIXME sites (all crates, case-sensitive) ---"
    Select-String -Path $rsFiles.FullName -Pattern 'TODO|FIXME|XXX|HACK' -CaseSensitive |
        ForEach-Object { Write-Output ("{0}:{1}: {2}" -f $_.Path.Replace($PWD.Path + '\', ''), $_.LineNumber, $_.Line.Trim()) }
}
finally {
    Pop-Location
}
