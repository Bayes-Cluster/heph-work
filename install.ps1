#
# Heph Work Server installer for Windows
# Usage:
#   irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
#   .\install.ps1 -Version v0.5.0
#

param(
    [string]$Version = "",
    [string]$InstallDir = "",
    [switch]$NoCleanup
)

$ErrorActionPreference = "Stop"
$Repo = "Bayes-Cluster/heph-work"
$Artifact = "heph-work-server-windows-x64"

# Use a dedicated server directory to protect the desktop app's sidecars and web assets.
$DefaultDir = Join-Path $env:LOCALAPPDATA "heph-work-server"
if (-not $InstallDir) {
    $InstallDir = $DefaultDir
}
# Absolute, from where PowerShell is — as its own file commands read a
# relative path — not from the process's directory, which .NET's path
# functions use and which PowerShell does not move.
$InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)
if (Test-Path -LiteralPath (Join-Path $InstallDir "heph-work.exe") -PathType Leaf) {
    Write-Error "$InstallDir holds the Heph Work desktop app. Install heph-work-server in a folder of its own (by default $DefaultDir) to protect the desktop app's sidecars and web assets."
    exit 1
}

# Names of binaries this installer manages. heph-work-server is the user-facing
# entry point; heph-work-mcp is the stdio MCP companion that the server's ACP
# layer spawns per session for delegation. Both must live in the same
# directory — `locate_heph_work_mcp_binary()` in src-tauri/src/acp/delegation/companion.rs
# resolves the companion as a sibling of the running server executable.
$ManagedBins = @("heph-work-server", "heph-work-mcp")

# Stale heph-work-server / heph-work-mcp binaries elsewhere in PATH are removed by
# default so the user's `heph-work-server` command always runs the freshly
# installed binary AND the runtime locates the matching companion via the
# exe-sibling lookup. Pass -NoCleanup (or set HEPH_WORK_NO_CLEANUP=1) to disable.
$Cleanup = -not $NoCleanup
if ($env:HEPH_WORK_NO_CLEANUP -eq "1") {
    $Cleanup = $false
}

function Get-CanonicalPath([string]$Path) {
    if (-not $Path) { return "" }
    try {
        return (Resolve-Path -LiteralPath $Path -ErrorAction Stop).Path
    } catch {
        return $Path
    }
}

