$ErrorActionPreference = 'Stop'
$src = [IO.Path]::GetFullPath($env:SP_SRC).TrimEnd('\') + '\'
$dest = [IO.Path]::GetFullPath($env:SP_DEST).TrimEnd('\') + '\'
$work = $env:SP_WORK
$report = Join-Path (Split-Path -Parent $work) 'last-error.txt'
$failed = $false
$changes = New-Object System.Collections.ArrayList
$lock = $null
function Assert-RegularPath([string]$path) {
    if (([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Unexpected link at $path"
    }
}
function Get-Digest([string]$path) {
    (Get-FileHash -LiteralPath $path -Algorithm SHA256 -ErrorAction Stop).Hash
}
try {
    if ($env:SP_PARENT) {
        $parent = Get-Process -Id $env:SP_PARENT -ErrorAction SilentlyContinue
        if ($parent -and !$parent.WaitForExit(60000)) { throw 'Launcher still running' }
        if (Get-Process -Name vodka -ErrorAction SilentlyContinue) { throw 'Game still running' }
    }
    $lock = [IO.File]::Open((Join-Path (Split-Path -Parent $work) 'install.lock'),'OpenOrCreate','ReadWrite','None')
    Assert-RegularPath $dest
    Assert-RegularPath $src
    $files = Get-ChildItem -LiteralPath $src -Recurse -Force -File | Sort-Object FullName
    if (!$files) { throw 'Empty update' }
    $plan = foreach ($file in $files) {
        Assert-RegularPath $file.FullName
        $relative = $file.FullName.Substring($src.Length)
        $target = [IO.Path]::GetFullPath($dest + $relative)
        if (!$target.StartsWith($dest, [StringComparison]::OrdinalIgnoreCase)) { throw 'Invalid destination' }
        $folder = [IO.Path]::GetDirectoryName($target)
        while ($folder.Length -ge $dest.Length) {
            if ([IO.Directory]::Exists($folder)) { Assert-RegularPath $folder }
            if ([IO.File]::Exists($folder)) { throw "Expected folder at $folder" }
            $folder = [IO.Path]::GetDirectoryName($folder)
        }
        $backup = Join-Path (Join-Path $work 'backup') $relative
        $old = [IO.File]::Exists($target)
        if ($old) {
            Assert-RegularPath $target
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($backup))
            [IO.File]::Copy($target, $backup)
            if ((Get-Digest $backup) -ne (Get-Digest $target)) { throw "Invalid backup $relative" }
        }
        [pscustomobject]@{Source=$file.FullName; Target=$target; Backup=$backup; Old=$old; Digest=(Get-Digest $file.FullName)}
    }
    foreach ($item in $plan) {
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($item.Target))
        [void]$changes.Add($item)
        [IO.File]::Copy($item.Source, $item.Target, $item.Old)
        if ((Get-Digest $item.Target) -ne $item.Digest) { throw "Copy failed $($item.Target)" }
    }
    [IO.File]::WriteAllText($report, '')
    if ($env:SP_PARENT) {
        Start-Process -FilePath ($dest+'SandyPascal.exe') -WorkingDirectory $dest
    }
} catch {
    $failed = $true
    $reason = $_.Exception.Message
    for ($i=$changes.Count-1; $i -ge 0; $i--) {
        $item=$changes[$i]
        try {
            if ($item.Old) {
                $original = Get-Digest $item.Backup
                if (![IO.File]::Exists($item.Target) -or (Get-Digest $item.Target) -ne $original) {
                    [IO.File]::Copy($item.Backup,$item.Target,$true)
                    if ((Get-Digest $item.Target) -ne $original) { throw 'Restore verification failed' }
                }
            } elseif ([IO.File]::Exists($item.Target)) {
                [IO.File]::Move($item.Target, $item.Target + '.failed-' + [Guid]::NewGuid().ToString('N'))
            }
        } catch { $reason += " | Restore failed for $($item.Target) - $($_.Exception.Message)" }
    }
    [IO.File]::WriteAllText($report,"$reason | $work")
} finally {
    if ($lock) { $lock.Dispose() }
}
if ($failed) { exit 1 }
