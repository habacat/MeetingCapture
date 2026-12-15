[CmdletBinding()]
param(
    [switch]$SkipUpx
)

$ErrorActionPreference = 'Stop'

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$SvgIconPath = Join-Path $RepoRoot 'assets\app.svg'
$CargoExePath = Join-Path $RepoRoot 'target\release\meeting_capture.exe'
$DistDir = Join-Path $RepoRoot 'dist'
$PublishedPath = Join-Path $DistDir 'meeting_capture.exe'
$ExePath = Join-Path $DistDir ('.candidate-' + [guid]::NewGuid().ToString('N') + '.exe')
$MaxSizeBytes = 10 * 1024 * 1024
$ForbiddenNetworkDlls = @('ws2_32.dll', 'winhttp.dll', 'wininet.dll', 'dnsapi.dll')
$ExpectedIconSizes = @(16, 24, 32, 48, 64, 128, 256)

function Publish-ReleaseFiles {
    param(
        [Parameter(Mandatory = $true)][string]$Candidate,
        [Parameter(Mandatory = $true)][string]$Destination
    )
    $checksum = Join-Path (Split-Path -Parent $Destination) 'SHA256SUMS.txt'
    $stagedChecksum = "$Candidate.sha256"
    $backup = "$Candidate.previous"
    $digest = (Get-FileHash -LiteralPath $Candidate -Algorithm SHA256).Hash.ToLowerInvariant()
    $line = "$digest  $(Split-Path -Leaf $Destination)`r`n"
    try {
        [System.IO.File]::WriteAllText($stagedChecksum, $line, [Text.Encoding]::ASCII)
        $hadPrevious = [System.IO.File]::Exists($Destination)
        if ($hadPrevious) {
            [System.IO.File]::Replace($Candidate, $Destination, $backup)
        } else {
            [System.IO.File]::Move($Candidate, $Destination)
        }
        try {
            if ([System.IO.File]::Exists($checksum)) {
                [System.IO.File]::Replace($stagedChecksum, $checksum, [NullString]::Value)
            } else {
                [System.IO.File]::Move($stagedChecksum, $checksum)
            }
        } catch {
            # A locked checksum must not leave a new EXE next to an old digest.
            # Keep the backup for manual recovery if Windows also blocks rollback.
            if ($hadPrevious) {
                [System.IO.File]::Replace($backup, $Destination, [NullString]::Value)
            } else {
                [System.IO.File]::Move($Destination, $Candidate)
            }
            throw
        }
        if ($hadPrevious) {
            Remove-Item -LiteralPath $backup -Force -ErrorAction Continue
        }
        Write-Host "SHA-256           : $digest"
    } finally {
        if (Test-Path -LiteralPath $stagedChecksum) {
            Remove-Item -LiteralPath $stagedChecksum -Force -ErrorAction SilentlyContinue
        }
    }
}

function Invoke-NativeTool {
    param(
        [Parameter(Mandatory = $true)][string]$Exe,
        [Parameter(Mandatory = $true)][string[]]$Arguments
    )
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Exe @Arguments
        $code = $LASTEXITCODE
    }
    finally {
        $ErrorActionPreference = $prevPref
    }
    if ($code -ne 0) {
        throw "$Exe $($Arguments -join ' ') failed with exit code $code"
    }
}

# rustc embeds absolute source paths in panic locations, including paths
# inside dependencies. Apply remapping to every crate, before compression.
function Invoke-ReleaseBuild {
    $previous = $env:CARGO_ENCODED_RUSTFLAGS
    $flags = @()
    if ($previous) {
        $flags += $previous.Split([char]31)
    } elseif ($env:RUSTFLAGS) {
        $flags += @($env:RUSTFLAGS -split '\s+' | Where-Object { $_ })
    }
    $roots = [ordered]@{
        'builder' = $env:USERPROFILE
        'cargo' = $env:CARGO_HOME
        'rustup' = $env:RUSTUP_HOME
        'source' = $RepoRoot
    }
    foreach ($entry in $roots.GetEnumerator()) {
        if ($entry.Value) {
            $flags += "--remap-path-prefix=$($entry.Value)=/$($entry.Key)"
        }
    }
    try {
        $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
        Invoke-NativeTool -Exe 'cargo' -Arguments @('build', '--release', '--locked')
    } finally {
        $env:CARGO_ENCODED_RUSTFLAGS = $previous
    }
}