# Whether two PATH entries name the same folder: compared expanded, without a
# trailing backslash and ignoring case.
function Test-SameDir([string]$A, [string]$B) {
    $a = [Environment]::ExpandEnvironmentVariables($A).TrimEnd('\')
    $b = [Environment]::ExpandEnvironmentVariables($B).TrimEnd('\')
    return $a -eq $b
}

function Test-PathHasDir([string]$PathValue, [string]$Dir) {
    if (-not $PathValue) { return $false }
    foreach ($entry in $PathValue.Split(';')) {
        if ($entry -and (Test-SameDir $entry $Dir)) { return $true }
    }
    return $false
}

function Read-BinVersion([string]$BinPath) {
    if (-not (Test-Path -LiteralPath $BinPath)) { return "" }
    $stdout = Join-Path $env:TEMP ("heph-work-ver-" + [Guid]::NewGuid().ToString() + ".txt")
    $stderr = Join-Path $env:TEMP ("heph-work-vererr-" + [Guid]::NewGuid().ToString() + ".txt")
    try {
        $proc = Start-Process -FilePath $BinPath -ArgumentList "--version" `
            -NoNewWindow -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        $exited = $proc.WaitForExit(3000)
        if (-not $exited) { try { $proc.Kill() } catch {} }
        if (Test-Path $stdout) {
            $line = (Get-Content $stdout -ErrorAction SilentlyContinue | Select-Object -First 1)
            if ($line) { return $line.Trim() }
        }
        return ""
    } catch {
        return ""
    } finally {
        Remove-Item $stdout -Force -ErrorAction SilentlyContinue
        Remove-Item $stderr -Force -ErrorAction SilentlyContinue
    }
}

# ── Resolve version ──

if (-not $Version) {
    Write-Host "Fetching latest release..."
    $release = Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest"
    $Version = $release.tag_name
    if (-not $Version) {
        Write-Error "Could not determine latest version"
        exit 1
    }
}

$TargetVer = $Version -replace '^v', ''

# ── Scan PATH for heph-work-server binaries that shadow the target install ──
#
# A binary "shadows" the install if it appears in PATH BEFORE the destination
# directory: that's the binary `Get-Command heph-work-server` returns after install.
# Unlike install.sh (which doesn't modify PATH), this script appends
# `$InstallDir` to user PATH below when it's missing, so any pre-existing
# heph-work-server in PATH ends up before the destination after install and must be
# cleaned. We therefore collect conflicts even when the destination isn't on
# PATH yet: stop the walk at the destination if present, otherwise scan to the
# end (post-install, the destination will be at the tail).

$DestBin = Join-Path $InstallDir "heph-work-server.exe"
$DestBinReal = Get-CanonicalPath $DestBin
$InstallDirReal = Get-CanonicalPath $InstallDir

$PathConflicts = @()
$seenReal = @{}
$pathDirs = @()
if ($env:Path) { $pathDirs = $env:Path.Split(';') }
# Scan PATH for both managed binaries — a stale `heph-work-mcp.exe` in an earlier
# PATH entry would be picked by the runtime's `which` fallback once
# `heph-work-server.exe` was upgraded out from under it, breaking delegation in
# subtle ways. Track conflicts uniformly for cleanup.
foreach ($dir in $pathDirs) {
    if (-not $dir) { continue }
    # Match by canonical path string so the destination is recognized even when
    # the directory doesn't exist yet (e.g. first install into a fresh prefix).
    $dirReal = Get-CanonicalPath $dir
    if ($dirReal -eq $InstallDirReal) {
        break
    }
    # Sidecars in the desktop app's directory belong to the desktop app.
    if (Test-Path -LiteralPath (Join-Path $dir "heph-work.exe") -PathType Leaf) { continue }
    foreach ($name in $ManagedBins) {
        foreach ($leaf in @("$name.exe", $name)) {
            $bin = Join-Path $dir $leaf
            if (Test-Path -LiteralPath $bin -PathType Leaf) {
                $real = Get-CanonicalPath $bin
                if ($seenReal.ContainsKey($real)) { continue }
                $seenReal[$real] = $true
                $PathConflicts += $bin
            }
        }
    }
}

# What does `heph-work-server` actually resolve to in the current PATH?
$ActiveBin = ""
$resolved = Get-Command heph-work-server -ErrorAction SilentlyContinue
if ($resolved) { $ActiveBin = $resolved.Source }

# ── Version detection — prefer the binary the user actually invokes ──

$VersionCheckBin = ""
if ($ActiveBin -and (Test-Path -LiteralPath $ActiveBin)) {
    $VersionCheckBin = $ActiveBin
} elseif (Test-Path -LiteralPath $DestBin) {
    $VersionCheckBin = $DestBin
}

$CurrentVersion = ""
$WasRunning = $false
if ($VersionCheckBin) {
    $CurrentVersion = Read-BinVersion $VersionCheckBin
}

# Only short-circuit when the active binary is up to date AND the destination
# itself has it AND no other PATH entries shadow it.
if ($CurrentVersion -and ($CurrentVersion -eq $TargetVer) `
        -and ($PathConflicts.Count -eq 0) `
        -and (Test-Path -LiteralPath $DestBin)) {
    Write-Host "heph-work-server is already at version $TargetVer, nothing to do."
    exit 0
}

if ($CurrentVersion) {
    Write-Host "Upgrading heph-work-server: $CurrentVersion -> $TargetVer..."
} else {
    Write-Host "Installing heph-work-server $Version (windows/x64)..."
}

# ── Warn about heph-work-server binaries shadowing the target install ──

if ($PathConflicts.Count -gt 0) {
    Write-Host ""
    Write-Host "Found other heph-work-server binaries in PATH that may shadow ${DestBin}:"
    foreach ($c in $PathConflicts) {
        $cv = Read-BinVersion $c
        if ($cv) {
            Write-Host "  - $c  (version $cv)"
        } else {
            Write-Host "  - $c"
        }
    }
    if ($Cleanup) {
        Write-Host "These will be removed after installation. Pass -NoCleanup to keep them."
    } else {
        Write-Host "Keeping them (-NoCleanup). You may need to remove them manually so that"
        Write-Host "typing 'heph-work-server' runs the new install at $DestBin."
    }
    Write-Host ""
}

# ── Stop running service before upgrade ──
#
# heph-work-mcp.exe is the stdio MCP companion spawned per ACP session.
# On Windows, Copy-Item -Force fails with a sharing violation if the
# target .exe is currently running (the OS holds an exclusive write
# lock on executable images), and Remove-Item fails the same way. Stop
# what runs from the files this script replaces or removes — and only
# that: the desktop app runs a heph-work-mcp.exe and a heph-work-computer-helper.exe
# of its own, from its own folder. A process whose path cannot be read
# (another user's, an elevated one) is left alone; Stop-Process could not
# stop it either.

$Changing = @(
    (Join-Path $InstallDir "heph-work-server.exe"),
    (Join-Path $InstallDir "heph-work-mcp.exe"),
    (Join-Path $InstallDir "heph-work-computer-helper.exe")
)
if ($Cleanup) {
    $Changing += $PathConflicts
}
$Changing = @($Changing | ForEach-Object {
    [System.IO.Path]::GetFullPath($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($_))
})

# The processes named $Name that run one of the files in $Changing. Their
# paths come from CIM, which reads every process's, whatever this
# PowerShell's bitness: a 32-bit one cannot read a 64-bit process's own
# `Path`. Where CIM cannot be had, Get-Process reads what it can. On some
# machines a WMI query never returns, so CIM gets a time limit, and once it
# has failed it is not asked again.
$script:CimWorks = $true
function Get-RunningFrom([string]$Name) {
    if ($script:CimWorks) {
        try {
            $running = @(Get-CimInstance Win32_Process -Filter "Name = '$Name.exe'" -OperationTimeoutSec 15 -ErrorAction Stop |
                Where-Object {
                    $_.ExecutablePath -and ($Changing -contains [System.IO.Path]::GetFullPath($_.ExecutablePath))
                })
            return @($running | ForEach-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue })
        } catch {
            $script:CimWorks = $false
        }
    }
    return @(Get-Process -Name $Name -ErrorAction SilentlyContinue | Where-Object {
        $path = $null
        try { $path = $_.Path } catch {}
        $path -and ($Changing -contains [System.IO.Path]::GetFullPath($path))
    })
}

$ServerProcesses = Get-RunningFrom "heph-work-server"
if ($ServerProcesses) {
    Write-Host "Stopping running heph-work-server process(es)..."
    $WasRunning = $true
    $ServerProcesses | Stop-Process -Force
    Start-Sleep -Seconds 2
    # Verify stopped
    $StillRunning = Get-RunningFrom "heph-work-server"
    if ($StillRunning) {
        $StillRunning | Stop-Process -Force
        Start-Sleep -Seconds 1
    }
    Write-Host "heph-work-server stopped."
}

# heph-work-computer-helper.exe exits with the heph-work-server that started it, but
# not necessarily before the copy below; it holds its file the same way.
# Stopped with the cua-driver it runs (`taskkill /T`).
$HelperProcesses = Get-RunningFrom "heph-work-computer-helper"
if ($HelperProcesses) {
    Write-Host "Stopping running heph-work-computer-helper process(es)..."
    foreach ($p in $HelperProcesses) {
        try { & taskkill.exe /F /T /PID $p.Id 2>$null | Out-Null } catch {}
    }
    Start-Sleep -Seconds 1
}

$McpProcesses = Get-RunningFrom "heph-work-mcp"
if ($McpProcesses) {
    Write-Host "Stopping running heph-work-mcp companion process(es)..."
    $McpProcesses | Stop-Process -Force
    Start-Sleep -Seconds 1
    $StillRunning = Get-RunningFrom "heph-work-mcp"
    if ($StillRunning) {
        $StillRunning | Stop-Process -Force
        Start-Sleep -Seconds 1
    }
}

# ── Download and extract ──

$Url = "https://github.com/$Repo/releases/download/$Version/$Artifact.zip"
$TmpDir = Join-Path $env:TEMP "heph-work-install-$(Get-Random)"
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null
$ZipPath = Join-Path $TmpDir "$Artifact.zip"
# Two paths per Join-Path: Windows PowerShell 5.1 takes no third (it has no
# -AdditionalChildPath), and under "Stop" a third aborts the script.
$ArtifactDir = Join-Path $TmpDir $Artifact

Write-Host "Downloading $Url..."
try {
    Invoke-WebRequest -Uri $Url -OutFile $ZipPath -UseBasicParsing
} catch {
    Write-Error "Download failed. Check that version $Version exists and has a $Artifact asset."
    exit 1
}

Write-Host "Extracting..."
Expand-Archive -Path $ZipPath -DestinationPath $TmpDir -Force

# ── Install ──
#
# Verify the release binaries are present before writing to InstallDir.

$ReleaseBins = $ManagedBins + @("heph-work-computer-helper")
foreach ($name in $ReleaseBins) {
    $src = Join-Path $ArtifactDir "$name.exe"
    if (-not (Test-Path $src)) {
        Write-Error "$name.exe not found in archive $Artifact.zip: the release is incomplete, please report it."
        exit 1
    }
}
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

foreach ($name in $ReleaseBins) {
    $src = Join-Path $ArtifactDir "$name.exe"
    $dst = Join-Path $InstallDir "$name.exe"
    Copy-Item $src -Destination $dst -Force
}

# Re-canonicalize destination now that the file exists. Pre-install canon may
# leave the final non-existent component unresolved, which would mis-compare
# against the post-install Get-Command result.
$DestBinReal = Get-CanonicalPath $DestBin

# Install web assets
$WebSrc = Join-Path $ArtifactDir "web"
$WebDir = Join-Path $InstallDir "web"
if (Test-Path $WebSrc) {
    Write-Host "Installing web assets to $WebDir..."
    if (Test-Path $WebDir) { Remove-Item $WebDir -Recurse -Force }
    Copy-Item $WebSrc -Destination $WebDir -Recurse
}

# ── Add to PATH ──

$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not (Test-PathHasDir $UserPath $InstallDir)) {
    [Environment]::SetEnvironmentVariable("Path", "$UserPath;$InstallDir", "User")
    Write-Host "Added $InstallDir to user PATH (restart terminal to take effect)"
}
# Mirror the change into the current process so the post-install verification
# below can resolve `heph-work-server`. Without this, the first-time install would
# always exit non-zero on Windows because Get-Command runs against the in-process
# $env:Path that does not yet include $InstallDir.
if (-not (Test-PathHasDir $env:Path $InstallDir)) {
    $env:Path = "$env:Path;$InstallDir"
}

# ── Cleanup ──

Remove-Item $TmpDir -Recurse -Force -ErrorAction SilentlyContinue

# ── Remove shadowing binaries from earlier PATH entries ──

$ExitStatus = 0

if ($Cleanup -and $PathConflicts.Count -gt 0) {
    Write-Host ""
    Write-Host "Removing stale heph-work-server binaries..."
    foreach ($c in $PathConflicts) {
        try {
            Remove-Item -LiteralPath $c -Force -ErrorAction Stop
            Write-Host "  removed $c"
        } catch {
            Write-Host "  failed to remove $c (remove it manually so 'heph-work-server' resolves to the new install): $($_.Exception.Message)"
            $ExitStatus = 1
        }
    }
}

# ── Restart service if it was running ──

if ($WasRunning) {
    Write-Host ""
    Write-Host "Note: heph-work-server was stopped for the upgrade."
    Write-Host "Please restart it manually to ensure your environment variables (HEPH_WORK_PORT, HEPH_WORK_TOKEN, etc.) are preserved:"
    Write-Host "  `$env:HEPH_WORK_STATIC_DIR=`"$WebDir`"; heph-work-server"
}

# ── Done ──

$InstalledVer = ""
try {
    $InstalledVer = (& (Join-Path $InstallDir "heph-work-server.exe") --version 2>$null).Trim()
} catch {}
if (-not $InstalledVer) { $InstalledVer = $TargetVer }

Write-Host ""
Write-Host "heph-work-server installed to $InstallDir\heph-work-server.exe"
Write-Host "heph-work-mcp    installed to $InstallDir\heph-work-mcp.exe"
Write-Host "Version: $InstalledVer"

# Final smoke: heph-work-mcp.exe must exist next to heph-work-server.exe so the
# runtime's `locate_heph_work_mcp_binary()` exe-sibling lookup hits. A failure
# here means the zip was malformed or a previous Copy-Item was silently
# blocked — surface it loudly rather than ship a half-broken install.
$McpPath = Join-Path $InstallDir "heph-work-mcp.exe"
if (-not (Test-Path -LiteralPath $McpPath)) {
    Write-Host ""
    Write-Host "Error: $McpPath missing after install."
    Write-Host "       Delegation (sub-agent tooling) will not work. Re-run the installer."
    $ExitStatus = 1
}

# Verify the user's `heph-work-server` command actually resolves to the new binary.
$ActiveBinAfter = ""
$resolvedAfter = Get-Command heph-work-server -ErrorAction SilentlyContinue
if ($resolvedAfter) { $ActiveBinAfter = $resolvedAfter.Source }
$ActiveBinAfterReal = Get-CanonicalPath $ActiveBinAfter

if (-not $ActiveBinAfter) {
    Write-Host ""
    Write-Host "Note: $InstallDir is not on the current session's PATH."
    Write-Host "Open a new terminal (PATH was just updated) or run:"
    Write-Host "  `$env:Path = `"$InstallDir;`$env:Path`""
    $ExitStatus = 1
} elseif ($ActiveBinAfterReal -ne $DestBinReal) {
    Write-Host ""
    Write-Host "Warning: typing 'heph-work-server' still runs $ActiveBinAfter, not $DestBin."
    Write-Host "Another binary earlier in PATH is shadowing the new install. To fix, either:"
    Write-Host "  - re-run without -NoCleanup (the default removes shadowing binaries), or"
    Write-Host "  - remove the stale binary manually: Remove-Item '$ActiveBinAfter', or"
    Write-Host "  - put $InstallDir before its directory in PATH."
    $ExitStatus = 1
}

Write-Host ""
Write-Host "Quick start:"
Write-Host "  `$env:HEPH_WORK_STATIC_DIR=`"$WebDir`"; heph-work-server"
Write-Host ""
Write-Host "Or with custom settings:"
Write-Host "  `$env:HEPH_WORK_PORT=`"3080`"; `$env:HEPH_WORK_TOKEN=`"your-secret`"; `$env:HEPH_WORK_STATIC_DIR=`"$WebDir`"; heph-work-server"

exit $ExitStatus
