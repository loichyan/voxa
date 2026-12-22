param(
    [string]$BinPath = "target/release/voxa.exe",
    [string]$VcpkgBinDir = $env:VOXA_VCPKG_BIN,
    [string]$DistDir = "dist"
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path -LiteralPath $BinPath -PathType Leaf)) {
    throw "Binary not found: $BinPath"
}
if ([string]::IsNullOrWhiteSpace($VcpkgBinDir) -or -not (Test-Path -LiteralPath $VcpkgBinDir -PathType Container)) {
    throw "VcpkgBinDir not found: $VcpkgBinDir"
}

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
$DistDir = (Resolve-Path -LiteralPath $DistDir).Path
$StagingRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("voxa-win-pkg-" + [System.Guid]::NewGuid().ToString("N"))
$BundleDir = Join-Path $StagingRoot "voxa"
New-Item -ItemType Directory -Force -Path $BundleDir | Out-Null

try {
    Copy-Item -LiteralPath $BinPath -Destination (Join-Path $BundleDir "voxa.exe") -Force
    $Dlls = Get-ChildItem -LiteralPath $VcpkgBinDir -Filter "*.dll" -File | Where-Object { $_.Name -notlike "pkgconf*.dll" }
    foreach ($Dll in $Dlls) {
        Copy-Item -LiteralPath $Dll.FullName -Destination (Join-Path $BundleDir $Dll.Name) -Force
    }

    $BundledDlls = Get-ChildItem -LiteralPath $BundleDir -Filter "*.dll" -File
    if ($BundledDlls.Count -eq 0) {
        throw "No runtime DLLs copied from $VcpkgBinDir"
    }
    if (-not ($BundledDlls | Where-Object { $_.Name -like "openh264*.dll" })) {
        throw "Expected openh264*.dll in bundle; found: $($BundledDlls.Name -join ', ')"
    }
    foreach ($SslDll in ($BundledDlls | Where-Object { $_.Name -match "^(libssl|libcrypto)" })) {
        throw "Unexpected OpenSSL DLL in bundle: $($SslDll.Name)"
    }

    # Optional dependency check via dumpbin when available.
    $Dumpbin = Get-Command dumpbin.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -ErrorAction SilentlyContinue
    if (-not $Dumpbin) {
        $VsWhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
        if (Test-Path -LiteralPath $VsWhere -PathType Leaf) {
            $Found = & $VsWhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find "VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe" | Select-Object -First 1
            if ($Found) { $Dumpbin = $Found }
        }
    }
    if ($Dumpbin) {
        $DepOutput = & $Dumpbin /dependents (Join-Path $BundleDir "voxa.exe")
        if ($DepOutput -match "(?i)(libssl|libcrypto)") {
            throw "Unexpected OpenSSL dependency in voxa.exe:`n$($DepOutput -join "`n")"
        }
    }

    # Clean-PATH smoke tests (ensure bundled DLLs suffice without vcpkg on PATH).
    $ExePath = Join-Path $BundleDir "voxa.exe"
    $OldPath = $env:PATH
    $BadCfg = Join-Path $StagingRoot "bad.toml"
    Set-Content -LiteralPath $BadCfg -Value "not = [valid toml" -Encoding Ascii
    try {
        $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
        & $ExePath --help | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Expected exit code 0 from --help, got $LASTEXITCODE"
        }
        & $ExePath --config $BadCfg 2>$null | Out-Null
        if ($LASTEXITCODE -ne 2) {
            throw "Expected exit code 2 for malformed config, got $LASTEXITCODE"
        }
        $global:LASTEXITCODE = 0
    }
    finally {
        $env:PATH = $OldPath
    }

    $Archive = Join-Path $DistDir "voxa-windows-x86_64.zip"
    $ShaFile = "$Archive.sha256"
    Remove-Item -LiteralPath $Archive, $ShaFile -Force -ErrorAction SilentlyContinue
    Compress-Archive -Path $BundleDir -DestinationPath $Archive -Force

    $Hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Archive).Hash.ToLowerInvariant()
    $ShaLine = "$Hash  $([System.IO.Path]::GetFileName($Archive))`n"
    [System.IO.File]::WriteAllText($ShaFile, $ShaLine, [System.Text.UTF8Encoding]::new($false))

    Write-Host "Verified $($BundledDlls.Count) bundled DLLs:"
    foreach ($Dll in ($BundledDlls | Sort-Object Name)) {
        Write-Host "  voxa/$($Dll.Name)"
    }
    Write-Host "Packed $Archive sha256=$Hash"
}
finally {
    Remove-Item -LiteralPath $StagingRoot -Recurse -Force -ErrorAction SilentlyContinue
}
exit 0