function Assert-PrivatePathsRemoved {
    param([Parameter(Mandatory = $true)][string]$Path)
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    $roots = @($RepoRoot, $env:USERPROFILE, $env:CARGO_HOME, $env:RUSTUP_HOME, $env:TEMP, $env:TMP)
    # PE strings may start at an odd offset, including UTF-16LE strings.
    foreach ($offset in @(-1, 0, 1)) {
        $content = if ($offset -lt 0) {
            [Text.Encoding]::UTF8.GetString($bytes)
        } else {
            [Text.Encoding]::Unicode.GetString($bytes, $offset, $bytes.Length - $offset)
        }
        $content = $content.Replace('/', '\')
        foreach ($root in $roots) {
            if ($root -and $content.IndexOf($root.Replace('/', '\'), [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw 'The executable contains a local build path. Check the rustc path remapping before publishing.'
            }
        }
    }
    Write-Host "Local path check  : PASS (uncompressed executable)"
}

function Parse-PeInfo {
    param([Parameter(Mandatory = $true)][string]$Path)

    $pe = [System.IO.File]::ReadAllBytes($Path)
    if ($pe.Length -lt 0x40 -or $pe[0] -ne 0x4D -or $pe[1] -ne 0x5A) {
        throw "Invalid PE header (missing MZ signature): $Path"
    }

    $peOff = [BitConverter]::ToInt32($pe, 0x3C)
    if ($pe[$peOff] -ne 0x50 -or $pe[$peOff + 1] -ne 0x45 -or $pe[$peOff + 2] -ne 0 -or $pe[$peOff + 3] -ne 0) {
        throw "Invalid PE signature: $Path"
    }

    $numSec = [BitConverter]::ToUInt16($pe, $peOff + 6)
    $optSize = [BitConverter]::ToUInt16($pe, $peOff + 20)
    $optHeaderOff = $peOff + 24
    $magic = [BitConverter]::ToUInt16($pe, $optHeaderOff)
    $secTable = $optHeaderOff + $optSize

    # PE32+ (0x20B) vs PE32 (0x10B) DataDirectory offsets
    $dataDirBase = if ($magic -eq 0x20B) { $optHeaderOff + 112 } else { $optHeaderOff + 96 }
    $numDataDirs = [BitConverter]::ToUInt32($pe, $dataDirBase - 4)
    $importRva = if ($numDataDirs -gt 1) { [BitConverter]::ToUInt32($pe, $dataDirBase + 1 * 8) } else { [uint32]0 }
    $resourceRva = if ($numDataDirs -gt 2) { [BitConverter]::ToUInt32($pe, $dataDirBase + 2 * 8) } else { [uint32]0 }
    $resourceSize = if ($numDataDirs -gt 2) { [BitConverter]::ToUInt32($pe, $dataDirBase + 2 * 8 + 4) } else { [uint32]0 }
    $delayImportRva = if ($numDataDirs -gt 13) { [BitConverter]::ToUInt32($pe, $dataDirBase + 13 * 8) } else { [uint32]0 }

    $rvaToOffset = {
        param([uint32]$rva)
        for ($i = 0; $i -lt $numSec; $i++) {
            $s = $secTable + $i * 40
            if ($s + 40 -gt $pe.Length) { break }
            $vAddr = [BitConverter]::ToUInt32($pe, $s + 12)
            $rSize = [BitConverter]::ToUInt32($pe, $s + 16)
            $rPtr = [BitConverter]::ToUInt32($pe, $s + 20)
            if ($rva -ge $vAddr -and ($rva - $vAddr) -lt $rSize) {
                $fileOff = [int]($rPtr + ($rva - $vAddr))
                if ($fileOff -ge 0 -and $fileOff -lt $pe.Length) {
                    return $fileOff
                }
            }
        }
        return -1
    }

    $readAsciiAtRva = {
        param([uint32]$strRva)
        if ($strRva -eq 0) { return $null }
        $off = & $rvaToOffset $strRva
        if ($off -lt 0) { return $null }
        $end = $off
        while ($end -lt $pe.Length -and $pe[$end] -ne 0) { $end++ }
        return [System.Text.Encoding]::ASCII.GetString($pe, $off, $end - $off)
    }

    $dlls = New-Object System.Collections.Generic.List[string]
    if ($importRva -ne 0) {
        $impOff = & $rvaToOffset $importRva
        if ($impOff -ge 0) {
            for ($idx = 0; ; $idx++) {
                $entry = $impOff + $idx * 20
                if ($entry + 20 -gt $pe.Length) { break }
                $nameRva = [BitConverter]::ToUInt32($pe, $entry + 12)
                $firstThunk = [BitConverter]::ToUInt32($pe, $entry + 16)
                if ($nameRva -eq 0 -and $firstThunk -eq 0) { break }
                $name = & $readAsciiAtRva $nameRva
                if (-not [string]::IsNullOrEmpty($name)) {
                    $dlls.Add($name)
                }
            }
        }
    }

    # Audit Delay-Load Import Table (DataDirectory #13, 32-byte ImgDelayDescr entries, rvaDLLName @ +4)
    if ($delayImportRva -ne 0) {
        $delayOff = & $rvaToOffset $delayImportRva
        if ($delayOff -ge 0) {
            for ($idx = 0; ; $idx++) {
                $entry = $delayOff + $idx * 32
                if ($entry + 32 -gt $pe.Length) { break }
                $attrs = [BitConverter]::ToUInt32($pe, $entry)
                $nameRva = [BitConverter]::ToUInt32($pe, $entry + 4)
                $iatRva = [BitConverter]::ToUInt32($pe, $entry + 12)
                if ($nameRva -eq 0 -and $iatRva -eq 0) { break }
                if (($attrs -band 1) -ne 0 -and $nameRva -ne 0) {
                    $name = & $readAsciiAtRva $nameRva
                    if (-not [string]::IsNullOrEmpty($name) -and -not $dlls.Contains($name)) {
                        $dlls.Add($name)
                    }
                }
            }
        }
    }

    return [pscustomobject]@{
        ImportDlls     = $dlls.ToArray()
        HasResourceDir = ($resourceRva -ne 0 -and $resourceSize -gt 0)
        ResourceSize   = $resourceSize
    }
}

if (-not ('McIconResourceVerifier' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class McIconResourceVerifier {
    const uint LOAD_LIBRARY_AS_DATAFILE = 0x00000002;
    const uint IMAGE_ICON = 1;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr LoadLibraryExW(string lpFileName, IntPtr hFile, uint dwFlags);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool FreeLibrary(IntPtr hModule);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr FindResourceW(IntPtr hModule, IntPtr lpName, IntPtr lpType);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr LoadResource(IntPtr hModule, IntPtr hResInfo);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr LockResource(IntPtr hResData);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern uint SizeofResource(IntPtr hModule, IntPtr hResInfo);
    delegate bool EnumResNameProc(IntPtr hModule, IntPtr lpszType, IntPtr lpszName, IntPtr lParam);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool EnumResourceNamesW(IntPtr hModule, IntPtr lpszType, EnumResNameProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr LoadImageW(IntPtr hInst, IntPtr name, uint type, int cx, int cy, uint fuLoad);
    [DllImport("user32.dll", SetLastError = true)]
    static extern bool DestroyIcon(IntPtr hIcon);

    public static int Verify(string path, int[] expectedSizes) {
        IntPtr hMod = LoadLibraryExW(path, IntPtr.Zero, LOAD_LIBRARY_AS_DATAFILE);
        if (hMod == IntPtr.Zero) {
            throw new InvalidOperationException("LoadLibraryExW failed (err=" + Marshal.GetLastWin32Error() + ") for " + path);
        }
        try {
            // RT_GROUP_ICON = #14, resource ID = #1
            IntPtr hGrpInfo = FindResourceW(hMod, new IntPtr(1), new IntPtr(14));
            if (hGrpInfo == IntPtr.Zero) {
                throw new InvalidOperationException("Missing RT_GROUP_ICON #1 in " + path);
            }
            // RT_MANIFEST = #24, resource ID = #1
            if (FindResourceW(hMod, new IntPtr(1), new IntPtr(24)) == IntPtr.Zero) {
                throw new InvalidOperationException("Missing RT_MANIFEST #1 in " + path);
            }

            // Parse GRPICONDIR (6-byte header + 14-byte GRPICONDIRENTRY per icon) to verify exact dimensions
            uint grpBytes = SizeofResource(hMod, hGrpInfo);
            IntPtr hGrpData = LoadResource(hMod, hGrpInfo);
            IntPtr pGrp = LockResource(hGrpData);
            if (pGrp == IntPtr.Zero || grpBytes < 6) {
                throw new InvalidOperationException("Unable to read RT_GROUP_ICON #1 header in " + path);
            }
            byte[] grpBuf = new byte[grpBytes];
            Marshal.Copy(pGrp, grpBuf, 0, (int)grpBytes);
            int dirCount = BitConverter.ToUInt16(grpBuf, 4);
            if (grpBytes < 6 + dirCount * 14) {
                throw new InvalidOperationException("Truncated GRPICONDIR in " + path);
            }
            var presentSizes = new System.Collections.Generic.HashSet<int>();
            for (int i = 0; i < dirCount; i++) {
                int entryOff = 6 + i * 14;
                int w = grpBuf[entryOff] == 0 ? 256 : grpBuf[entryOff];
                int h = grpBuf[entryOff + 1] == 0 ? 256 : grpBuf[entryOff + 1];
                if (w == h) {
                    presentSizes.Add(w);
                }
            }
            foreach (int sz in expectedSizes) {
                if (!presentSizes.Contains(sz)) {
                    throw new InvalidOperationException(
                        "RT_GROUP_ICON #1 is missing exact " + sz + "x" + sz + " icon frame in " + path);
                }
            }

            int rtIconCount = 0;
            EnumResourceNamesW(hMod, new IntPtr(3), (m, t, n, l) => {
                rtIconCount++;
                return true;
            }, IntPtr.Zero);
            if (rtIconCount < expectedSizes.Length) {
                throw new InvalidOperationException(
                    "Expected at least " + expectedSizes.Length + " RT_ICON entries, found " + rtIconCount + " in " + path);
            }
            foreach (int sz in expectedSizes) {
                IntPtr hIcon = LoadImageW(hMod, new IntPtr(1), IMAGE_ICON, sz, sz, 0);
                if (hIcon == IntPtr.Zero) {
                    throw new InvalidOperationException(
                        "LoadImageW(#1, " + sz + "x" + sz + ") failed (err=" + Marshal.GetLastWin32Error() + ") in " + path);
                }
                DestroyIcon(hIcon);
            }
            return rtIconCount;
        } finally {
            FreeLibrary(hMod);
        }
    }
}
'@
}

Push-Location $RepoRoot
try {
    if (-not (Test-Path $SvgIconPath)) {
        throw "Application SVG icon source not found at $SvgIconPath"
    }
    Write-Host ("SVG icon source   : {0} ({1:N0} bytes)" -f $SvgIconPath, (Get-Item $SvgIconPath).Length)

    $upxCmd = $null
    if (-not $SkipUpx) {
        $upxCmd = Get-Command upx -ErrorAction SilentlyContinue
        if ($null -eq $upxCmd) {
            throw "UPX executable not found on PATH. Install UPX or pass -SkipUpx to package without UPX compression."
        }
        Write-Host "Using UPX         : $($upxCmd.Source)"
    } else {
        Write-Host "Using UPX         : skipped (-SkipUpx)"
    }

    # If target\release\meeting_capture.exe was previously packed in-place by an older script, decompress it first.
    if ((Test-Path $CargoExePath) -and ($null -ne $upxCmd)) {
        $prevErrorAction = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        & upx -q -l $CargoExePath *> $null
        $isAlreadyPacked = ($LASTEXITCODE -eq 0)
        $ErrorActionPreference = $prevErrorAction
        if ($isAlreadyPacked) {
            Write-Host "Decompressing legacy in-place UPX binary in target\release before cargo build..."
            $ErrorActionPreference = 'Continue'
            & upx -q -d $CargoExePath
            $unpackCode = $LASTEXITCODE
            $ErrorActionPreference = $prevErrorAction
            if ($unpackCode -ne 0) {
                Remove-Item $CargoExePath -Force
            }
        }
    }

    Write-Host "Building release binary (cargo build --release --locked; build.rs embeds assets/app.svg -> 7-size ICO)..."
    Invoke-ReleaseBuild

    if (-not (Test-Path $CargoExePath)) {
        throw "Expected release binary not found at $CargoExePath"
    }

    # Stage alongside the previous release. Publish only after all checks succeed.
    New-Item -ItemType Directory -Path $DistDir -Force | Out-Null
    Copy-Item -Path $CargoExePath -Destination $ExePath -Force
    Write-Host "Staged artifact   : $ExePath"

    Assert-PrivatePathsRemoved -Path $ExePath
    $unpackedSize = (Get-Item $ExePath).Length
    Write-Host ("Unpacked EXE size : {0:N0} bytes ({1:N3} MB)" -f $unpackedSize, ($unpackedSize / 1MB))

    # Inspect unpacked PE import + delay-import tables and embedded Win32 resources (icon + manifest)
    $unpackedPe = Parse-PeInfo -Path $ExePath
    if (-not $unpackedPe.HasResourceDir) {
        throw "Unpacked PE is missing embedded Win32 resource directory (app.svg icon / app.manifest)"
    }
    $unpackedIconCount = [McIconResourceVerifier]::Verify($ExePath, $ExpectedIconSizes)
    Write-Host ("Embedded resources: PASS ({0:N0} bytes dir, {1} RT_ICON frames verified for {2}px)" -f $unpackedPe.ResourceSize, $unpackedIconCount, ($ExpectedIconSizes -join '/'))
    Write-Host ("Unpacked PE imports ({0} DLLs): {1}" -f $unpackedPe.ImportDlls.Count, ($unpackedPe.ImportDlls -join ', '))

    foreach ($dll in $unpackedPe.ImportDlls) {
        if ($ForbiddenNetworkDlls -contains $dll.ToLowerInvariant()) {
            throw "Forbidden network DLL detected in PE imports: $dll"
        }
    }
    Write-Host "Network DLL check : PASS (0 forbidden network DLLs)"

    if ($null -ne $upxCmd) {
        # --compress-icons=0 guarantees Explorer, Taskbar, and LoadImageW read every icon resolution cleanly.
        Write-Host "Packing staged release binary with UPX (upx --best --lzma --compress-icons=0)..."
        Invoke-NativeTool -Exe 'upx' -Arguments @('--best', '--lzma', '--compress-icons=0', $ExePath)

        Write-Host "Verifying UPX archive integrity (upx -t)..."
        Invoke-NativeTool -Exe 'upx' -Arguments @('-t', $ExePath)

        $packedSize = (Get-Item $ExePath).Length
        $ratioPct = [math]::Round(($packedSize / $unpackedSize) * 100.0, 2)
        Write-Host ("UPX-packed EXE size: {0:N0} bytes ({1:N3} MB, {2}% of unpacked)" -f $packedSize, ($packedSize / 1MB), $ratioPct)

        if ($packedSize -gt $MaxSizeBytes) {
            throw "Packed EXE size ($packedSize bytes) exceeds 10 MB limit ($MaxSizeBytes bytes)"
        }

        $packedPe = Parse-PeInfo -Path $ExePath
        if (-not $packedPe.HasResourceDir) {
            throw "UPX-packed PE lost embedded Win32 resource directory"
        }
        $packedIconCount = [McIconResourceVerifier]::Verify($ExePath, $ExpectedIconSizes)
        Write-Host ("Post-UPX icon check: PASS ({0} RT_ICON frames readable via LoadImageW for {1}px)" -f $packedIconCount, ($ExpectedIconSizes -join '/'))
        Write-Host ("UPX-packed PE imports ({0} DLLs): {1}" -f $packedPe.ImportDlls.Count, ($packedPe.ImportDlls -join ', '))
        foreach ($dll in $packedPe.ImportDlls) {
            if ($ForbiddenNetworkDlls -contains $dll.ToLowerInvariant()) {
                throw "Forbidden network DLL detected in packed PE imports: $dll"
            }
        }
    }

    # Post-UPX launch smoke test with isolated temp MEETING_CAPTURE_DATA_DIR
    $tempDataDir = Join-Path ([System.IO.Path]::GetTempPath()) ("mc_upx_smoke_" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $tempDataDir -Force | Out-Null
    $prevDataDir = $env:MEETING_CAPTURE_DATA_DIR
    $prevLogFilter = $env:RUST_LOG
    $proc = $null
    try {
        $env:MEETING_CAPTURE_DATA_DIR = $tempDataDir
        $env:RUST_LOG = 'info'
        Write-Host "Running post-UPX launch smoke test (MEETING_CAPTURE_DATA_DIR=$tempDataDir)..."
        Set-Content -LiteralPath (Join-Path $tempDataDir 'config.toml') -Value 'show_main_window_on_startup = false' -Encoding ascii
        $proc = Start-Process -FilePath $ExePath -WindowStyle Hidden -PassThru
        $logsDir = Join-Path $tempDataDir 'logs'
        $deadline = [DateTime]::UtcNow.AddSeconds(20)
        $ready = $false
        do {
            Start-Sleep -Milliseconds 200
            $proc.Refresh()
            if ($proc.HasExited) {
                throw "Launch failed with code $($proc.ExitCode)"
            }
            $logFiles = @(Get-ChildItem -LiteralPath $logsDir -File -Filter 'meeting_capture.log*' -ErrorAction SilentlyContinue)
            foreach ($log in $logFiles) {
                if (Select-String -LiteralPath $log.FullName -SimpleMatch 'Workbench ready' -Quiet) {
                    $ready = $true
                    break
                }
            }
        } until ($ready -or [DateTime]::UtcNow -ge $deadline)
        if (-not $ready) {
            throw "Workbench did not finish startup within 20 seconds."
        }
        Write-Host "Launch smoke test : PASS (workbench initialized, PID=$($proc.Id))"
    }
    finally {
        if ($null -ne $proc -and -not $proc.HasExited) {
            $null = $proc.CloseMainWindow()
            if (-not $proc.WaitForExit(1500)) {
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
                $proc.WaitForExit(2000) | Out-Null
            }
        }
        $env:RUST_LOG = $prevLogFilter
        if ($null -eq $prevDataDir) {
            Remove-Item Env:MEETING_CAPTURE_DATA_DIR -ErrorAction SilentlyContinue
        } else {
            $env:MEETING_CAPTURE_DATA_DIR = $prevDataDir
        }
        $tempPath = [System.IO.Path]::GetFullPath($tempDataDir)
        $tempRoot = [System.IO.Path]::GetFullPath([System.IO.Path]::GetTempPath()).TrimEnd([System.IO.Path]::DirectorySeparatorChar)
        if ((Split-Path -Parent $tempPath) -eq $tempRoot -and (Split-Path -Leaf $tempPath) -match '^mc_upx_smoke_[a-f0-9]{32}$') {
            Remove-Item -LiteralPath $tempPath -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    Publish-ReleaseFiles -Candidate $ExePath -Destination $PublishedPath
    Write-Host "Release packaging completed successfully: $PublishedPath"
}
finally {
    if (Test-Path -LiteralPath $ExePath) {
        Remove-Item -LiteralPath $ExePath -Force -ErrorAction SilentlyContinue
    }
    Pop-Location
}
